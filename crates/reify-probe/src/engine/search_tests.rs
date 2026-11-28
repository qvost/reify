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
