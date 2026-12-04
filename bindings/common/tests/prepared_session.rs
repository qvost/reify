use reify_bindings as api;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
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
    invalid: Arc<AtomicBool>,
    task: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn start(policy: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let calls = Arc::new(AtomicUsize::new(0));
        let invalid = Arc::new(AtomicBool::new(false));
        let state = (calls.clone(), invalid.clone(), policy.to_owned());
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
                let length = String::from_utf8_lossy(&request)
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map_or(0, |(_, value)| value.trim().parse::<usize>().unwrap());
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await.unwrap();
                state.0.fetch_add(1, Ordering::SeqCst);
                let body = if state.1.load(Ordering::SeqCst) {
                    r#"{"items":"SECRET-invalid"}"#
                } else {
                    r#"{"items":[{"title":"fixture"}]}"#
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}\r\n\r\n{body}",
                    body.len(),
                    state.2
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        Ok(Self {
            url,
            calls,
            invalid,
            task,
        })
    }

    fn tool(&self) -> Result<Value, Box<dyn std::error::Error>> {
        let frames =
            include_str!("../../fixtures/captures.json").replace("http://127.0.0.1:1", &self.url);
        let output: Value =
            serde_json::from_str(&api::synthesize_json(&self.url, &frames, None, None)?)?;
        let mut tool = output["tools"][0].clone();
        tool["definition"]["outputSchema"] =
            json!({"type":"object","required":["items"],"properties":{"items":{"type":"array"}}});
        Ok(tool)
    }
}

#[tokio::test]
async fn cache_reuses_only_fresh_anonymous_responses_and_keeps_urls_distinct() -> TestResult {
    let fixture = Fixture::start("Cache-Control: public, max-age=60").await?;
    let session = api::PreparedSession::new(&fixture.tool()?.to_string(), Default::default())?;
    for q in ["one", "one", "two", "two"] {
        let response = session
            .prepare_call(&json!({"q":q}).to_string(), "[]")?
            .execute()
            .await?;
        assert_eq!(response.status, 200);
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    session.close()?;
    assert!(session.prepare_call(r#"{"q":"one"}"#, "[]").is_err());
    Ok(())
}

#[tokio::test]
async fn private_variant_and_credential_responses_bypass_the_cache() -> TestResult {
    for (policy, headers) in [
        ("Cache-Control: no-store", "[]"),
        ("Cache-Control: private, max-age=60", "[]"),
        (
            "Cache-Control: public, max-age=60\r\nSet-Cookie: secret=value",
            "[]",
        ),
        ("Cache-Control: public, max-age=60\r\nVary: Accept", "[]"),
        (
            "Cache-Control: public, max-age=60",
            r#"[["authorization","Bearer SECRET"]]"#,
        ),
    ] {
        let fixture = Fixture::start(policy).await?;
        let session = api::PreparedSession::new(&fixture.tool()?.to_string(), Default::default())?;
        for _ in 0..2 {
            session
                .prepare_call(r#"{"q":"one"}"#, headers)?
                .execute()
                .await?;
        }
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 2, "{policy}");
    }
    Ok(())
}

#[tokio::test]
async fn invalid_success_output_is_rejected_before_it_can_enter_cache() -> TestResult {
    let fixture = Fixture::start("Cache-Control: public, max-age=60").await?;
    let session = api::PreparedSession::new(&fixture.tool()?.to_string(), Default::default())?;
    fixture.invalid.store(true, Ordering::SeqCst);
    let error = session
        .prepare_call(r#"{"q":"one"}"#, "[]")?
        .execute()
        .await
        .err()
        .ok_or("invalid output was accepted")?;
    let (code, message) = api::public_error(&error);
    assert_eq!(code, "REIFY_SCHEMA");
    assert!(!message.contains("SECRET"));
    fixture.invalid.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        session
            .prepare_call(r#"{"q":"one"}"#, "[]")?
            .execute()
            .await?;
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn get_body_variants_never_reuse_a_url_only_response() -> TestResult {
    let fixture = Fixture::start("Cache-Control: public, max-age=60").await?;
    let mut tool = fixture.tool()?;
    tool["execution"]["upstream_url_template"] = json!(format!("{}/items", fixture.url));
    tool["execution"]["query_param_mappings"] = json!({});
    tool["execution"]["body_template"] = json!({"q":"{q}"});
    let session = api::PreparedSession::new(&tool.to_string(), Default::default())?;
    for q in ["one", "two"] {
        session
            .prepare_call(&json!({"q":q}).to_string(), "[]")?
            .execute()
            .await?;
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    Ok(())
}
