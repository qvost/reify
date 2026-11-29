use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    routing::any,
};
use http::{Request, StatusCode};
use reify_core::{
    domain::{CompiledTool, ToolKind, WebSocketSpec},
    mcp::{PROTOCOL_VERSION, ToolMetadata},
};
use serde_json::json;
use tower::ServiceExt;

async fn failed_endpoint(kind: ToolKind, status: StatusCode, accept: &str, resource: bool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(any(move || async move {
                (status, "private-upstream-body token=private")
            })),
        )
        .into_future(),
    );
    let target = Target::new(&url, None).unwrap();
    let mut tool: CompiledTool = serde_json::from_value(json!({
        "definition":{"name":"items", "description":"Read items.", "inputSchema":{"type":"object","properties":{}}},
        "execution":{"upstream_url_template":url, "http_method":"GET", "query_param_mappings":{}, "body_template":null, "required_auth_keys":[]}
    })).unwrap();
    tool.execution_mode = kind;
    tool.is_mutation = kind.is_mutating("GET");
    if kind == ToolKind::StreamSubscription {
        tool.definition.metadata = Some(ToolMetadata {
            tags: vec!["graphql".into()],
            source_endpoint: None,
        });
    }
    if kind == ToolKind::WebSocketSubscription {
        tool.execution.upstream_url_template = url.replacen("http", "ws", 1);
        tool.definition.output_schema = Some(json!({
            "type":"object","properties":{"messages":{"type":"array","items":{}}},
            "required":["messages"]
        }));
        tool.execution.websocket = Some(WebSocketSpec {
            origin: target.url.origin().ascii_serialization(),
            subprotocol: None,
        });
    }
    let app = CachedApp {
        target: target.clone(),
        tools: vec![tool],
        auth: Default::default(),
        created_at: std::time::Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    };
    let key = app.key();
    let store = ServerStore::new();
    store.insert(key, app).await.unwrap();
    let (entered, mut observed) = mpsc::unbounded_channel();
    let server = crate::ReifyServer::with_builder_and_store(
        Arc::new(ControlledBuilder { entered }),
        store.clone(),
    );
    let mounted = server.mount(target).await.unwrap();
    let mut queue = server
        .state
        .healing
        .inner
        .receiver
        .lock()
        .unwrap()
        .take()
        .unwrap();
    let (method, params) = if resource {
        (
            "resources/read",
            json!({"uri":format!("reify://{}/content", mounted.app.target.url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())}),
        )
    } else {
        ("tools/call", json!({"name":"items","arguments":{}}))
    };
    let mut body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    body["params"]["_meta"] = json!({"reify/mount":mounted.token, "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION, "io.modelcontextprotocol/clientCapabilities":{}});
    let mut request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("mcp-method", method)
        .header("mcp-protocol-version", PROTOCOL_VERSION);
    request = request.header(
        "mcp-name",
        reify_core::mcp::encode_header_value(if resource {
            body["params"]["uri"].as_str().unwrap()
        } else {
            "items"
        })
        .unwrap(),
    );
    let response = server
        .router()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!text.contains("private-upstream-body"), "{text}");
    assert!(!text.contains("token=private"), "{text}");
    assert!(text.contains("endpoint removed or not found"), "{text}");
    let pending = queue.try_recv().unwrap();
    assert_eq!(pending.key, key);
    assert!(Arc::ptr_eq(
        &pending.current(&store).await.unwrap(),
        &mounted.app
    ));
    assert!(queue.try_recv().is_err());
    assert!(observed.try_recv().is_err());
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn document_and_subscription_failures_observe_removed_endpoints_in_json_and_sse() {
    for kind in [
        ToolKind::DocumentReader,
        ToolKind::StreamSubscription,
        ToolKind::WebSocketSubscription,
    ] {
        for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
            for accept in ["application/json", "text/event-stream"] {
                failed_endpoint(kind, status, accept, false).await;
            }
        }
    }
}

#[tokio::test]
async fn exported_document_failures_observe_and_redact_removed_endpoints() {
    for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
        failed_endpoint(ToolKind::DocumentReader, status, "application/json", true).await;
    }
}
