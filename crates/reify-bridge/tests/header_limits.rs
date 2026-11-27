use axum::body::{Body, to_bytes};
use http::{Request, StatusCode};
use reify_bridge::{
    BridgeServer, ForwardRequest, ForwardResponse, ForwardTransport, HttpTransport, ResponseBody,
    store::SessionStore,
};
use reify_core::{ReifyError, domain::AuthContext};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const TOKEN: &str = "development-header-limit-test-token";

#[derive(Default)]
struct Recorder(Mutex<Vec<ForwardRequest>>);
impl ForwardTransport for Recorder {
    fn forward(
        &self,
        request: ForwardRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ForwardResponse, ReifyError>> + Send + '_>> {
        self.0.lock().unwrap().push(request);
        Box::pin(async {
            Ok(ForwardResponse {
                status: 200,
                headers: HashMap::new(),
                body: ResponseBody::Text("ok".into()),
            })
        })
    }
}

fn fields(count: usize) -> HashMap<String, String> {
    (0..count)
        .map(|index| (format!("x-{index}"), "v".into()))
        .collect()
}
fn request(headers: HashMap<String, String>) -> ForwardRequest {
    ForwardRequest {
        target_url: "http://127.0.0.1:1/".parse().unwrap(),
        method: "POST".into(),
        headers,
        body: None,
    }
}
async fn forward(bridge: &BridgeServer, request: ForwardRequest) -> StatusCode {
    let response = bridge
        .router()
        .oneshot(
            Request::post("/forward")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&request).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("secret-value"));
    status
}

#[tokio::test]
async fn forward_admission_checks_fields_and_bytes_before_injected_transport() {
    let recorder = Arc::new(Recorder::default());
    let bridge = BridgeServer::with_transport(recorder.clone(), TOKEN.into()).unwrap();
    for headers in [
        fields(129),
        fields(40_000),
        HashMap::from([("x".into(), "secret-value".repeat(6000))]),
    ] {
        assert_eq!(
            forward(&bridge, request(headers)).await,
            StatusCode::BAD_REQUEST
        );
        assert!(recorder.0.lock().unwrap().is_empty());
    }
    for headers in [
        fields(128),
        HashMap::from([("x".into(), "v".repeat(65_535))]),
    ] {
        assert_eq!(forward(&bridge, request(headers)).await, StatusCode::OK);
    }
    assert_eq!(recorder.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn direct_http_forward_rejects_maps_beyond_dependency_capacity() {
    let transport = HttpTransport::new().unwrap();
    assert!(matches!(
        transport.forward(request(fields(40_000))).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert!(matches!(
        transport
            .forward(request(HashMap::from([("x".into(), "v".repeat(65_536))])))
            .await,
        Err(ReifyError::CapacityExceeded(_))
    ));
}

#[tokio::test]
async fn failed_credential_replacements_preserve_host_and_origin_sessions() {
    let store = SessionStore::new();
    let origin = "http://127.0.0.1:1/".parse().unwrap();
    for exact_origin in [false, true] {
        let original = AuthContext {
            authorization_header: Some("Bearer original".into()),
            ..Default::default()
        };
        let excess = AuthContext {
            custom_headers: fields(40_000),
            ..Default::default()
        };
        if exact_origin {
            store
                .insert_origin(&origin, original.clone())
                .await
                .unwrap();
            assert!(matches!(
                store.insert_origin(&origin, excess).await,
                Err(ReifyError::CapacityExceeded(_))
            ));
            assert!(store.auth_for_origin(&origin).await.unwrap() == original);
        } else {
            store.insert("127.0.0.1", original.clone()).await.unwrap();
            assert!(matches!(
                store.insert("127.0.0.1", excess).await,
                Err(ReifyError::CapacityExceeded(_))
            ));
            assert!(store.get("127.0.0.1").await.unwrap() == original);
        }
    }
}

#[tokio::test]
async fn merged_forward_limits_count_only_effective_case_insensitive_overrides() {
    let recorder = Arc::new(Recorder::default());
    let bridge = BridgeServer::with_transport(recorder.clone(), TOKEN.into()).unwrap();
    bridge
        .store()
        .insert(
            "127.0.0.1",
            AuthContext {
                custom_headers: fields(128),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        forward(
            &bridge,
            request(HashMap::from([("x-extra".into(), "v".into())]))
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert!(recorder.0.lock().unwrap().is_empty());
    assert_eq!(
        forward(
            &bridge,
            request(HashMap::from([("X-0".into(), "override".into())]))
        )
        .await,
        StatusCode::OK
    );
    let requests = recorder.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers.len(), 128);
    assert_eq!(requests[0].headers["x-0"], "override");
}

#[tokio::test]
async fn merged_forward_byte_limit_applies_after_credential_override() {
    let recorder = Arc::new(Recorder::default());
    let bridge = BridgeServer::with_transport(recorder.clone(), TOKEN.into()).unwrap();
    bridge
        .store()
        .insert(
            "127.0.0.1",
            AuthContext {
                custom_headers: HashMap::from([("x".into(), "s".repeat(65_535))]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        forward(
            &bridge,
            request(HashMap::from([("y".into(), String::new())]))
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert!(recorder.0.lock().unwrap().is_empty());
    assert_eq!(
        forward(
            &bridge,
            request(HashMap::from([("X".into(), "replacement".into())]))
        )
        .await,
        StatusCode::OK
    );
    let requests = recorder.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].headers,
        HashMap::from([("x".into(), "replacement".into())])
    );
}
