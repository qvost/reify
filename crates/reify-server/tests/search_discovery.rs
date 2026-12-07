#[path = "../../../test-support/environment.rs"]
mod environment;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Query, RawQuery, State},
    response::{Html, Redirect},
    routing::get,
};
use http::{Request, StatusCode, Uri};
use reify_core::{
    domain::{Target, ToolKind},
    mcp::PROTOCOL_VERSION,
};
use reify_server::ReifyServer;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

#[tokio::test]
async fn chromium_reveal_canonical_search_synthesis_and_mcp_execution_use_a_fresh_query() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let Ok(binary) = reify_probe::process::discover() else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    async fn canonical(uri: Uri) -> Redirect {
        Redirect::permanent(&format!("/search/?{}", uri.query().unwrap_or_default()))
    }
    async fn search(
        State(requests): State<Arc<Mutex<Vec<String>>>>,
        RawQuery(query_string): RawQuery,
        Query(query): Query<HashMap<String, String>>,
    ) -> Html<String> {
        let term = query.get("query").unwrap().clone();
        requests
            .lock()
            .unwrap()
            .push(query_string.unwrap_or_default());
        let searchtype = query
            .get("searchtype")
            .map(String::as_str)
            .unwrap_or("help");
        Html(format!(
            "<main><h1>Search results</h1><p>Research about {term} in {searchtype}</p></main>"
        ))
    }
    let upstream = tokio::spawn(axum::serve(listener, Router::new()
        .route("/", get(|| async { Html(r#"<button aria-controls="drawer" aria-expanded="false" onclick="this.setAttribute('aria-expanded','true');document.getElementById('drawer').hidden=false">Search</button><div id="drawer" hidden><form action="/search"><input type="search" name="query" required><input type="hidden" name="searchtype" value="all"><input type="hidden" name="source" value="header"></form></div>"#) }))
        .route("/search", get(canonical)).route("/search/", get(search)).with_state(requests.clone())).into_future());
    let server = ReifyServer::new(
        reify_probe::ProbeEngine::with_chromium(binary).into(),
        reify_synth::SynthEngine::new().into(),
    );
    let mount = server
        .mount(Target::new(&base, Some("search papers".into())).unwrap())
        .await
        .unwrap();
    assert_eq!(mount.app.tools.len(), 1);
    let tool = &mount.app.tools[0];
    assert_eq!(tool.definition.name, "search_endpoint");
    assert_eq!(tool.execution_mode, ToolKind::DocumentReader);
    assert_eq!(
        tool.execution.upstream_url_template,
        format!("{base}/search/?searchtype=all&source=header")
    );
    assert_eq!(tool.definition.input_schema["required"], json!(["query"]));
    assert_eq!(
        *requests.lock().unwrap(),
        ["query=papers&searchtype=all&source=header"]
    );

    for (method, extra) in [
        ("tools/list", json!({})),
        (
            "tools/call",
            json!({"name":"search_endpoint","arguments":{"query":"quantum gravity"}}),
        ),
        (
            "tools/call",
            json!({"name":"search_endpoint","arguments":{"query":"quantum gravity","searchtype":"title","source":"tool"}}),
        ),
    ] {
        let mut params = extra;
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities":{}, "reify/mount":mount.token});
        let mut request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .header("mcp-protocol-version", PROTOCOL_VERSION)
            .header("mcp-method", method);
        if method == "tools/call" {
            request = request.header("mcp-name", "search_endpoint");
        }
        let expected_searchtype = params["arguments"]["searchtype"]
            .as_str()
            .unwrap_or("all")
            .to_owned();
        let response = server
            .router()
            .oneshot(
                request
                    .body(Body::from(
                        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert!(body.get("error").is_none(), "{body}");
        if method == "tools/list" {
            let names: Vec<_> = body["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, ["reify", "reify_call", "search_endpoint"]);
        } else {
            assert_ne!(body["result"]["isError"], true, "{body}");
            let text = body["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                text.contains(&format!(
                    "Research about quantum gravity in {expected_searchtype}"
                )),
                "{text}"
            );
            assert!(!text.contains("Research about papers"));
        }
    }
    assert_eq!(
        *requests.lock().unwrap(),
        [
            "query=papers&searchtype=all&source=header",
            "query=quantum+gravity&searchtype=all&source=header",
            "query=quantum+gravity&searchtype=title&source=tool",
        ]
    );
    upstream.abort();
}
