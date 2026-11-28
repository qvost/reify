#[path = "../../../test-support/environment.rs"]
mod environment;
use reify_core::domain::Target;
use reify_probe::{ProbeEngine, ProbeOutput, action, process};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

/// Real DOM/event/network fixtures; each probe owns its browser and profile.
struct Fixture {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn new(html: String) -> Option<Self> {
        let listener = environment::loopback_listener().await?;
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let html = Arc::new(html);
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let html = html.clone();
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let Ok(byte) = socket.read_u8().await else {
                            return;
                        };
                        request.push(byte);
                        assert!(request.len() < 16384);
                    }
                    let request = String::from_utf8(request).unwrap();
                    let path = request.split_whitespace().nth(1).unwrap();
                    recorded.lock().unwrap().push(path.into());
                    let (mime, body) = if path.starts_with("/delayed-script.js") {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        (
                            "application/javascript",
                            "fetch('/api/search'+location.search)".into(),
                        )
                    } else if path.starts_with("/results/delayed") {
                        (
                            "text/html",
                            "<script src='/delayed-script.js'></script>".into(),
                        )
                    } else if path.starts_with("/api/") {
                        if path.starts_with("/api/hang") {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        }
                        (
                            "application/json",
                            json!({"stories":[{"title":"Fixture", "id":1}]}).to_string(),
                        )
                    } else if path.starts_with("/search") {
                        (
                            "text/html",
                            "<!doctype html><title>Search results</title>".into(),
                        )
                    } else if path.starts_with("/results") {
                        (
                            "text/html",
                            "<script>fetch('/api/search'+location.search)</script>".into(),
                        )
                    } else {
                        ("text/html", html.to_string())
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        Some(Self {
            url,
            requests,
            task,
        })
    }

    async fn probe(&self, goal: Option<&str>) -> Option<ProbeOutput> {
        static BROWSERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let _permit = BROWSERS.acquire().await.unwrap();
        let Ok(binary) = process::discover() else {
            eprintln!("skipping DOM integration test: Chromium not installed in this environment");
            return None;
        };
        let target = Target::new(&self.url, goal.map(str::to_owned)).unwrap();
        match ProbeEngine::with_chromium(binary)
            .probe(&target, Duration::from_secs(15))
            .await
        {
            Ok(output) => Some(output),
            Err(reify_core::ReifyError::ExecutionError(message)) => {
                eprintln!("skipping DOM integration test in restricted sandbox: {message}");
                None
            }
            Err(error) => panic!("DOM probe failed: {error}"),
        }
    }

    fn assert_no_unsafe_requests(&self) {
        assert!(
            !self.requests.lock().unwrap().iter().any(|path| path
                .split('?')
                .next()
                .unwrap()
                .contains("unsafe"))
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn empty_passive_capture_excites_debounced_search_and_reads_body() {
    // Keep the debounce inside the capture quiet window rather than racing its deadline.
    let Some(fixture) = Fixture::new(r#"<input type="search" oninput="setTimeout(() => fetch('/api/search?q='+encodeURIComponent(this.value)), 100)">"#.into()).await else { return; };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    let frame = &output.frames[0];
    assert_eq!(frame.url.query(), Some("q=test"));
    assert_eq!(
        frame.response_body,
        Some(json!({"stories":[{"title":"Fixture", "id":1}]}))
    );
    let target = Target::new(&fixture.url, None).unwrap();
    let compiled = reify_synth::SynthEngine::new()
        .synthesize(&target, &output.frames, &output.auth)
        .unwrap();
    assert_eq!(compiled.tools[0].definition.name, "search_endpoint");
    assert_eq!(
        compiled.tools[0].definition.input_schema["properties"]["q"]["type"],
        "string"
    );
}

#[tokio::test]
async fn interactive_goal_excites_even_when_passive_frame_matches() {
    let Some(fixture) = Fixture::new(r#"<input name="query" oninput="fetch('/api/search?q='+encodeURIComponent(this.value))"><script>fetch('/api/stories')</script>"#.into()).await else { return; };
    let Some(output) = fixture.probe(Some("search stories")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 2);
    assert_eq!(output.frames[0].url.path(), "/api/stories");
    assert_eq!(output.frames[1].url.query(), Some("q=stories"));
}

#[tokio::test]
async fn unmatched_noninteractive_goal_excites_safe_filter() {
    let Some(fixture) = Fixture::new(r#"<input placeholder="Filter catalog" onchange="fetch('/api/catalog?q='+this.value)"><script>fetch('/api/bootstrap')</script>"#.into()).await else { return; };
    let Some(output) = fixture.probe(Some("catalog")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 2);
    assert_eq!(output.frames[1].url.path(), "/api/catalog");
}

#[tokio::test]
async fn enter_handlers_receive_legacy_key_code_and_can_cancel_submission() {
    let Some(fixture) = Fixture::new(r#"<form action="/unsafe-submit"><input type="search" onkeydown="if(event.key==='Enter' && event.keyCode===13){event.preventDefault();fetch('/api/search?q='+this.value)}" onkeyup="if(event.which===13)fetch('/api/keyup')"></form>"#.into()).await else { return; };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 2);
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn safe_get_form_navigation_is_observed_without_a_second_action() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/results"><label>Search <input name="q"></label></form>"#.into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.final_url.path(), "/results");
    assert_eq!(output.frames.len(), 2);
    assert!(output.frames.iter().any(|frame| {
        frame.url.path() == "/results"
            && frame.url.query() == Some("q=test")
            && frame.response_headers.contains_key("x-reify-form-controls")
    }));
    assert!(output.frames.iter().any(|frame| {
        frame.url.path() == "/api/search"
            && frame.url.query() == Some("q=test")
            && frame.response_body.is_some()
    }));
}

#[tokio::test]
async fn html_get_search_submission_keeps_constraints_without_submitting_post_forms() {
    let Some(fixture) = Fixture::new(
        r#"
        <form method="get" action="/search">
            <label>Search <input type="search" name="q" required minlength="2" maxlength="80"></label>
        </form>
        <form method="post" action="/unsafe-submit">
            <input name="message"><button>Send</button>
        </form>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search books")).await else {
        return;
    };

    assert_eq!(output.frames.len(), 1);
    let frame = &output.frames[0];
    assert_eq!(frame.url.path(), "/search");
    assert_eq!(frame.url.query(), Some("q=books"));
    assert_eq!(frame.method, "GET");
    assert_eq!(frame.status_code, 200);
    assert_eq!(frame.response_body, None);
    let controls: serde_json::Value =
        serde_json::from_str(&frame.response_headers["x-reify-form-controls"]).unwrap();
    assert_eq!(controls[0]["name"], "q");
    assert_eq!(controls[0]["required"], true);
    assert_eq!(controls[0]["minLength"], 2);
    assert_eq!(controls[0]["maxLength"], 80);
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn safe_get_form_navigation_waits_for_the_new_document_to_load() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/results/delayed"><input type="search" name="q"></form>"#.into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search")).await else {
        return;
    };
    assert_eq!(output.final_url.path(), "/results/delayed");
    assert!(
        output
            .frames
            .iter()
            .any(|frame| { frame.url.path() == "/api/search" && frame.response_body.is_some() }),
        "the new document's blocking script must be observed before settling"
    );
}

#[tokio::test]
async fn explicit_cross_host_search_destination_is_captured() {
    let Some(destination) = Fixture::new(String::new()).await else {
        return;
    };
    let form_url = destination.url.replace("127.0.0.1", "localhost");
    let Some(fixture) = Fixture::new(format!(
        r#"<form action="{form_url}/results"><input name="q"></form>"#
    ))
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.host_str(), Some("localhost"));
    assert!(output.frames[0].response_body.is_some());
}

#[tokio::test]
async fn safe_search_button_is_clicked_once() {
    let Some(fixture) = Fixture::new(
        r#"<button type="button" onclick="fetch('/api/search')">Search</button>"#.into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
}

#[tokio::test]
async fn safe_search_form_enum_excludes_disabled_optgroups() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/api/search"><input type="search" name="q">
        <select name="category"><option value="all">All</option>
        <option disabled value="hidden">Hidden</option>
        <optgroup disabled label="Archived"><option value="archived">Archived</option></optgroup>
        <optgroup label="Current"><option value="current">Current</option></optgroup>
        </select></form>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search")).await else {
        return;
    };
    let frame = output
        .frames
        .iter()
        .find(|frame| frame.url.path() == "/api/search")
        .expect("the GET form must navigate to the search result");
    let controls: serde_json::Value =
        serde_json::from_str(&frame.response_headers["x-reify-form-controls"]).unwrap();
    let category = controls
        .as_array()
        .unwrap()
        .iter()
        .find(|control| control["name"] == "category")
        .unwrap();
    assert_eq!(category["values"], json!(["all", "current"]));
    let target = Target::new(&fixture.url, Some("search".into())).unwrap();
    let compiled = reify_synth::SynthEngine::new()
        .synthesize(&target, &output.frames, &output.auth)
        .unwrap();
    assert_eq!(
        compiled.tools[0].definition.input_schema["properties"]["category"]["enum"],
        json!(["all", "current"])
    );
}

#[tokio::test]
async fn safe_search_form_length_bounds_survive_synthesis() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/api/search"><input type="search" name="q" minlength="2" maxlength="80"></form>"#
            .into(),
    ).await else { return; };
    let Some(output) = fixture.probe(Some("search")).await else {
        return;
    };
    let target = Target::new(&fixture.url, Some("search".into())).unwrap();
    let compiled = reify_synth::SynthEngine::new()
        .synthesize(&target, &output.frames, &output.auth)
        .unwrap();
    let query = &compiled.tools[0].definition.input_schema["properties"]["q"];
    assert_eq!(query["minLength"], 2);
    assert_eq!(query["maxLength"], 80);
}

#[tokio::test]
async fn safe_search_form_handles_controls_named_after_form_properties() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/api/search"><input type="search" name="q" minlength="2">
        <input name="action" type="hidden" value="lookup">
        <input name="method" type="hidden" value="preview">
        <input name="elements" type="hidden" value="summary">
        <input name="target" type="hidden" value="current"></form>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search")).await else {
        return;
    };
    let frame = output
        .frames
        .iter()
        .find(|frame| frame.url.path() == "/api/search")
        .expect("named form controls must not break safe GET discovery");
    assert!(frame.response_body.is_some());
    let controls: serde_json::Value =
        serde_json::from_str(&frame.response_headers["x-reify-form-controls"]).unwrap();
    assert_eq!(controls[0]["name"], "q");
    assert_eq!(controls[0]["minLength"], 2);
}

#[tokio::test]
async fn unsafe_forms_external_controls_and_unrelated_inputs_are_never_touched() {
    let mut html = String::from("<title>Safety fixture</title>");
    for (index, marker) in [
        "password", "email", "tel", "payment", "card", "delete", "checkout",
    ]
    .iter()
    .enumerate()
    {
        html.push_str(&format!(
            r#"<form id="f{index}"><input type="search"><input name="{marker}"></form>"#
        ));
    }
    html.push_str(r#"
        <form id="external"><input type="search"></form><input form="external" type="password">
        <form action="/checkout"><input type="search"></form>
        <form method="post"><input type="search"></form>
        <input name="username"><input type="email" name="search"><input type="tel" name="query">
        <input type="search" hidden><input type="search" disabled><input type="search" readonly>
        <fieldset disabled><input type="search"></fieldset>
        <form><input type="search" style="display:none"><button formaction="/delete">Search</button></form>
        <form><button formmethod="post">Search</button></form>
        <button type="reset">Search</button>
        <button>Checkout search</button>
        <script>
            for(const kind of ['focusin','input','change','keydown','keyup','submit','click'])
                document.addEventListener(kind, event => {event.preventDefault();fetch('/api/unsafe?kind='+kind)},true);
        </script>"#);
    let Some(fixture) = Fixture::new(html).await else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert!(output.frames.is_empty());
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn only_one_safe_control_is_excited_and_goal_cannot_inject_script() {
    let Some(fixture) = Fixture::new(r#"<input type="search" oninput="fetch('/api/search?q='+encodeURIComponent(this.value))"><input name="q" oninput="fetch('/api/unsafe-second')">"#.into()).await else { return; };
    let Some(output) = fixture
        .probe(Some("find cats\");fetch('/api/unsafe-injection');//"))
        .await
    else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert!(
        output.frames[0]
            .url
            .query_pairs()
            .any(|(key, value)| key == "q" && value.starts_with("cats"))
    );
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn absent_controls_no_network_and_slow_responses_are_benign_and_bounded() {
    for html in [
        "<p>No discovery controls</p>",
        "<input type=search>",
        "<input type=search oninput=\"fetch('/api/hang')\">",
    ] {
        let Some(fixture) = Fixture::new(html.into()).await else {
            return;
        };
        let Some(output) = fixture.probe(None).await else {
            return;
        };
        assert!(output.frames.is_empty());
        assert!(
            output.duration_ms < 5000,
            "action did not respect its observation deadline"
        );
    }
}

#[test]
fn interactive_goal_detection_uses_words() {
    assert!(action::is_interactive(Some("Search stories")));
    assert!(action::is_interactive(Some("filtering a table")));
    assert!(action::is_interactive(Some("open the reviews tab")));
    assert!(action::is_interactive(Some("load more stories")));
    assert!(action::is_interactive(Some("next page")));
    assert!(action::is_interactive(Some("pagination")));
    assert!(!action::is_interactive(Some(
        "notable research furthermore"
    )));
    assert!(!action::is_interactive(Some("research papers")));
    assert!(!action::is_interactive(None));
}

#[tokio::test]
async fn goal_matched_tab_is_prioritized_over_search_and_other_tabs() {
    let Some(fixture) = Fixture::new(r#"
        <script>fetch('/api/bootstrap')</script>
        <input type="search" oninput="fetch('/api/unsafe-search')">
        <button role="tab" aria-selected="true" onclick="fetch('/api/unsafe-active')">Overview</button>
        <button role="tab" onclick="fetch('/api/specifications')">Specifications</button>
        <button role="tab" aria-controls="reviews" onclick="fetch('/api/reviews')">Reviews</button>
        <section id="reviews" role="tabpanel"></section>"#.into()).await else { return; };
    let Some(output) = fixture.probe(Some("open reviews tab")).await else {
        return;
    };
    assert_eq!(
        output
            .frames
            .iter()
            .map(|frame| frame.url.path())
            .collect::<Vec<_>>(),
        vec!["/api/bootstrap", "/api/reviews"]
    );
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn sparse_capture_visits_at_most_three_inactive_tabs_with_all_supported_markers() {
    let Some(fixture) = Fixture::new(r#"
        <button role="tab" aria-selected="true" onclick="fetch('/api/unsafe-active')">Overview</button>
        <button role="tab" onclick="window.visited=['first']">First</button>
        <button aria-controls="second" onclick="window.visited.push('second')">Second</button><section id="second"></section>
        <button data-tab="third" onclick="fetch('/api/third?visited='+window.visited.join(','))">Third</button>
        <button data-tab="fourth" onclick="fetch('/api/unsafe-fourth')">Fourth</button>"#.into()).await else { return; };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/third");
    assert_eq!(output.frames[0].url.query(), Some("visited=first,second"));
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn tab_safety_is_rechecked_after_prior_tab_changes_a_control() {
    let Some(fixture) = Fixture::new(r#"
        <button role="tab" onclick="fetch('/api/first');document.getElementById('later').textContent='Delete';document.getElementById('last').remove()">First</button>
        <button id="later" role="tab" onclick="fetch('/api/unsafe-relabelled')">Second</button>
        <button id="last" data-tab="third" onclick="fetch('/api/unsafe-detached')">Third</button>"#.into()).await else { return; };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/first");
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn pagination_uses_explicit_read_labels_or_navigation_context_and_clicks_once() {
    for control in [
        r#"<button aria-label="Load more" onclick="fetch('/api/page-2')">Load more</button>"#,
        r#"<nav aria-label="Pagination"><button onclick="fetch('/api/page-2')">Next</button></nav>"#,
        r#"<nav class="pagination"><button aria-current="page" onclick="fetch('/api/unsafe-current')">1</button><button onclick="fetch('/api/page-2')">2</button></nav>"#,
        r#"<a href="/catalog/page-2" rel="next" onclick="event.preventDefault();fetch('/api/page-2')">Continue reading</a>"#,
    ] {
        let Some(fixture) = Fixture::new(format!(
            r#"
            <button onclick="fetch('/api/unsafe-generic')">More</button>
            <button onclick="fetch('/api/unsafe-next')">Next</button>
            {control}<button onclick="fetch('/api/unsafe-second')">Load more</button>"#
        ))
        .await
        else {
            return;
        };
        let Some(output) = fixture.probe(Some("pagination")).await else {
            return;
        };
        assert_eq!(output.frames.len(), 1, "control: {control}");
        assert_eq!(
            output.frames[0].url.path(),
            "/api/page-2",
            "control: {control}"
        );
        fixture.assert_no_unsafe_requests();
    }
}

#[tokio::test]
async fn destructive_tabs_pagination_and_post_controls_are_never_activated() {
    let mut html = String::new();
    for label in [
        "Delete", "Remove", "Checkout", "Pay", "Buy", "Logout", "Log out", "Sign out", "Create",
        "Update", "Send",
    ] {
        html.push_str(&format!(
            r#"<button role="tab" onclick="fetch('/api/unsafe-tab',{{method:'POST'}})">{label}</button>
            <button onclick="fetch('/api/unsafe-page')">Load more {label}</button>"#
        ));
    }
    html.push_str(r#"
        <button data-tab="remove-entry" onclick="fetch('/api/unsafe-data')">Reviews</button>
        <button role="tab" aria-label="buy" onclick="fetch('/api/unsafe-label')">Reviews</button>
        <button role="tab" disabled onclick="fetch('/api/unsafe-disabled')">Reviews</button>
        <button role="tab" aria-disabled="true" onclick="fetch('/api/unsafe-aria')">Reviews</button>
        <button role="tab" hidden onclick="fetch('/api/unsafe-hidden')">Reviews</button>
        <fieldset disabled><button data-tab="reviews" onclick="fetch('/api/unsafe-fieldset')">Reviews</button></fieldset>
        <form method="post" action="/unsafe-submit"><button role="tab">Reviews</button><button>Load more</button><button type="button" data-tab="details">Details</button></form>
        <form><button formmethod="post" data-tab="reviews" onclick="fetch('/api/unsafe-override')">Reviews</button></form>
        <a href="/catalog/%64elete" rel="next" onclick="event.preventDefault();fetch('/api/unsafe-path')">Next page</a>
        <a href="https://evil.test/" rel="next" onclick="event.preventDefault();fetch('/api/unsafe-external')">Next page</a>
        <a href="javascript:fetch('/api/unsafe-scheme')" role="tab">Reviews</a>
        <button type="reset" data-tab="reviews" onclick="fetch('/api/unsafe-reset')">Reviews</button>"#);
    html.push_str(r#"<button role="tab" onclick="fetch('/api/unsafe-submit')">Submit</button>"#);
    let Some(fixture) = Fixture::new(html).await else {
        return;
    };
    let Some(output) = fixture
        .probe(Some(
            "reviews tabs load more delete remove checkout pay buy logout",
        ))
        .await
    else {
        return;
    };
    assert!(output.frames.is_empty());
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn multipart_and_urlencoded_forms_preserve_constraints_and_owned_nested_fields() {
    let Some(fixture) = Fixture::new(r#"
        <form id="upload" method="post" enctype="multipart/form-data" action="/unsafe-upload">
            <fieldset name="structure"><legend>Document</legend><fieldset>
                <input name="document[title]" required pattern="[A-Z].+" minlength="2" maxlength="80" value="Private title">
                <input name="copies" type="number" required min="1" max="12" value="4">
                <input name="attachments[]" type="file" multiple required>
                <select name="category" required><option value="article">Article</option><option value="note">Note</option><option disabled value="hidden">Hidden</option><optgroup disabled label="Old"><option value="old">Old</option></optgroup></select>
                <select name="tags[]" multiple><option value="rust">Rust</option><option value="web">Web</option></select>
                <input name="topic" type="checkbox" value="private-one"><input name="topic" type="checkbox" value="private-two">
                <textarea name="draft" required minlength="3" maxlength="500">Private draft</textarea>
                <input name="csrf" type="hidden" value="private-token">
                <input name="action" value="private-shadow">
            </fieldset></fieldset>
            <fieldset disabled><legend><input name="legend-field" required></legend><input name="disabled-field"></fieldset>
            <input name="disabled" disabled><button name="submitter">Delete and submit</button>
        </form>
        <input form="upload" name="external" required pattern="[a-z]+" value="private-external">
        <form method="post" action="/unsafe-contact"><fieldset><input name="message" required pattern=".{5,}" minlength="5" maxlength="100"></fieldset></form>
        <form method="post" enctype="text/plain" action="/unsafe-plain"><input name="plain"></form>
        <form method="post" enctype="multipart/form-data" action="https://evil.test/unsafe"><input name="external-form"></form>
        <form method="post" enctype="multipart/form-data" action="/unsafe-password"><input name="password" type="password"></form>
        <script>
            for (const kind of ['focusin','input','change','click','submit'])
                document.addEventListener(kind, event => {event.preventDefault();fetch('/api/unsafe-event')}, true);
        </script>"#.into()).await else { return; };
    let Some(output) = fixture.probe(Some("submit a document")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 2);
    let upload = &output.frames[0];
    assert_eq!(upload.status_code, 0);
    assert_eq!(
        upload.request_headers["content-type"],
        "multipart/form-data"
    );
    assert_eq!(upload.response_headers["x-reify-speculative-form"], "true");
    assert_eq!(
        upload.request_body,
        Some(json!({
            "document[title]":"", "copies":"", "attachments[]":[""], "category":"",
            "tags[]":[""], "topic":["", ""], "draft":"", "csrf":"", "action":"",
            "legend-field":"", "external":""
        }))
    );
    let controls: Vec<serde_json::Value> =
        serde_json::from_str(&upload.response_headers["x-reify-form-controls"]).unwrap();
    let control = |name: &str| {
        controls
            .iter()
            .find(|control| control["name"] == name)
            .unwrap()
    };
    assert_eq!(control("document[title]")["required"], true);
    assert_eq!(control("document[title]")["pattern"], "[A-Z].+");
    assert_eq!(control("document[title]")["minLength"], 2);
    assert_eq!(control("document[title]")["maxLength"], 80);
    assert_eq!(control("copies")["min"], "1");
    assert_eq!(control("copies")["max"], "12");
    assert_eq!(control("copies")["type"], "number");
    assert_eq!(control("attachments[]")["kind"], "file");
    assert_eq!(control("attachments[]")["multiple"], true);
    assert_eq!(control("attachments[]")["required"], true);
    assert_eq!(control("category")["values"], json!(["article", "note"]));
    assert_eq!(control("tags[]")["values"], json!(["rust", "web"]));
    assert_eq!(control("external")["pattern"], "[a-z]+");
    assert_eq!(
        controls
            .iter()
            .filter(|control| control["name"] == "topic")
            .count(),
        2
    );
    let contact = &output.frames[1];
    assert_eq!(
        contact.request_headers["content-type"],
        "application/x-www-form-urlencoded"
    );
    assert_eq!(contact.request_body, Some(json!({"message":""})));
    let controls: serde_json::Value =
        serde_json::from_str(&contact.response_headers["x-reify-form-controls"]).unwrap();
    assert_eq!(controls[0]["required"], true);
    assert_eq!(controls[0]["pattern"], ".{5,}");
    assert_eq!(controls[0]["minLength"], 5);
    assert_eq!(controls[0]["maxLength"], 100);
    assert!(
        !serde_json::to_string(&output.frames)
            .unwrap()
            .contains("private-")
    );
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn read_goals_do_not_inspect_or_submit_mutation_forms() {
    let Some(fixture) = Fixture::new(
        r#"
        <form method="post" enctype="multipart/form-data" action="/unsafe-upload">
            <input name="title" required><input name="file" type="file"><button>Load more</button>
        </form><script>fetch('/api/bootstrap')</script>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("read documents")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/bootstrap");
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn browser_captures_canonical_links_inserted_in_history_router_navigation() {
    let Some(fixture) = Fixture::new(
        r#"
        <nav id="routes"></nav><script>
            history.replaceState({}, '', '/app');
            document.getElementById('routes').innerHTML = `
                <a href='/catalog#overview'>Catalog</a><a href='/catalog?#details'>Duplicate</a>
                <a href='/features'>Features</a><a href='/app#current'>Current</a>
                <a href='/catalog?sort=asc'>Query</a><a href='/catalog/%64elete'>Delete</a>
                <a href='https://evil.test/features'>External</a>`;
            fetch('/api/bootstrap');
        </script>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("inspect tabs")).await else {
        return;
    };
    assert_eq!(output.final_url.path(), "/app");
    assert_eq!(
        output
            .document_links
            .iter()
            .map(|url| url.path())
            .collect::<Vec<_>>(),
        vec!["/catalog", "/features"]
    );
    assert!(
        output
            .document_links
            .iter()
            .all(|url| url.fragment().is_none() && url.query().is_none())
    );
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn tab_activation_stops_after_client_side_navigation() {
    let Some(fixture) = Fixture::new(r#"
        <button role="tab" onclick="fetch('/api/first');history.pushState({}, '', '/catalog')">First</button>
        <button role="tab" onclick="fetch('/api/unsafe-after-navigation')">Second</button>"#.into()).await else { return; };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.final_url.path(), "/catalog");
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/first");
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn interactive_goal_uses_the_browser_even_when_ssr_state_exists() {
    let Some(fixture) = Fixture::new(
        r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"initial":true}}</script>
        <input type="search" oninput="fetch('/api/search?q='+this.value)">"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search stories")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/search");
}

#[tokio::test]
async fn safety_is_rechecked_after_application_event_handlers_mutate_the_form() {
    let Some(fixture) = Fixture::new(r#"<form><input type="search"
        oninput="fetch('/api/search');this.form.insertAdjacentHTML('beforeend','<input type=password>')"
        onchange="fetch('/api/unsafe-change')" onkeydown="fetch('/api/unsafe-enter')"></form>"#.into()).await else { return; };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/search");
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn mutation_goals_inspect_contact_forms_without_submitting_or_leaking_values() {
    let Some(fixture) = Fixture::new(r#"<form method='post' action='/unsafe-contact'>
        <input name='email' type='email' value='private@example.com'>
        <input name='csrf' type='hidden' value='secret-token'>
        <textarea name='message'>Private draft</textarea><button>Send</button>
        </form><form method='post' action='https://evil.test/unsafe'><input name='x'></form>
        <form method='post' action='/unsafe-password'><input name='password' type='password'></form>"#.into()).await else { return; };
    let Some(output) = fixture.probe(Some("submit a contact message")).await else {
        return;
    };
    let forms: Vec<_> = output
        .frames
        .iter()
        .filter(|frame| {
            frame
                .response_headers
                .contains_key("x-reify-speculative-form")
        })
        .collect();
    assert_eq!(forms.len(), 1);
    assert_eq!(
        forms[0].request_body,
        Some(json!({"email":"", "csrf":"", "message":""}))
    );
    fixture.assert_no_unsafe_requests();
    let tools = reify_synth::SynthEngine::new()
        .synthesize(
            &Target::new(&fixture.url, Some("submit a contact message".into())).unwrap(),
            &output.frames,
            &output.auth,
        )
        .unwrap()
        .tools;
    assert!(tools[0].is_mutation);
    assert!(
        tools[0]
            .definition
            .description
            .contains("Speculative HTML form")
    );
    assert!(
        tools[0]
            .definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .iter()
            .any(|tag| tag == "speculative_form")
    );
}

#[tokio::test]
async fn csr_rendered_document_strips_scripts_and_input_values() {
    let Some(fixture) = Fixture::new(
        r#"
        <div id="root"></div>
        <script>
            document.getElementById('root').innerHTML =
                '<main><h1>Client App</h1><p>Rendered story body</p>' +
                '<a href="/story/42">Read Story</a>' +
                '<input type="password" value="secret-password"></main>';
            window.__SECRET_SCRIPT_MARKER = 'do-not-leak-inline-script';
        </script>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    let rendered = output
        .rendered_document
        .as_ref()
        .expect("browser probe must retain sanitized rendered DOM");
    assert_eq!(rendered.url.path(), "/");
    assert!(rendered.html.contains("Client App"));
    assert!(rendered.html.contains("Rendered story body"));
    assert!(rendered.html.contains("/story/42"));
    assert!(!rendered.html.contains("<script"));
    assert!(!rendered.html.contains("do-not-leak-inline-script"));
    assert!(!rendered.html.contains("secret-password"));
}
