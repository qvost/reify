use super::*;

fn discovered() -> Capture {
    let page: Url = "https://arxiv.org/".parse().unwrap();
    let destination: Url = "https://arxiv.org/search".parse().unwrap();
    let mut discovery = crate::discovery::Discovery::new(page.clone(), "papers".into());
    discovery.select(&action::ActionResult {
        destination: Some(destination.clone()),
        page,
        revealed: false,
        search_input: true,
        form: Some(action::FormConstraints {
            destination,
            method: "GET".into(),
            controls: vec![action::FormControl {
                name: "query".into(),
                kind: "string".into(),
                required: true,
                min_length: None,
                max_length: None,
                values: None,
            }],
        }),
    });
    Capture {
        discovery: Some(discovery),
        ..Capture::default()
    }
}

fn request(capture: &mut Capture, method: &str, url: &str, redirected: bool) {
    let mut params = json!({"requestId":"search", "type":"Document", "request":{"url":url,"method":method,"headers":{}}});
    if redirected {
        params["redirectResponse"] = json!({"status":301});
    }
    capture
        .event(
            &mut CdpEvent {
                method: "Network.requestWillBeSent".into(),
                params,
                session_id: None,
            },
            &"https://arxiv.org/".parse().unwrap(),
        )
        .unwrap();
}

fn complete(capture: &mut Capture) {
    let target = "https://arxiv.org/".parse().unwrap();
    // A forged upstream marker must not substitute for internally correlated
    // provenance after an unsafe hop or unrelated request.
    capture.event(&mut CdpEvent { method:"Network.responseReceived".into(), session_id:None,
        params:json!({"requestId":"search", "response":{"status":200,"mimeType":"text/html",
            "headers":{"x-reify-form-controls":"forged","content-type":"text/html"}}}) }, &target).unwrap();
    capture
        .event(
            &mut CdpEvent {
                method: "Network.loadingFinished".into(),
                session_id: None,
                params: json!({"requestId":"search","encodedDataLength":123}),
            },
            &target,
        )
        .unwrap();
}

#[test]
fn canonical_effective_https_search_redirects_keep_the_trusted_html_marker() {
    let mut capture = discovered();
    request(
        &mut capture,
        "GET",
        "https://arxiv.org/search?query=papers",
        false,
    );
    request(
        &mut capture,
        "GET",
        "http://arxiv.org/search/?query=papers",
        true,
    );
    request(
        &mut capture,
        "GET",
        "https://arxiv.org/search/?query=papers",
        true,
    );
    complete(&mut capture);
    assert_eq!(capture.completed.len(), 1);
    let frame = &capture.completed[0].1;
    assert_eq!(frame.url.as_str(), "https://arxiv.org/search/?query=papers");
    assert!(filter::is_html_form(frame));
    let controls: Value =
        serde_json::from_str(&frame.response_headers["x-reify-form-controls"]).unwrap();
    assert_eq!(controls[0]["name"], "query");
    assert!(frame.response_body.is_none());
}

#[test]
fn cross_origin_unsafe_and_non_get_redirects_cannot_reacquire_a_search_marker() {
    for (method, hop) in [
        ("GET", "https://evil.test/search/?query=papers"),
        ("GET", "https://arxiv.org/delete?query=papers"),
        ("GET", "https://private@arxiv.org/search/?query=papers"),
        ("POST", "https://arxiv.org/search/?query=papers"),
    ] {
        let mut capture = discovered();
        request(
            &mut capture,
            "GET",
            "https://arxiv.org/search?query=papers",
            false,
        );
        request(&mut capture, method, hop, true);
        request(
            &mut capture,
            "GET",
            "https://arxiv.org/search/?query=papers",
            true,
        );
        complete(&mut capture);
        assert!(capture.completed.is_empty(), "{method} {hop}");
    }
    let mut capture = discovered();
    request(
        &mut capture,
        "GET",
        "https://arxiv.org/search?unrelated=1",
        false,
    );
    complete(&mut capture);
    assert!(capture.completed.is_empty());
}

mod settlement {
    use super::*;
    use futures_util::SinkExt;
    use std::sync::Mutex;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    fn wire(method: &str, params: Value) -> Value {
        json!({"method":method,"sessionId":"page","params":params})
    }

    fn network_request(id: &str, kind: &str, url: &str, redirected: bool) -> Value {
        let mut params = json!({"requestId":id,"type":kind,
            "request":{"url":url,"method":"GET","headers":{}}});
        if redirected {
            params["redirectResponse"] = json!({"status":308});
        }
        wire("Network.requestWillBeSent", params)
    }

    fn paused(id: &str, kind: &str, url: &str) -> Value {
        wire(
            "Fetch.requestPaused",
            json!({"requestId":format!("pause-{id}"),
            "networkId":id,"resourceType":kind,
            "request":{"url":url,"method":"GET","headers":{}}}),
        )
    }

    fn response(id: &str, mime: &str) -> Value {
        wire(
            "Network.responseReceived",
            json!({"requestId":id,
            "response":{"status":200,"mimeType":mime,"headers":{"content-type":mime}}}),
        )
    }

    fn finished(id: &str) -> Value {
        wire(
            "Network.loadingFinished",
            json!({"requestId":id,"encodedDataLength":123}),
        )
    }

    async fn observe_script(
        mut capture: Capture,
        script: Vec<(u64, Value)>,
        prior_observation: bool,
    ) -> (Duration, Capture, Vec<Value>) {
        assert!(script.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock CDP socket must bind");
        let address = listener.local_addr().unwrap();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let recorded = commands.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let mut started = None;
            let mut script = script.into_iter().peekable();
            loop {
                tokio::select! {
                    message = socket.next() => {
                        let Some(Ok(Message::Text(text))) = message else { break };
                        let command: Value = serde_json::from_str(&text).unwrap();
                        recorded.lock().unwrap().push(command.clone());
                        let result = match command["method"].as_str().unwrap() {
                            "Test.start" => {
                                started = Some(tokio::time::Instant::now());
                                json!({})
                            }
                            "Network.getResponseBody" => json!({"body":"{\"items\":[{\"id\":1}]}","base64Encoded":false}),
                            "Page.stopLoading" | "Fetch.continueRequest" | "Fetch.failRequest" => json!({}),
                            other => panic!("unexpected CDP command: {other}"),
                        };
                        if socket.send(Message::Text(json!({"id":command["id"],"result":result}).to_string())).await.is_err() { break; }
                    }
                    _ = async {
                        match (started, script.peek()) {
                            (Some(started), Some((millis, _))) => tokio::time::sleep_until(started + Duration::from_millis(*millis)).await,
                            _ => std::future::pending().await,
                        }
                    } => {
                        let (_, event) = script.next().unwrap();
                        if socket.send(Message::Text(event.to_string())).await.is_err() { break; }
                    }
                }
            }
        });
        let mut client = CdpClient::connect(&format!("ws://{address}"))
            .await
            .unwrap();
        let mut events = client.take_events().unwrap();
        let target = "https://arxiv.org/".parse().unwrap();
        let started = Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(750);
        if prior_observation {
            capture
                .observe(&client, "page", &target, &mut events, Some(deadline))
                .await
                .unwrap();
            assert!(started.elapsed() < Duration::from_millis(700));
        }
        client
            .command("Test.start", json!({}), Some("page"))
            .await
            .unwrap();
        tokio::time::timeout(
            NAVIGATION_CAP + Duration::from_secs(2),
            capture.observe(&client, "page", &target, &mut events, Some(deadline)),
        )
        .await
        .expect("navigation must remain bounded even during redirect or request chatter")
        .unwrap();
        let elapsed = started.elapsed();
        drop(client);
        server.abort();
        let commands = commands.lock().unwrap().clone();
        (elapsed, capture, commands)
    }

    fn count(commands: &[Value], method: &str) -> usize {
        commands.iter().filter(|c| c["method"] == method).count()
    }

    #[tokio::test]
    async fn five_second_canonical_search_survives_the_shared_reveal_timer() {
        let mut script = Vec::new();
        for (millis, url) in [
            (0, "https://arxiv.org/search?query=papers"),
            (1500, "http://arxiv.org/search/?query=papers"),
            (3000, "https://arxiv.org/search/?query=papers"),
        ] {
            script.push((
                millis,
                network_request("search", "Document", url, millis > 0),
            ));
            script.push((millis, paused("search", "Document", url)));
        }
        script.extend([
            (5000, response("search", "text/html")),
            (5000, finished("search")),
        ]);
        let (elapsed, capture, commands) = observe_script(discovered(), script, true).await;
        assert!(elapsed >= Duration::from_secs(5));
        assert!(elapsed < Duration::from_secs(7), "elapsed={elapsed:?}");
        assert_eq!(count(&commands, "Page.stopLoading"), 0);
        assert_eq!(count(&commands, "Fetch.continueRequest"), 3);
        assert!(
            commands
                .iter()
                .any(|c| c["method"] == "Fetch.continueRequest"
                    && c["params"]["headers"] == json!([]))
        );
        assert_eq!(capture.completed.len(), 1);
        let frame = &capture.completed[0].1;
        assert_eq!(frame.url.as_str(), "https://arxiv.org/search/?query=papers");
        assert!(filter::is_html_form(frame));
        let tool = reify_synth::SynthEngine::new()
            .synthesize(
                &Target::new("https://arxiv.org/", Some("search papers".into())).unwrap(),
                std::slice::from_ref(frame),
                &AuthContext::default(),
            )
            .unwrap()
            .tools
            .remove(0);
        assert_eq!(tool.definition.name, "search_endpoint");
        assert_eq!(
            tool.execution_mode,
            reify_core::domain::ToolKind::DocumentReader
        );
        eprintln!(
            "five-second canonical search: elapsed={elapsed:?}, trusted_frames=1, stop_loading=0"
        );
    }

    #[tokio::test]
    async fn completed_html_settles_despite_late_static_assets_and_reads_api_bodies() {
        let url = "https://arxiv.org/search?query=papers";
        let mut script = vec![
            (0, network_request("search", "Document", url, false)),
            (5, response("search", "text/html")),
            (10, finished("search")),
            (
                15,
                network_request("script", "Script", "https://arxiv.org/never.js", false),
            ),
            (
                20,
                network_request("api", "Fetch", "https://arxiv.org/api/items", false),
            ),
            (25, response("api", "application/json")),
            (30, finished("api")),
        ];
        for millis in (40..1000).step_by(30) {
            script.push((
                millis,
                paused("script", "Script", "https://arxiv.org/never.js"),
            ));
        }
        let (elapsed, capture, commands) = observe_script(discovered(), script, false).await;
        assert!(elapsed < Duration::from_millis(700), "elapsed={elapsed:?}");
        assert_eq!(count(&commands, "Page.stopLoading"), 0);
        assert!(count(&commands, "Fetch.continueRequest") >= 3);
        assert_eq!(count(&commands, "Network.getResponseBody"), 1);
        assert_eq!(capture.completed.len(), 2);
        assert!(filter::is_html_form(&capture.completed[0].1));
        assert_eq!(
            capture.completed[1].1.response_body,
            Some(json!({"items":[{"id":1}]}))
        );
        eprintln!(
            "completed HTML plus assets: elapsed={elapsed:?}, trusted_frames=1, api_bodies=1, stop_loading=0"
        );
    }

    #[tokio::test]
    async fn hung_navigation_and_redirect_tarpit_cannot_reset_the_finite_cap() {
        for chatter in [false, true] {
            let url = "https://arxiv.org/search?query=papers";
            let mut script = vec![(0, network_request("search", "Document", url, false))];
            if chatter {
                for millis in (1000..15000).step_by(1000) {
                    script.push((millis, network_request("search", "Document", url, true)));
                    script.push((
                        millis,
                        paused("script", "Script", "https://arxiv.org/never.js"),
                    ));
                }
            }
            let (elapsed, capture, commands) = observe_script(discovered(), script, false).await;
            assert!(elapsed >= NAVIGATION_CAP, "elapsed={elapsed:?}");
            assert!(
                elapsed < NAVIGATION_CAP + Duration::from_secs(1),
                "elapsed={elapsed:?}"
            );
            assert!(capture.completed.is_empty());
            assert!(capture.pending.contains_key("search"));
            assert_eq!(count(&commands, "Page.stopLoading"), 1);
            eprintln!("navigation cap: chatter={chatter}, elapsed={elapsed:?}, stop_loading=1");
        }
    }

    #[tokio::test]
    async fn stale_or_fetch_html_completion_does_not_settle_the_current_document() {
        let mut capture = discovered();
        request(
            &mut capture,
            "GET",
            "https://arxiv.org/search?query=papers",
            false,
        );
        complete(&mut capture);
        let url = "https://arxiv.org/search?query=papers";
        let script = vec![
            (0, network_request("active", "Document", url, false)),
            (10, finished("search")),
            (20, network_request("fetch", "Fetch", url, false)),
            (25, response("fetch", "text/html")),
            (30, finished("fetch")),
        ];
        let (elapsed, capture, commands) = observe_script(capture, script, false).await;
        assert!(elapsed >= NAVIGATION_CAP, "elapsed={elapsed:?}");
        assert_eq!(capture.completed.len(), 2);
        assert!(
            capture
                .completed
                .iter()
                .all(|(_, frame)| filter::is_html_form(frame))
        );
        assert!(capture.pending.contains_key("active"));
        assert_eq!(count(&commands, "Page.stopLoading"), 1);
    }

    #[tokio::test]
    async fn non_navigating_passes_still_settle_within_700ms() {
        let (elapsed, capture, commands) = observe_script(discovered(), vec![], true).await;
        assert!(elapsed < Duration::from_millis(700), "elapsed={elapsed:?}");
        assert_eq!(capture.document_requests, 0);
        assert_eq!(count(&commands, "Page.stopLoading"), 0);
        eprintln!("two non-navigation passes: elapsed={elapsed:?}, stop_loading=0");
    }

    #[tokio::test]
    async fn rejected_document_requests_do_not_start_navigation_settlement() {
        let script = vec![
            (
                0,
                network_request(
                    "foreign",
                    "Document",
                    "https://evil.test/search?query=papers",
                    false,
                ),
            ),
            (
                10,
                paused(
                    "foreign",
                    "Document",
                    "https://evil.test/search?query=papers",
                ),
            ),
        ];
        let (elapsed, capture, commands) = observe_script(discovered(), script, false).await;
        assert!(elapsed < Duration::from_millis(700), "elapsed={elapsed:?}");
        assert!(capture.pending.is_empty() && capture.completed.is_empty());
        assert_eq!(count(&commands, "Fetch.failRequest"), 1);
        assert_eq!(count(&commands, "Page.stopLoading"), 0);
    }

    #[tokio::test]
    async fn blocked_chatter_keeps_the_short_action_deadline() {
        let script = (0..40)
            .map(|n| {
                (
                    n * 30,
                    paused("blocked", "Document", "https://arxiv.org/delete"),
                )
            })
            .collect();
        let (elapsed, capture, commands) = observe_script(discovered(), script, false).await;
        assert!(elapsed < Duration::from_millis(900), "elapsed={elapsed:?}");
        assert!(count(&commands, "Fetch.failRequest") > 10);
        assert_eq!(capture.document_requests, 0);
        assert_eq!(count(&commands, "Page.stopLoading"), 0);
    }

    #[tokio::test]
    async fn admitted_document_pause_before_network_event_gets_the_navigation_cap() {
        let url = "https://arxiv.org/search?query=papers";
        let script = vec![
            (0, paused("search", "Document", url)),
            (1000, network_request("search", "Document", url, false)),
            (1100, response("search", "text/html")),
            (1100, finished("search")),
        ];
        let (elapsed, capture, commands) = observe_script(discovered(), script, true).await;
        assert!(elapsed >= Duration::from_millis(1300));
        assert_eq!(capture.completed.len(), 1);
        assert!(filter::is_html_form(&capture.completed[0].1));
        assert_eq!(count(&commands, "Fetch.continueRequest"), 1);
        assert_eq!(count(&commands, "Page.stopLoading"), 0);
    }
}
