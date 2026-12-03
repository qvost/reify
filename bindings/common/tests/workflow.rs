use reify_bindings as api;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    url: String,
    calls: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn start(result: Value) -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let body = json!({"items":[{"title":"public","value":result}]}).to_string();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                    if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                        break;
                    }
                    request.push(byte[0]);
                }
                count.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        Ok(Self { url, calls, task })
    }

    fn workflow(&self, required: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        let frames =
            include_str!("../../fixtures/captures.json").replace("http://127.0.0.1:1", &self.url);
        let mut catalog: Value =
            serde_json::from_str(&api::synthesize_json(&self.url, &frames, None, None)?)?;
        let tool = &mut catalog["tools"][0];
        tool["execution"]["required_auth_keys"] = json!(required);
        tool["definition"]["outputSchema"] = json!({"type":"object","properties":{
            "items":{"type":"array","items":{"type":"object","properties":{
                "title":{"type":"string"},"value":{}
            },"required":["title","value"]}}
        },"required":["items"]});
        let name = &tool["definition"]["name"];
        let recipe = json!({
            "name":"search_twice","description":"Search and refine.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "steps":[
                {"id":"first","tool":name,"arguments":{"q":"rust"}},
                {"id":"second","tool":name,"arguments":{"q":null},"bindings":[{
                    "target":"/q","source":{"from":"step","step":"first","path":"$.items[0].title"}
                }]}
            ],
            "output":{"from":"step","step":"second","path":"$.items[0].value"}
        });
        Ok(api::compile_workflow_json(
            &recipe.to_string(),
            &catalog["tools"].to_string(),
        )?)
    }
}

#[tokio::test]
async fn workflow_preserves_explicitly_selected_public_fields_and_types() -> TestResult {
    let selected = json!({"user":"public author","email":"public@example.com",
        "id":"00000000-0000-4000-8000-000000000001","count":42});
    let fixture = Fixture::start(selected.clone()).await?;
    let result: Value = serde_json::from_str(
        &api::execute_workflow_json(&fixture.workflow(&[])?, "{}", "{}", 2_000).await?,
    )?;
    assert_eq!(
        result,
        json!({"result":selected,"completedSteps":["first","second"]})
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn workflow_never_returns_known_credential_values() -> TestResult {
    for (header, credential) in [
        ("x-access", "violet"),
        ("authorization", "Bearer violet"),
        ("cookie", "access=violet; preference=blue"),
    ] {
        let fixture = Fixture::start(json!({"value":"echo violet"})).await?;
        let credentials = json!({fixture.url.clone():[[header,credential]]});
        let output = api::execute_workflow_json(
            &fixture.workflow(&[header])?,
            "{}",
            &credentials.to_string(),
            2_000,
        )
        .await?;
        assert!(
            !output.contains("violet"),
            "{header} credential crossed the boundary"
        );
        let result: Value = serde_json::from_str(&output)?;
        assert_eq!(result["reason"], "invalid_workflow_output");
        assert_eq!(result["completedSteps"], json!(["first", "second"]));
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    }
    Ok(())
}

#[tokio::test]
async fn missing_workflow_credentials_fail_before_any_request() -> TestResult {
    let fixture = Fixture::start(Value::Null).await?;
    let error =
        api::execute_workflow_json(&fixture.workflow(&["authorization"])?, "{}", "{}", 2_000)
            .await
            .err()
            .ok_or("missing credentials must be rejected")?;
    assert_eq!(api::public_error(&error).0, "REIFY_AUTH");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    Ok(())
}
