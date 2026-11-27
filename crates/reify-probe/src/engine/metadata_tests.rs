use super::*;

fn event(method: &str, params: Value) -> CdpEvent {
    CdpEvent {
        method: format!("Network.{method}"),
        params,
        session_id: Some("page".into()),
    }
}

fn request(headers: Value) -> CdpEvent {
    event(
        "requestWillBeSent",
        json!({"requestId":"r","type":"Fetch","request":{
            "url":"https://example.com/api","method":"GET","headers":headers
        }}),
    )
}

fn target() -> Url {
    Url::parse("https://example.com").unwrap()
}

#[test]
fn malformed_response_metadata_never_panics_or_keeps_a_pending_frame() {
    let mut capture = Capture::default();
    capture.event(&mut request(json!({})), &target()).unwrap();
    let error = capture
        .event(
            &mut event(
                "responseReceived",
                json!({"requestId":"r","response":false}),
            ),
            &target(),
        )
        .unwrap_err();
    assert!(!error.to_string().contains("private-value"));
    assert!(capture.pending.is_empty());
    assert!(capture.completed.is_empty());
}

#[test]
fn fractional_status_is_not_truncated_into_a_successful_response() {
    let mut capture = Capture::default();
    capture.event(&mut request(json!({})), &target()).unwrap();
    let error = capture
        .event(
            &mut event(
                "responseReceived",
                json!({"requestId":"r","response":{
                    "status":200.5,"headers":{},"mimeType":"application/json"
                }}),
            ),
            &target(),
        )
        .unwrap_err();
    assert!(!error.to_string().contains("private-value"));
    assert!(capture.pending.is_empty());
    assert!(capture.completed.is_empty());
}

#[test]
fn excessive_request_headers_are_rejected_before_retention_or_auth_extraction() {
    let mut headers: serde_json::Map<String, Value> = (0..128)
        .map(|i| (format!("x-{i}"), json!("private-value")))
        .collect();
    headers.insert("Authorization".into(), json!("Bearer private-value"));
    let mut capture = Capture::default();
    let error = capture
        .event(&mut request(Value::Object(headers)), &target())
        .unwrap_err();
    assert!(matches!(error, ReifyError::CapacityExceeded(_)));
    assert!(capture.pending.is_empty());
    assert!(capture.auth.finish().authorization_header.is_none());
}

#[test]
fn excessive_response_headers_retire_the_correlated_request() {
    let mut capture = Capture::default();
    capture.event(&mut request(json!({})), &target()).unwrap();
    let error = capture.event(
        &mut event("responseReceived", json!({"requestId":"r","response":{
            "status":200,"headers":{"x-private":"s".repeat(65_537)},"mimeType":"application/json"
        }})),
        &target(),
    ).unwrap_err();
    assert!(!error.to_string().contains("private-value"));
    assert!(capture.pending.is_empty());
    assert!(capture.completed.is_empty());
}

#[test]
fn ordinary_metadata_still_produces_a_captured_response() {
    let mut capture = Capture::default();
    capture
        .event(
            &mut request(json!({"Authorization":"Bearer fixture"})),
            &target(),
        )
        .unwrap();
    capture.event(
        &mut event("responseReceived", json!({"requestId":"r","response":{
            "status":200.0,"headers":{"Content-Type":"application/json"},"mimeType":"application/json"
        }})),
        &target(),
    ).unwrap();
    assert!(
        capture
            .event(
                &mut event("loadingFinished", json!({"requestId":"r"})),
                &target()
            )
            .unwrap()
            .is_some()
    );
}

#[test]
fn invalid_replacement_cannot_reuse_a_prior_status_or_publish_new_csrf() {
    for response in [
        json!(null),
        json!(false),
        json!(7),
        json!("private-value"),
        json!([]),
        json!({}),
        json!({"status":200}),
        json!({"status":200,"headers":{"x-csrf-token":null}}),
        json!({"status":"200","headers":{"x-csrf-token":"private-value"}}),
        json!({"status":200.5,"headers":{"x-csrf-token":"private-value"}}),
    ] {
        let mut capture = Capture::default();
        capture.event(&mut request(json!({})), &target()).unwrap();
        capture.event(&mut event("responseReceived", json!({"requestId":"r","response":{
            "status":200,"headers":{"x-csrf-token":"prior-value"},"mimeType":"application/json"
        }})), &target()).unwrap();
        let error = capture
            .event(
                &mut event(
                    "responseReceived",
                    json!({"requestId":"r","response":response}),
                ),
                &target(),
            )
            .unwrap_err();
        assert!(matches!(error, ReifyError::ProtocolViolation(_)));
        assert!(!format!("{error:?}").contains("private-value"));
        assert!(capture.pending.is_empty());
        assert!(
            capture
                .event(
                    &mut event("loadingFinished", json!({"requestId":"r"})),
                    &target()
                )
                .unwrap()
                .is_none()
        );
        assert!(capture.completed.is_empty());
        assert_eq!(capture.next, 1);
        // A rejected correlation consumes its original admission, but cannot
        // prevent a new valid exchange from being observed.
        capture.event(&mut request(json!({})), &target()).unwrap();
        assert_eq!(capture.pending.len(), 1);
        assert_eq!(capture.next, 2);
        assert_eq!(
            capture.auth.finish().csrf_tokens["x-csrf-token"],
            "prior-value"
        );
    }
}

#[test]
fn header_admission_preserves_scope_and_ignores_uncorrelated_responses() {
    let mut capture = Capture::default();
    for url in [
        "https://foreign.example/api",
        "https://example.com/picture.png",
    ] {
        let mut request = request(json!({"Authorization":"s".repeat(70_000)}));
        request.params["request"]["url"] = json!(url);
        capture.event(&mut request, &target()).unwrap();
    }
    capture
        .event(
            &mut event(
                "responseReceived",
                json!({"requestId":"unknown","response":false}),
            ),
            &target(),
        )
        .unwrap();
    assert_eq!(capture.next, 0);
    assert!(capture.pending.is_empty());
    assert!(capture.auth.finish().authorization_header.is_none());
}

#[test]
fn malformed_request_metadata_never_installs_partial_credentials() {
    for request_value in [
        json!(null),
        json!(true),
        json!(42),
        json!("private-value"),
        json!([]),
        json!({}),
        json!({"url":false}),
        json!({"url":"https://example.com/api","method":"GET"}),
        json!({"url":"https://example.com/api","headers":{"Authorization":"private-value"},"method":7}),
        json!({"url":"https://example.com/api","headers":{"Authorization":"private-value","x-bad":false},"method":"GET"}),
    ] {
        let mut capture = Capture::default();
        let error = capture
            .event(
                &mut event(
                    "requestWillBeSent",
                    json!({"requestId":"r","type":"Fetch","request":request_value}),
                ),
                &target(),
            )
            .unwrap_err();
        assert!(matches!(error, ReifyError::ProtocolViolation(_)));
        assert!(!error.to_string().contains("private-value"));
        assert!(capture.pending.is_empty());
        assert_eq!(capture.next, 0);
        assert!(capture.auth.finish().authorization_header.is_none());
    }
}

#[test]
fn unavailable_mutation_body_still_contributes_auth_from_valid_scoped_metadata() {
    let mut capture = Capture::default();
    let mut event =
        request(json!({"Content-Type":"application/json","Authorization":"Bearer fixture"}));
    event.params["request"]["method"] = json!("POST");
    event.params["request"]["hasPostData"] = json!(true);
    capture.event(&mut event, &target()).unwrap();
    assert!(capture.pending.is_empty());
    assert_eq!(capture.next, 0);
    assert_eq!(
        capture.auth.finish().authorization_header.as_deref(),
        Some("Bearer fixture")
    );
}

#[test]
fn generated_wire_metadata_matches_an_independent_admission_model() {
    let mut random = 0x3c12_f987_u32;
    for iteration in 0..512 {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let count = (random as usize >> 8) % 132;
        let mut headers: serde_json::Map<String, Value> = (0..count)
            .map(|i| {
                (
                    format!("x-{i}"),
                    json!("é".repeat((random as usize + i) % 32)),
                )
            })
            .collect();
        if iteration % 11 == 0 {
            headers.insert("x-large".into(), json!("v".repeat(65_530)));
        }
        if iteration % 17 == 0 {
            headers.insert("x-malformed".into(), json!(["private-value"]));
        }
        let accepted = headers.len() <= 128
            && headers.values().all(Value::is_string)
            && headers
                .iter()
                .map(|(k, v)| k.len() + v.as_str().map_or(0, str::len))
                .sum::<usize>()
                <= 65_536;
        // Exercise the same owned values produced by the actual wire decoder.
        let raw = json!({"method":"Network.requestWillBeSent","sessionId":"page","params":{
            "requestId":"r","type":"Fetch","request":{"url":"https://example.com/api","method":"GET","headers":headers}
        }}).to_string();
        let crate::cdp::Incoming::Event(mut event) = crate::cdp::parse_message(&raw).unwrap()
        else {
            panic!("expected event")
        };
        let mut capture = Capture::default();
        assert_eq!(
            capture.event(&mut event, &target()).is_ok(),
            accepted,
            "case {iteration}"
        );
        assert_eq!(capture.pending.len(), usize::from(accepted));
        assert_eq!(capture.next, u64::from(accepted));
    }
}

#[path = "../../../../test-support/environment.rs"]
mod environment;

async fn observe_wire(
    events: Vec<CdpEvent>,
) -> Option<(Capture, Result<(), ReifyError>, Vec<String>)> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let listener = environment::loopback_listener().await?;
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        for event in events {
            socket.send(Message::Text(json!({"method":event.method,"sessionId":event.session_id,"params":event.params}).to_string())).await.unwrap();
        }
        let mut calls = Vec::new();
        tokio::pin!(stopped);
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                incoming = socket.next() => {
                    let Some(Ok(Message::Text(text))) = incoming else { break; };
                    let request: Value = serde_json::from_str(&text).unwrap();
                    calls.push(request["method"].as_str().unwrap().to_owned());
                    socket.send(Message::Text(json!({"id":request["id"],"result":{"body":"{\"id\":7}","base64Encoded":false}}).to_string())).await.unwrap();
                }
            }
        }
        calls
    });
    let mut client = CdpClient::connect(&format!("ws://{address}"))
        .await
        .unwrap();
    let mut events = client.take_events().unwrap();
    let mut capture = Capture::default();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        capture.observe(&client, "page", &target(), &mut events, None),
    )
    .await
    .unwrap();
    let _ = stop.send(());
    let calls = server.await.unwrap();
    Some((capture, result, calls))
}

#[tokio::test]
async fn actual_cdp_socket_propagates_metadata_errors_without_fetching_bodies() {
    for response in [
        json!(false),
        json!({"status":200.5,"headers":{}}),
        json!({"status":200,"headers":{"x-private":"s".repeat(65_537)}}),
    ] {
        let Some((capture, result, calls)) = observe_wire(vec![
            request(json!({})),
            event(
                "responseReceived",
                json!({"requestId":"r","response":response}),
            ),
            event("loadingFinished", json!({"requestId":"r"})),
        ])
        .await
        else {
            return;
        };
        assert!(result.is_err());
        assert!(calls.is_empty());
        assert!(capture.pending.is_empty());
        assert!(capture.completed.is_empty());
    }
}

#[tokio::test]
async fn actual_cdp_socket_preserves_successful_capture_after_bad_session_events() {
    let mut other = event(
        "responseReceived",
        json!({"requestId":"r","response":false}),
    );
    other.session_id = Some("other-page".into());
    let mut loaded = event("unused", json!({}));
    loaded.method = "Page.loadEventFired".into();
    let Some((capture, result, calls)) = observe_wire(vec![
        request(json!({"Authorization":"Bearer fixture"})), other,
        event("responseReceived", json!({"requestId":"r","response":{"status":200,"headers":{"Content-Type":"application/json"},"mimeType":"application/json"}})),
        event("loadingFinished", json!({"requestId":"r"})), loaded,
    ]).await else { return; };
    result.unwrap();
    assert_eq!(calls, ["Network.getResponseBody"]);
    assert_eq!(capture.completed.len(), 1);
    assert_eq!(capture.completed[0].1.response_body, Some(json!({"id":7})));
    assert_eq!(
        capture.auth.finish().authorization_header.as_deref(),
        Some("Bearer fixture")
    );
}
