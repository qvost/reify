use super::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

const RESULT: &str = "<main><p>No results.</p></main>";

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("reify-disposal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
enum FirstDisposal {
    Reject,
    Ignore,
}

struct FakeCdp {
    endpoint: String,
    connections: Arc<AtomicUsize>,
    disposal_seen: Arc<tokio::sync::Notify>,
    task: JoinHandle<()>,
}

impl FakeCdp {
    async fn new(first_disposal: FirstDisposal) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let disposal_seen = Arc::new(tokio::sync::Notify::new());
        let task_connections = connections.clone();
        let task_seen = disposal_seen.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let connection = task_connections.fetch_add(1, Ordering::SeqCst);
                serve_connection(stream, connection == 0, first_disposal, task_seen.clone()).await;
            }
        });
        Self {
            endpoint: format!("ws://127.0.0.1:{port}/devtools/browser/fake"),
            connections,
            disposal_seen,
            task,
        }
    }

    fn browser(&self, directory: &PathBuf) -> PathBuf {
        let binary = directory.join("chromium");
        let launches = directory.join("launches");
        let port = self
            .endpoint
            .split(':')
            .nth(2)
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" >> '{}'\necho 'DevTools listening on ws://127.0.0.1:{port}/devtools/browser/fake' >&2\ntrap '' TERM\nwhile :; do sleep 1; done\n",
            launches.display()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        binary
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

async fn send_json(socket: &mut WebSocketStream<TcpStream>, value: Value) -> bool {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .is_ok()
}

async fn serve_connection(
    stream: TcpStream,
    first: bool,
    first_disposal: FirstDisposal,
    disposal_seen: Arc<tokio::sync::Notify>,
) {
    let Ok(mut socket) = accept_async(stream).await else {
        return;
    };
    let mut page_url = String::new();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let Ok(command) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let Some(id) = command.get("id").cloned() else {
            continue;
        };
        let method = command["method"].as_str().unwrap_or_default();
        let result = match method {
            "Target.createBrowserContext" => json!({"browserContextId":"context"}),
            "Target.createTarget" => json!({"targetId":"target"}),
            "Target.attachToTarget" => json!({"sessionId":"session"}),
            "Page.navigate" => {
                page_url = command["params"]["url"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if !send_json(
                    &mut socket,
                    json!({"id":id,"result":{"frameId":"frame","loaderId":"loader"}}),
                )
                .await
                {
                    return;
                }
                let request = json!({
                    "method":"Fetch.requestPaused",
                    "sessionId":"session",
                    "params":{"requestId":"document","request":{"url":page_url,"method":"GET"},"resourceType":"Document"}
                });
                let loaded = json!({"method":"Page.loadEventFired","sessionId":"session","params":{"timestamp":1.0}});
                if !send_json(&mut socket, request).await || !send_json(&mut socket, loaded).await {
                    return;
                }
                continue;
            }
            "Runtime.evaluate" => json!({"result":{"value":{"url":page_url,"html":RESULT}}}),
            "Target.disposeBrowserContext" if first => {
                disposal_seen.notify_one();
                match first_disposal {
                    FirstDisposal::Reject => {
                        if !send_json(
                            &mut socket,
                            json!({"id":id,"error":{"code":-32000,"message":"test rejection"}}),
                        )
                        .await
                        {
                            return;
                        }
                    }
                    FirstDisposal::Ignore => while socket.next().await.is_some() {},
                }
                return;
            }
            _ => json!({}),
        };
        if !send_json(&mut socket, json!({"id":id,"result":result})).await {
            return;
        }
    }
}

#[tokio::test]
async fn rejected_or_unanswered_disposal_retires_process_before_replacement() {
    let _guard = crate::server::SEARCH_RENDER_TEST_LOCK.lock().await;
    for (name, disposal) in [
        ("rejected", FirstDisposal::Reject),
        ("unanswered", FirstDisposal::Ignore),
    ] {
        let temp = Temp::new();
        let fake = FakeCdp::new(disposal).await;
        let binary = fake.browser(&temp.0);
        let renderer = SearchRenderer::new(ChromiumLaunchOptions {
            executable: Some(binary),
            ..Default::default()
        });
        let url = url::Url::parse("http://127.0.0.1:9/search?q=dispose").unwrap();
        let first = renderer
            .render(
                Default::default(),
                url.clone(),
                SHELL.into(),
                Duration::from_millis(1400),
                true,
            )
            .await;
        tokio::time::timeout(Duration::from_secs(2), fake.disposal_seen.notified())
            .await
            .expect("renderer must issue context disposal before failing");
        let error = first.expect_err("unacknowledged context must not produce output");
        if name == "rejected" {
            assert!(error.to_string().contains("-32000"), "{error}");
        } else {
            assert!(error.to_string().contains("deadline exceeded"), "{error}");
        }
        assert_eq!(fake.connections.load(Ordering::SeqCst), 1);

        let replacement = renderer
            .render(
                Default::default(),
                url,
                SHELL.into(),
                Duration::from_secs(3),
                true,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(replacement.html.contains("No results."));
        assert_eq!(fake.connections.load(Ordering::SeqCst), 2);
        let launches: Vec<u32> = std::fs::read_to_string(temp.0.join("launches"))
            .unwrap()
            .lines()
            .map(|pid| pid.parse().unwrap())
            .collect();
        assert_eq!(launches.len(), 2, "{name}");
        assert_ne!(launches[0], launches[1], "{name}");

        drop(renderer);
        tokio::task::spawn_blocking(|| {
            reify_probe::process::wait_for_cleanup(Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        fake.stop().await;
    }
}
