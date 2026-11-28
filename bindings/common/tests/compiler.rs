use reify_bindings as api;
use reify_core::{
    cache::CacheKey,
    domain::{AuthContext, CapturedFrame, CompiledTool, Target},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const CAPTURES: &str = include_str!("../../fixtures/captures.json");
type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn core_normalization_and_keys_are_identical() -> TestResult {
    let target = Target::new(
        "HTTPS://Example.COM/items///#fragment",
        Some("  SEARCH\tRust ".into()),
    )?;
    let bound: Target = serde_json::from_str(&api::normalize_target_json(
        "HTTPS://Example.COM/items///#fragment",
        Some("  SEARCH\tRust ".into()),
    )?)?;
    assert_eq!(bound, target);
    assert_eq!(
        api::cache_key("https://example.com/other", target.goal.clone())?,
        CacheKey::from_target(&target).to_hex()
    );
    assert_eq!(
        api::public_error(
            &api::normalize_target_json("https://user:SECRET@example.com", None)
                .expect_err("credentials")
        )
        .0,
        "REIFY_INVALID_TARGET"
    );
    Ok(())
}

#[test]
fn schema_uses_the_real_inducer_without_integer_rounding() -> TestResult {
    let samples = r#"[{"id":18446744073709551615,"text":"café"},{"id":1,"optional":true}]"#;
    let values: Vec<Value> = serde_json::from_str(samples)?;
    let schema: Value = serde_json::from_str(&api::induce_schema_json(samples)?)?;
    assert_eq!(schema, reify_synth::schema::induce(&values)?);
    assert_eq!(schema["properties"]["id"]["type"], "integer");
    for sample in &values {
        assert!(jsonschema::is_valid(&schema, sample));
    }
    assert_eq!(api::induce_schema_json("[]")?, "{}");
    Ok(())
}

#[test]
fn synthesis_and_rendering_roundtrip_native_protocol_types() -> TestResult {
    let target = Target::new("http://127.0.0.1:1", Some("search items".into()))?;
    let frames: Vec<CapturedFrame> = serde_json::from_str(CAPTURES)?;
    let direct =
        reify_synth::SynthEngine::new().synthesize(&target, &frames, &AuthContext::default())?;
    let bound: Value = serde_json::from_str(&api::synthesize_json(
        target.url.as_str(),
        CAPTURES,
        target.goal.clone(),
        None,
    )?)?;
    let tools: Vec<CompiledTool> = serde_json::from_value(bound["tools"].clone())?;
    assert_eq!(tools, direct.tools);
    assert_eq!(bound["primary_tool_name"], direct.primary_tool_name);
    let rendered: Value = serde_json::from_str(&api::render_request_json(
        &serde_json::to_string(&tools[0])?,
        r#"{"q":"café & tea"}"#,
    )?)?;
    assert_eq!(
        rendered,
        json!({"url":"http://127.0.0.1:1/items?q=caf%C3%A9+%26+tea", "method":"GET", "body":null, "content_type":null})
    );
    assert!(api::render_request_json(&serde_json::to_string(&tools[0])?, r#"{"q":1}"#).is_err());
    Ok(())
}

#[tokio::test]
async fn prepared_session_reuses_validator_and_one_pooled_connection() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let host = format!("http://{}", listener.local_addr()?);
    let base = format!("{host}/");
    let server = tokio::spawn(async move {
        async {
            let (mut socket, _) = listener.accept().await?;
            let mut request_lines = Vec::new();
            for _ in 0..2 {
                let mut request = Vec::new();
                let mut byte = [0; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    if socket.read(&mut byte).await? == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "connection closed before request headers",
                        )
                        .into());
                    }
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request)?;
                let line = request.lines().next().unwrap_or_default().to_owned();
                let query = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|target| target.split_once("?q="))
                    .map(|(_, q)| q.to_owned())
                    .unwrap_or_default();
                request_lines.push(line);
                let body = format!("{{\"items\":[{{\"title\":\"{query}\"}}]}}");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await?;
                socket.flush().await?;
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(request_lines)
        }
        .await
    });

    let captures = CAPTURES.replace("http://127.0.0.1:1", &host);
    let catalog: Value = serde_json::from_str(&api::synthesize_json(
        &base,
        &captures,
        Some("search items".into()),
        None,
    )?)?;
    let tool_json = catalog["tools"][0].to_string();
    let session = api::PreparedSession::new(
        &tool_json,
        api::TransportOptions {
            timeout_ms: 3_000,
            connect_timeout_ms: 1_000,
            ..Default::default()
        },
    )?;

    for query in ["prepared-one", "prepared-two"] {
        let pending = session.prepare_call(&json!({"q":query}).to_string(), "[]")?;
        let response = tokio::time::timeout(Duration::from_secs(4), pending.execute()).await??;
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body)?;
        assert_eq!(body["items"][0]["title"], query);
    }
    assert!(!session.is_closed());
    session.close()?;
    assert!(session.is_closed());
    assert!(
        session
            .prepare_call(r#"{"q":"after-close"}"#, "[]")
            .is_err()
    );

    let requests = tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server timeout")
        .expect("server task")
        .expect("fixture IO");
    assert_eq!(requests.len(), 2);
    assert!(requests[0].starts_with("GET /items?q=prepared-one HTTP/1.1"));
    assert!(requests[1].starts_with("GET /items?q=prepared-two HTTP/1.1"));
    Ok(())
}

#[test]
fn workflow_compilation_delegates_to_pinned_native_plans() -> TestResult {
    let catalog: Value = serde_json::from_str(&api::synthesize_json(
        "http://127.0.0.1:1",
        CAPTURES,
        None,
        None,
    )?)?;
    let name = &catalog["tools"][0]["definition"]["name"];
    let recipe = json!({"name":"search_twice","description":"Search then refine.",
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "steps":[{"id":"first","tool":name,"arguments":{"q":"rust"}},
            {"id":"second","tool":name,"arguments":{"q":null},"bindings":[{"target":"/q","source":{"from":"step","step":"first","path":"$.items[0].title"}}]}],
        "output":{"from":"step","step":"second","path":"$.items"}});
    let compiled = api::compile_workflow_json(&recipe.to_string(), &catalog["tools"].to_string())?;
    let tool: CompiledTool = serde_json::from_str(&compiled)?;
    let native = reify_synth::workflow::compile(
        &serde_json::from_value(recipe)?,
        &serde_json::from_value::<Vec<CompiledTool>>(catalog["tools"].clone())?,
    )?;
    assert_eq!(tool, native);
    assert!(api::render_request_json(&compiled, "{}").is_err());
    Ok(())
}

#[test]
fn compiler_boundaries_reject_malformed_deep_and_oversized_inputs() -> TestResult {
    for malformed in [
        "{}".to_owned(),
        "[NaN]".into(),
        format!("{}0{}", "[".repeat(150), "]".repeat(150)),
    ] {
        assert!(api::induce_schema_json(&malformed).is_err());
    }
    let too_many = vec![Value::Null; api::MAX_SAMPLES + 1];
    assert_eq!(
        api::public_error(
            &api::induce_schema_json(&serde_json::to_string(&too_many)?).expect_err("sample bound")
        )
        .0,
        "REIFY_CAPACITY"
    );
    let large = " ".repeat(api::MAX_JSON_BYTES + 1);
    assert_eq!(
        api::public_error(&api::induce_schema_json(&large).expect_err("byte bound")).0,
        "REIFY_CAPACITY"
    );
    // Small input can expand to a much larger schema. The serialized output has
    // an independent cap, including JSON escaping and punctuation.
    let fields: serde_json::Map<String, Value> = (0..110_000)
        .map(|i| (format!("field_{i}"), Value::Null))
        .collect();
    let samples = json!([fields]).to_string();
    assert!(samples.len() < api::MAX_JSON_BYTES);
    assert_eq!(
        api::public_error(&api::induce_schema_json(&samples).expect_err("output bound")).0,
        "REIFY_CAPACITY"
    );
    assert!(api::synthesize_json("https://example.com", "[{}]", None, None).is_err());
    assert!(api::synthesize_json("https://example.com", "[]", None, Some("{}")).is_err());
    Ok(())
}

#[test]
fn rendering_preserves_json_integers_and_real_form_encoding() -> TestResult {
    for (mime, body, expected) in [
        (
            "application/json",
            json!({"id":u64::MAX,"enabled":true}),
            "{\"enabled\":true,\"id\":18446744073709551615}",
        ),
        (
            "application/x-www-form-urlencoded",
            json!({"q":"café & tea","tag":["a","b"]}),
            "q=caf%C3%A9+%26+tea&tag=a&tag=b",
        ),
    ] {
        let mut frames: Vec<Value> = serde_json::from_str(CAPTURES)?;
        frames.truncate(1);
        frames[0]["url"] = json!("http://127.0.0.1:1/items");
        frames[0]["method"] = json!("POST");
        frames[0]["request_headers"] = json!({"content-type":mime});
        frames[0]["request_body"] = body.clone();
        let output: Value = serde_json::from_str(&api::synthesize_json(
            "http://127.0.0.1:1",
            &serde_json::to_string(&frames)?,
            None,
            None,
        )?)?;
        let rendered: Value = serde_json::from_str(&api::render_request_json(
            &output["tools"][0].to_string(),
            &json!({"body":body}).to_string(),
        )?)?;
        assert_eq!(rendered["body"], expected);
        assert_eq!(rendered["content_type"], mime);
        assert_eq!(rendered["method"], "POST");
    }
    Ok(())
}

#[test]
fn auth_induction_marks_requirements_without_replaying_credentials() -> TestResult {
    let auth = json!({"cookies":{},"authorization_header":"Bearer SECRET","csrf_tokens":{},"custom_headers":{},"expires_at":null});
    let output = api::synthesize_json(
        "http://127.0.0.1:1",
        CAPTURES,
        None,
        Some(&auth.to_string()),
    )?;
    assert!(!output.contains("SECRET"));
    let value: Value = serde_json::from_str(&output)?;
    assert_eq!(
        value["tools"][0]["execution"]["required_auth_keys"],
        json!(["authorization"])
    );
    Ok(())
}

#[test]
fn utf8_renderer_supports_grpc_web_text_and_rejects_binary_instead_of_corrupting_bytes()
-> TestResult {
    use reify_core::domain::{BodyEncoding, ResourceType};
    let mut frames: Vec<CapturedFrame> = serde_json::from_str(CAPTURES)?;
    let mut frame = frames.remove(0);
    frame.url = "http://127.0.0.1:1/Service/Call".parse()?;
    frame.method = "POST".into();
    frame.resource_type = ResourceType::Fetch;
    frame.request_body =
        Some(json!({"fields":[{"number":1,"wireType":0,"value":"18446744073709551615"}]}));
    frame.response_body = Some(json!({"messages":[],"trailers":{"grpc-status":"0"}}));
    for encoding in [BodyEncoding::GrpcWebText, BodyEncoding::GrpcWeb] {
        let format = encoding.grpc_web().ok_or("missing format")?;
        frame
            .request_headers
            .insert("content-type".into(), format.content_type().into());
        let target = Target::new("http://127.0.0.1:1", None)?;
        let tool = reify_synth::SynthEngine::new()
            .synthesize(
                &target,
                std::slice::from_ref(&frame),
                &AuthContext::default(),
            )?
            .tools
            .remove(0);
        let args =
            json!({"body":{"fields":[{"number":1,"wireType":0,"value":"18446744073709551615"}]}});
        let rendered = api::render_request_json(&serde_json::to_string(&tool)?, &args.to_string());
        if format.text {
            let rendered: Value = serde_json::from_str(&rendered?)?;
            assert_eq!(rendered["content_type"], format.content_type());
            assert_eq!(
                format
                    .decode_request(rendered["body"].as_str().ok_or("missing body")?.as_bytes())?,
                args["body"]
            );
        } else {
            assert!(rendered.is_err());
        }
    }
    Ok(())
}
