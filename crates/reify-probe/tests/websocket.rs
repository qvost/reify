//! Real Chromium fixture for the complete CDP filter/correlation/synthesis path.
use axum::{Router, body::Body, response::Html, routing::get};
use futures_util::{SinkExt, StreamExt, stream};
use reify_core::domain::{Target, ToolKind};
use reify_probe::{ProbeEngine, process};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

#[tokio::test]
#[allow(clippy::result_large_err)] // Tungstenite fixes the callback's response error type.
async fn chromium_captures_live_websocket_and_sse_without_waiting_for_their_connections_to_close() {
    let Ok(binary) = process::discover() else {
        eprintln!("skipping real WebSocket CDP fixture: Chromium not installed");
        return;
    };
    let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let document = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}/quotes", ws.local_addr().unwrap());
    let target = Target::new(
        &format!("http://{}/", document.local_addr().unwrap()),
        Some("search quotes".into()),
    )
    .unwrap();
    let expected_origin = target.url.origin().ascii_serialization();
    let ws_task = tokio::spawn(async move {
        let (socket, _) = ws.accept().await.unwrap();
        let mut socket =
            accept_hdr_async(socket, move |request: &Request, mut response: Response| {
                assert_eq!(request.headers()["origin"], expected_origin);
                response
                    .headers_mut()
                    .insert("sec-websocket-protocol", "reify.json".parse().unwrap());
                Ok(response)
            })
            .await
            .unwrap();
        let sent = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&sent).unwrap(),
            json!({"op":"subscribe","symbol":"private-observed"})
        );
        for sequence in 1..=2 {
            socket
                .send(Message::Text(
                    json!({"quotes":[{"sequence":sequence,"price":1.5}]}).to_string(),
                ))
                .await
                .unwrap();
        }
        // Stay live throughout probe completion.
        while socket.next().await.is_some_and(|message| message.is_ok()) {}
    });
    let html = format!(
        r#"<!doctype html><title>Quotes</title><main>Live quotes</main>
        <script>const socket = new WebSocket({url}, 'reify.json');
        socket.onopen = () => socket.send(JSON.stringify({{op:'subscribe',symbol:'private-observed'}}));
        const events = new EventSource('/events');</script>"#,
        url = serde_json::to_string(&ws_url).unwrap()
    );
    let doc_task = tokio::spawn(async move {
        axum::serve(
            document,
            Router::new()
                .route(
                    "/",
                    get(move || {
                        let html = html.clone();
                        async move { Html(html) }
                    }),
                )
                .route(
                    "/events",
                    get(|| async {
                        let chunks = stream::iter([Ok::<_, std::io::Error>(
                            "data: {\"quotes\":[{\"sequence\":3}]}\n\n",
                        )])
                        .chain(stream::pending());
                        (
                            [("content-type", "text/event-stream")],
                            Body::from_stream(chunks),
                        )
                    }),
                ),
        )
        .await
        .unwrap();
    });
    let started = Instant::now();
    let output = ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "long-lived streams blocked capture completion"
    );
    let websocket: Vec<_> = output
        .frames
        .iter()
        .filter(|frame| frame.is_websocket())
        .collect();
    assert_eq!(websocket.len(), 2);
    for frame in websocket {
        assert_eq!(
            frame.request_body,
            Some(json!([{"op":"subscribe","symbol":"private-observed"}]))
        );
        assert_eq!(
            frame.response_headers["sec-websocket-protocol"],
            "reify.json"
        );
    }
    assert!(output.frames.iter().any(|frame| {
        frame
            .response_headers
            .get("x-reify-stream")
            .is_some_and(|kind| kind == "sse")
    }));
    let tools = reify_synth::SynthEngine::new()
        .synthesize(&target, &output.frames, &output.auth)
        .unwrap()
        .tools;
    assert!(
        tools
            .iter()
            .any(|tool| tool.execution_mode == ToolKind::WebSocketSubscription)
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool.execution_mode == ToolKind::StreamSubscription)
    );
    for tool in tools {
        assert!(
            !tool
                .definition
                .to_mcp_value()
                .unwrap()
                .to_string()
                .contains("private-observed")
        );
    }
    ws_task.abort();
    doc_task.abort();
}
