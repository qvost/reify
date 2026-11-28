use axum::{Router, body::Bytes, extract::State, routing::any};
use http::{HeaderMap, Method};
use reify_core::{
    domain::{AuthContext, CapturedFrame, ResourceType, Target, decode_form},
    mcp::ContentBlock,
};
use reify_server::proxy::UpstreamProxy;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[tokio::test]
async fn synthesized_forms_replay_exact_encoding_once_and_validate_before_sending() {
    async fn upstream(
        State(calls): State<Arc<AtomicUsize>>,
        method: Method,
        headers: HeaderMap,
        body: Bytes,
    ) -> String {
        calls.fetch_add(1, Ordering::SeqCst);
        assert!([Method::POST, Method::PUT, Method::PATCH].contains(&method));
        assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
        let form = decode_form(std::str::from_utf8(&body).unwrap()).unwrap();
        assert_eq!(
            form,
            json!({"name":"Grace", "tag":["rust","mcp"], "message":"Hello & café"})
        );
        "accepted".into()
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/contact", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/contact", any(upstream))
        .with_state(Arc::clone(&calls));
    let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&url, None).unwrap();
    let proxy = UpstreamProxy::new().unwrap();
    for method in ["POST", "PUT", "PATCH"] {
        let frame = CapturedFrame {
            id: uuid::Uuid::new_v4(),
            url: url.parse().unwrap(),
            method: method.into(),
            request_headers: HashMap::from([(
                "content-type".into(),
                "application/x-www-form-urlencoded".into(),
            )]),
            request_body: Some(json!({"name":"Ada", "tag":["old"], "message":"Hello"})),
            status_code: 200,
            response_headers: HashMap::from([("content-type".into(), "text/html".into())]),
            response_body: None,
            timestamp: chrono::Utc::now(),
            resource_type: ResourceType::Other,
        };
        let tool = reify_synth::SynthEngine::new()
            .synthesize(&target, &[frame], &AuthContext::default())
            .unwrap()
            .tools
            .remove(0);
        let args = json!({"body":{"name":"Grace", "tag":["rust","mcp"], "message":"Hello & café"}});
        let response = proxy
            .execute(&tool, &args, &AuthContext::default())
            .await
            .unwrap();
        assert!(!response.result.is_error);
        assert_eq!(
            response.result.content,
            vec![ContentBlock::Text {
                text: "<untrusted-upstream-content>\naccepted\n</untrusted-upstream-content>"
                    .into()
            }]
        );
        assert!(
            proxy
                .execute(
                    &tool,
                    &json!({"body":{"name":"Grace"}}),
                    &AuthContext::default()
                )
                .await
                .is_err()
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    job.abort();
}
