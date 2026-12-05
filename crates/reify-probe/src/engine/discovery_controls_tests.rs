use super::*;

fn event(method: &str, params: Value) -> CdpEvent {
    CdpEvent {
        method: method.into(),
        params,
        session_id: Some("page".into()),
    }
}

#[test]
fn api_capture_does_not_import_request_or_response_credentials() {
    let page = Url::parse("https://example.com/").unwrap();
    let mut capture = Capture {
        discovery: Some(crate::discovery::Discovery::new_with_allowed_api_hosts(
            page.clone(),
            "papers".into(),
            vec!["api.example.net".into()],
        )),
        ..Capture::default()
    };
    capture.event(&mut event("Network.requestWillBeSent", json!({
        "requestId":"api", "type":"Fetch", "request":{
            "url":"https://api.example.net/search?q=papers", "method":"GET",
            "headers":{"Cookie":"session=cedar", "Authorization":"Bearer amber", "X-API-Key":"maple"}
        }
    })), &page).unwrap();
    capture
        .event(
            &mut event(
                "Network.responseReceived",
                json!({
                    "requestId":"api", "response":{
                        "status":200, "mimeType":"application/json", "headers":{
                            "Content-Type":"application/json", "X-CSRF-Token":"foreign-token"
                        }
                    }
                }),
            ),
            &page,
        )
        .unwrap();
    let (_, frame) = capture
        .event(
            &mut event("Network.loadingFinished", json!({"requestId":"api"})),
            &page,
        )
        .unwrap()
        .unwrap();
    assert_eq!(frame.status_code, 200);
    assert!(frame.request_headers.is_empty());
    assert!(capture.auth.finish().to_headers().unwrap().is_empty());
}

#[test]
fn allowlisted_algolia_search_capture_keeps_only_public_request_metadata() {
    use reify_core::domain::Target;

    let target = Target::new_with_allowed_api_hosts(
        "https://hn.algolia.com/",
        Some("search stories".into()),
        vec!["*.algolia.net".into()],
    )
    .unwrap();
    let endpoint = "https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=0123456789abcdef0123456789abcdef&x-algolia-application-id=UJ5WYC0L7X";
    let mut capture = Capture::for_target(&target).unwrap();
    capture
        .event(
            &mut event(
                "Network.requestWillBeSent",
                json!({
                    "requestId":"algolia-search",
                    "type":"Fetch",
                    "request":{
                        "url":endpoint,
                        "method":"POST",
                        "headers":{
                            "Content-Type":"application/x-www-form-urlencoded",
                            "Cookie":"session=cedar",
                            "Authorization":"Bearer amber",
                            "X-Algolia-API-Key":"should-not-be-forwarded"
                        },
                        "postData":"{\"query\":\"stories\",\"page\":0,\"hitsPerPage\":20,\"restrictSearchableAttributes\":[\"title\",\"author\"]}"
                    }
                }),
            ),
            &target.url,
        )
        .unwrap();
    assert!(capture.pending.contains_key("algolia-search"));
    capture
        .event(
            &mut event(
                "Network.responseReceived",
                json!({
                    "requestId":"algolia-search",
                    "response":{
                        "status":200,
                        "mimeType":"application/json",
                        "headers":{"Content-Type":"application/json"}
                    }
                }),
            ),
            &target.url,
        )
        .unwrap();
    let frame = &capture.pending["algolia-search"].1;
    assert_eq!(frame.method, "POST");
    assert_eq!(frame.request_body.as_ref().unwrap()["query"], "stories");
    assert_eq!(
        frame.response_headers["x-reify-read-only-search-post"],
        "true"
    );
    assert_eq!(frame.response_headers["content-type"], "application/json");
    assert_eq!(frame.request_headers.len(), 1);
    assert_eq!(frame.request_headers["content-type"], "application/json");
    assert!(capture.auth.finish().to_headers().unwrap().is_empty());
}

#[tokio::test]
async fn navigation_fulfills_api_requests_without_browser_credentials_or_redirects() {
    use axum::{Router, body::Bytes, routing::any};
    use futures_util::SinkExt;
    use std::sync::Mutex;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let http = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(any(
                move |method: http::Method,
                      uri: http::Uri,
                      headers: http::HeaderMap,
                      body: Bytes| {
                    let recorded = recorded.clone();
                    async move {
                        recorded
                            .lock()
                            .unwrap()
                            .push((method, uri.clone(), headers, body));
                        if uri.path() == "/redirect" {
                            (
                                http::StatusCode::FOUND,
                                [("location", "/leak"), ("set-cookie", "foreign=secret")],
                                "{}",
                            )
                        } else {
                            (
                                http::StatusCode::OK,
                                [
                                    ("content-type", "application/json"),
                                    ("set-cookie", "foreign=secret"),
                                ],
                                "{\"items\":[1]}",
                            )
                        }
                    }
                },
            )),
        )
        .await
        .unwrap();
    });
    let target = Target::new_with_allowed_api_hosts(
        &format!("http://example.com:{}/", address.port()),
        None,
        vec!["api.example.net".into()],
    )
    .unwrap();
    let mut capture = Capture::for_target(&target).unwrap();
    assert!(
        capture.discovery.is_none(),
        "API policy must apply during initial navigation"
    );
    capture.anonymous_client = Some(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("api.example.net", address)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
    );

    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket_address = socket.local_addr().unwrap();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let saved = commands.clone();
    let cdp_server = tokio::spawn(async move {
        let (stream, _) = socket.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let command: Value = serde_json::from_str(&text).unwrap();
            saved.lock().unwrap().push(command.clone());
            socket
                .send(Message::Text(
                    json!({"id":command["id"],"result":{}}).to_string(),
                ))
                .await
                .unwrap();
        }
    });
    let client = CdpClient::connect(&format!("ws://{socket_address}"))
        .await
        .unwrap();
    let (sender, mut events) = tokio::sync::mpsc::channel(16);
    for (id, path, method, body) in [
        ("get", "/search?q=papers", "GET", None),
        ("preflight", "/graphql", "OPTIONS", None),
        ("bad-preflight", "/graphql", "OPTIONS", None),
        (
            "query",
            "/graphql",
            "POST",
            Some(json!({"query":"query { items { title } }"})),
        ),
        (
            "mutation",
            "/graphql",
            "POST",
            Some(json!({"query":"mutation { deleteItem }"})),
        ),
        ("redirect", "/redirect", "GET", None),
    ] {
        let mut request = json!({"url":format!("http://api.example.net:{}{path}",address.port()),"method":method,
            "headers":{"Cookie":"session=cedar","Authorization":"Bearer amber","X-API-Key":"maple","Content-Type":"application/json"}});
        if let Some(body) = body {
            request["postData"] = json!(body.to_string());
        }
        if method == "OPTIONS" {
            request["headers"]["Access-Control-Request-Method"] =
                json!(if id == "preflight" { "POST" } else { "DELETE" });
            request["headers"]["Access-Control-Request-Headers"] =
                json!("authorization,content-type,x-api-key");
        }
        sender
            .send(event(
                "Fetch.requestPaused",
                json!({"requestId":id,"resourceType":"Fetch","request":request}),
            ))
            .await
            .unwrap();
    }
    sender
        .send(event("Page.loadEventFired", json!({})))
        .await
        .unwrap();
    capture
        .observe(
            &client,
            "page",
            &target.url,
            &mut events,
            Some(tokio::time::Instant::now() + Duration::from_secs(2)),
        )
        .await
        .unwrap();
    let commands = commands.lock().unwrap();
    assert_eq!(
        commands
            .iter()
            .map(|command| command["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "Fetch.fulfillRequest",
            "Fetch.fulfillRequest",
            "Fetch.failRequest",
            "Fetch.fulfillRequest",
            "Fetch.failRequest",
            "Fetch.failRequest"
        ]
    );
    assert_eq!(commands[1]["params"]["responseCode"], 204);
    assert!(
        commands[1]["params"]["responseHeaders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|header| header["name"] == "Access-Control-Allow-Headers"
                && header["value"] == "authorization,content-type,x-api-key")
    );
    for response in [&commands[0], &commands[3]] {
        assert_eq!(response["params"]["responseCode"], 200);
        assert!(!response["params"].to_string().contains("foreign=secret"));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(response["params"]["body"].as_str().unwrap())
                .unwrap(),
            b"{\"items\":[1]}"
        );
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].0, http::Method::POST);
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[1].3).unwrap(),
        json!({"query":"query { items { title } }"})
    );
    for (_, _, headers, _) in requests.iter() {
        for header in [
            "cookie",
            "authorization",
            "proxy-authorization",
            "x-api-key",
        ] {
            assert!(!headers.contains_key(header));
        }
    }
    http.abort();
    cdp_server.abort();
}
