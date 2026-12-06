#[path = "../../../test-support/environment.rs"]
mod environment;
use reify_core::domain::Target;
use reify_probe::{ProbeEngine, ProbeOutput, action, process};
use serde_json::json;
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

/// Real DOM/event/network fixtures sharing a browser with isolated probe contexts.
struct Fixture {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
    engine: Arc<ProbeEngine>,
}

impl Fixture {
    async fn new(html: String) -> Option<Self> {
        let listener = environment::loopback_listener().await?;
        static ENGINE: tokio::sync::Mutex<Weak<ProbeEngine>> =
            tokio::sync::Mutex::const_new(Weak::new());
        let engine = {
            let mut shared = ENGINE.lock().await;
            if let Some(engine) = shared.upgrade() {
                engine
            } else {
                let engine = Arc::new(
                    ProbeEngine::new()
                        .with_pool(NonZeroUsize::new(1000).unwrap(), Duration::from_secs(60)),
                );
                if process::discover().is_ok() {
                    let warmup_listener = environment::loopback_listener().await?;
                    let warmup_url = format!("http://{}", warmup_listener.local_addr().unwrap());
                    let warmup_server = tokio::spawn(async move {
                        axum::serve(
                            warmup_listener,
                            axum::Router::new().fallback(|| async {
                                axum::response::Html("<script>void fetch;</script>")
                            }),
                        )
                        .await
                        .unwrap();
                    });
                    let target = Target::new(&warmup_url, Some("search".into())).unwrap();
                    let prepared = engine.probe(&target, Duration::from_secs(60)).await;
                    warmup_server.abort();
                    prepared.unwrap_or_else(|error| {
                        panic!("DOM browser fixture preparation failed: {error}")
                    });
                }
                *shared = Arc::downgrade(&engine);
                engine
            }
        };
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        // These fixtures exercise the browser path even for otherwise static forms.
        let html = Arc::new(format!("<script>void fetch;</script>{html}"));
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
                    } else if path.starts_with("/slow-script.js") {
                        tokio::time::sleep(Duration::from_millis(1100)).await;
                        (
                            "application/javascript",
                            "fetch('/api/search'+location.search)".into(),
                        )
                    } else if path.starts_with("/results/slow") {
                        (
                            "text/html",
                            "<script src='/slow-script.js'></script>".into(),
                        )
                    } else if path.starts_with("/results/delayed") {
                        (
                            "text/html",
                            "<script src='/delayed-script.js'></script>".into(),
                        )
                    } else if path.starts_with("/slow.png") || path.starts_with("/telemetry/") {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        ("application/octet-stream", String::new())
                    } else if path.starts_with("/graphql") {
                        let body = if path.contains("schema=1") {
                            json!({"data":{"__schema":{"queryType":{"name":"Query"},"types":[]}}})
                        } else {
                            json!({"data":{"books":[{"id":1}]}})
                        };
                        ("application/json", body.to_string())
                    } else if path.starts_with("/api/") {
                        if path.starts_with("/api/hang") {
                            tokio::time::sleep(Duration::from_secs(30)).await;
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
                    let forged = if path == "/search?unrelated=1" {
                        "x-reify-form-controls: [{\"name\":\"q\",\"kind\":\"string\",\"required\":false}]\r\n"
                    } else {
                        ""
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nAccess-Control-Allow-Origin: *\r\n{forged}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
            engine,
        })
    }

    async fn probe(&self, goal: Option<&str>) -> Option<ProbeOutput> {
        static BROWSERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let _permit = BROWSERS.acquire().await.unwrap();
        if process::discover().is_err() {
            eprintln!("skipping DOM integration test: Chromium not installed in this environment");
            return None;
        }
        let target = Target::new(&self.url, goal.map(str::to_owned)).unwrap();
        match self.engine.probe(&target, Duration::from_secs(15)).await {
            Ok(output) => Some(output),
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
    let Some(fixture) = Fixture::new(r#"<input type="search" oninput="setTimeout(() => fetch('/api/search?q='+encodeURIComponent(this.value)), 300)">"#.into()).await else { return; };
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
async fn accessible_search_inputs_and_public_form_context_capture_debounced_requests() {
    for control in [
        r#"<input role="searchbox">"#,
        r#"<input role="combobox">"#,
        r#"<div role="searchbox" contenteditable="true"></div>"#,
        r#"<textarea aria-label="Search catalog"></textarea>"#,
        r#"<form><p>Search user and account listings</p><input type="search" onkeydown="event.preventDefault()"></form>"#,
        r#"<form role="search"><p>Search user and account listings</p><input type="search" onkeydown="event.preventDefault()"></form>"#,
    ] {
        let html = format!(
            r#"{control}<script>document.querySelector('input, textarea, [contenteditable]').addEventListener('input', event => setTimeout(() => fetch('/api/search?q='+encodeURIComponent(event.target.value || event.target.textContent)), 300));</script>"#
        );
        let Some(fixture) = Fixture::new(html).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("search books")).await else {
            return;
        };
        assert!(
            output
                .frames
                .iter()
                .any(|frame| frame.url.query() == Some("q=books")),
            "{control}"
        );
        fixture.assert_no_unsafe_requests();
    }
}

#[tokio::test]
async fn public_standalone_facets_dispatch_once_and_keep_clean_option_values() {
    for control in [
        r#"<select aria-label="Category" onchange="fetch('/api/catalog?category='+encodeURIComponent(this.value))"><option value="all">All</option><option value="Arts, crafts & design">Arts</option></select>"#,
        r#"<search><select aria-label="Results per page" onchange="fetch('/api/catalog?limit='+this.value)"><option value="10">10</option><option value="25">25</option></select></search>"#,
        r#"<label>Category <input type="checkbox" onchange="fetch('/api/catalog?category=books')"></label>"#,
        r#"<input type="radio" aria-label="Category books" onchange="fetch('/api/catalog?category=books')">"#,
        r#"<button role="switch" aria-label="Filter books" aria-checked="false" onclick="fetch('/api/catalog?category=books')"></button>"#,
        r#"<div role="listbox" aria-label="Category"><div role="option" aria-selected="false" onclick="fetch('/api/catalog?category=books')">Books</div></div>"#,
    ] {
        let Some(fixture) = Fixture::new(control.into()).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("filter catalog")).await else {
            return;
        };
        assert_eq!(output.frames.len(), 1, "{control}");
        assert_eq!(output.frames[0].url.path(), "/api/catalog");
        if control.starts_with("<select") {
            assert!(
                output.frames[0]
                    .url
                    .query_pairs()
                    .any(|(key, value)| key == "category" && value == "Arts, crafts & design")
            );
        }
        fixture.assert_no_unsafe_requests();
    }
}

#[tokio::test]
async fn reveal_search_and_facet_passes_are_chained_without_repeating_search() {
    let Some(fixture) = Fixture::new(r#"
        <button aria-controls="drawer" onclick="document.getElementById('drawer').hidden=false;this.setAttribute('aria-expanded','true')">Search</button>
        <section id="drawer" hidden>
          <input type="search" oninput="setTimeout(()=>{fetch('/api/search?q='+this.value);document.getElementById('facet').hidden=false},300)">
          <select id="facet" hidden aria-label="Category" onchange="fetch('/api/catalog?category='+this.value)"><option value="all">All</option><option value="books">Books</option></select>
        </section>"#.into()).await else { return };
    let Some(output) = fixture.probe(Some("search books")).await else {
        return;
    };
    assert_eq!(
        output
            .frames
            .iter()
            .filter(|frame| frame.url.path() == "/api/search")
            .count(),
        1
    );
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.url.path() == "/api/catalog")
    );
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn cold_navigation_blocks_nonessential_downloads_before_they_can_delay_load() {
    let Some(fixture) = Fixture::new(
        r#"<img src="/slow.png"><script>fetch('/api/books');fetch('/telemetry/collect')</script>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/books");
    assert!(
        output.duration_ms < 1500,
        "cold navigation took {}ms",
        output.duration_ms
    );
    let requests = fixture.requests.lock().unwrap();
    assert!(
        !requests
            .iter()
            .any(|path| path.starts_with("/slow.png") || path.starts_with("/telemetry/"))
    );
}

#[tokio::test]
async fn clean_api_capture_skips_the_rendered_dom_layout_walk() {
    let Some(fixture) = Fixture::new(r#"<a href="/catalog">Catalog</a><script>fetch('/api/books');window.getComputedStyle=()=>{throw new Error('unnecessary layout walk')}</script>"#.into()).await else { return };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert!(output.rendered_document.is_none());
    assert_eq!(output.document_links[0].path(), "/catalog");
}

#[tokio::test]
async fn explicit_document_goal_keeps_prose_without_search_or_graphql_introspection() {
    let Some(fixture) = Fixture::new(
        r#"<main><h1>Async reference</h1><p>Tasks run concurrently using an event loop.</p></main>
        <form action="/search"><label>Search <input type="search" name="q"></label></form>
        <script>fetch('/api/stories');fetch('/graphql?initial=1')</script>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("read page")).await else {
        return;
    };
    assert_eq!(output.final_url.as_str().trim_end_matches('/'), fixture.url);
    assert_eq!(output.frames.len(), 2);
    assert!(output.frames.iter().all(|frame| frame.method == "GET"));
    let rendered = output
        .rendered_document
        .as_ref()
        .expect("a document goal retains bounded DOM even with API captures");
    assert_eq!(rendered.url, output.final_url);
    assert!(rendered.html.contains("Async reference"));
    assert!(
        rendered
            .html
            .contains("Tasks run concurrently using an event loop.")
    );
    let requests = fixture.requests.lock().unwrap();
    assert!(requests.iter().any(|path| path == "/api/stories"));
    assert!(requests.iter().any(|path| path == "/graphql?initial=1"));
    assert!(
        requests
            .iter()
            .all(|path| !path.starts_with("/search") && path != "/graphql")
    );
    drop(requests);

    let target = Target::new(&fixture.url, Some("read page".into())).unwrap();
    let compiled = reify_synth::SynthEngine::new()
        .synthesize_for_page(&target, &output.frames, &output.auth, &output.final_url)
        .unwrap();
    assert_eq!(compiled.primary_tool_name, "read_document");
    assert_eq!(
        compiled.tools[0].execution.upstream_url_template,
        output.final_url.as_str()
    );
}

#[tokio::test]
async fn document_goal_handling_preserves_api_absent_and_search_goals() {
    let Some(fixture) = Fixture::new(
        r#"<main><h1>Async reference</h1><p>Tasks run concurrently using an event loop.</p></main>
        <form action="/search"><label>Search <input type="search" name="q"></label></form>
        <script>fetch('/api/stories')</script>"#
            .into(),
    )
    .await
    else {
        return;
    };
    for goal in [None, Some("stories")] {
        let Some(output) = fixture.probe(goal).await else {
            return;
        };
        assert_eq!(output.final_url.as_str().trim_end_matches('/'), fixture.url);
        assert_eq!(output.frames.len(), 1);
        assert_eq!(output.frames[0].url.path(), "/api/stories");
        assert!(output.rendered_document.is_none());
    }
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|path| !path.starts_with("/search"))
    );

    let Some(output) = fixture.probe(Some("search stories")).await else {
        return;
    };
    assert_eq!(output.final_url.path(), "/search");
    assert_eq!(output.final_url.query(), Some("q=stories"));
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.url.path() == "/search"
                && frame.response_headers.contains_key("x-reify-form-controls"))
    );
}

#[tokio::test]
async fn graphql_search_posts_are_captured_but_handler_mutations_never_reach_the_server() {
    let Some(fixture) = Fixture::new(r#"<input type="search" oninput="fetch('/graphql',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({query:'query Books($q: String) { books(q: $q) { ...Book } } fragment Book on Book { id }',variables:{q:this.value}})});fetch('/graphql?unsafe=mutation',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({query:'mutation { touch }'})})">"#.into()).await else { return };
    let Some(output) = fixture.probe(Some("search books")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 2);
    assert_eq!(output.frames[0].method, "POST");
    assert_eq!(
        output.frames[0].request_body.as_ref().unwrap()["variables"]["q"],
        "books"
    );
    assert_eq!(
        output.frames[0].response_body,
        Some(json!({"data":{"books":[{"id":1}]}}))
    );
    assert!(
        output.frames[1].request_body.as_ref().unwrap()["query"]
            .as_str()
            .unwrap()
            .contains("__schema")
    );
    fixture.assert_no_unsafe_requests();
    assert!(
        !fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path.contains("unsafe"))
    );
}

#[tokio::test]
async fn observed_graphql_endpoint_gets_one_passive_introspection_attempt() {
    let Some(fixture) = Fixture::new(r#"<script>fetch('/graphql')</script>"#.into()).await else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 2);
    assert_eq!(output.frames[0].method, "GET");
    let introspection = &output.frames[1];
    assert_eq!(introspection.method, "POST");
    assert!(
        introspection.request_body.as_ref().unwrap()["query"]
            .as_str()
            .unwrap()
            .contains("__schema")
    );
    assert_eq!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.as_str() == "/graphql")
            .count(),
        2
    );
}

#[tokio::test]
async fn hidden_graphql_mutations_and_inline_credentials_are_blocked_before_dispatch() {
    let queries = json!([
        "query Books { books { id } } # comment\rmutation Touch { touch }",
        r#"query Books { books(q: "Bearer fixture") { id } }"#,
        r#"query Books { books(q: "\u0042earer fixture") { id } }"#,
        r#"query Books { books(apiKey: "fixture") { id } }"#,
    ]);
    let html = format!(
        r#"<input type="search"><script>
        document.querySelector('input').oninput=event=>{{
            for(const query of {queries}) fetch('/graphql?unsafe=inline',{{method:'POST',headers:{{'Content-Type':'application/json'}},body:JSON.stringify({{query,operationName:query.includes('mutation Touch')?'Touch':'Books'}})}}).catch(()=>{{}});
            fetch('/api/search?q='+encodeURIComponent(event.target.value));
        }};
    </script>"#
    );
    let Some(fixture) = Fixture::new(html).await else {
        return;
    };
    let Some(output) = fixture.probe(Some("search books")).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/search");
    fixture.assert_no_unsafe_requests();
}

#[tokio::test]
async fn existing_graphql_schema_skips_passive_introspection() {
    let Some(fixture) = Fixture::new(r#"<script>fetch('/graphql?schema=1')</script>"#.into()).await
    else {
        return;
    };
    let Some(output) = fixture.probe(None).await else {
        return;
    };
    assert_eq!(output.frames.len(), 1);
    assert!(
        output.frames[0]
            .response_body
            .as_ref()
            .unwrap()
            .pointer("/data/__schema")
            .is_some()
    );
    assert_eq!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.starts_with("/graphql"))
            .count(),
        1
    );
}

#[tokio::test]
async fn safe_search_can_capture_a_first_party_subdomain_api() {
    let Some(mut fixture) = Fixture::new(r#"<input type="search" oninput="const url=new window.URL('/api/search',location.href);url.hostname='api.'+location.hostname;url.searchParams.set('q',this.value);fetch(url)">"#.into()).await else { return };
    fixture.url = fixture.url.replace("127.0.0.1", "localhost");
    let Some(output) = fixture.probe(Some("search books")).await else {
        return;
    };
    assert_eq!(
        output.frames.len(),
        1,
        "requests={:?}",
        fixture.requests.lock().unwrap()
    );
    assert_eq!(output.frames[0].url.host_str(), Some("api.localhost"));
    assert_eq!(output.frames[0].url.query(), Some("q=books"));
    assert!(output.frames[0].response_body.is_some());
}

#[tokio::test]
async fn private_or_scripted_facets_and_unrelated_textareas_are_not_activated() {
    for control in [
        r#"<select aria-label="Category"><option value="all">All</option><option value="javascript:alert(1)">Bad</option></select>"#,
        r#"<select aria-label="Category"><option value="all">All</option><option value="Bearer private">Bad</option></select>"#,
        r#"<select aria-label="Category"><option value="all">All</option><option value="delete account">Bad</option></select>"#,
        r#"<select aria-label="Category"><option value="all">All</option><option value="books">Delete account</option></select>"#,
        r#"<select aria-label="Category"><option value="all">All</option><option value="books" label="Delete account">Books</option></select>"#,
        r#"<select aria-label="Category"><option value="all">All</option><optgroup label="Delete account"><option value="books">Books</option></optgroup></select>"#,
        r#"<input type="checkbox" aria-label="Account status">"#,
        r#"<input type="password" role="searchbox">"#,
        r#"<textarea aria-label="Message"></textarea>"#,
        r#"<form><input type="search"><input type="password"></form>"#,
        r#"<form method="post"><textarea aria-label="Search"></textarea></form>"#,
        r#"<button role="switch" aria-label="Filter account" aria-checked="false"></button>"#,
    ] {
        let Some(fixture) = Fixture::new(format!(r#"{control}<script>for(const name of ['focusin','input','change','click','submit'])document.addEventListener(name,()=>fetch('/api/unsafe-control'));</script>"#)).await else { return };
        let Some(output) = fixture.probe(Some("filter catalog")).await else {
            return;
        };
        assert!(output.frames.is_empty(), "{control}");
        fixture.assert_no_unsafe_requests();
    }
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
async fn safe_hidden_search_defaults_are_captured_and_unsafe_values_block_submission() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/search">
            <input type="search" name="query">
            <input type="hidden" name="searchtype" value="all">
            <input type="hidden" name="source" value="header">
        </form>"#
            .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search transformer")).await else {
        return;
    };
    let frame = output
        .frames
        .iter()
        .find(|frame| frame.url.path() == "/search")
        .expect("the safe GET form should submit");
    assert_eq!(
        frame.url.query(),
        Some("query=transformer&searchtype=all&source=header")
    );
    let controls: serde_json::Value =
        serde_json::from_str(&frame.response_headers["x-reify-form-controls"]).unwrap();
    for (name, value) in [("searchtype", "all"), ("source", "header")] {
        let control = controls
            .as_array()
            .unwrap()
            .iter()
            .find(|control| control["name"] == name)
            .unwrap();
        assert_eq!(control["kind"], "hidden");
        assert_eq!(control["required"], false);
        assert_eq!(control["values"], json!([value]));
    }

    for (name, value) in [
        ("_csrf_token", "fixture-private-value"),
        ("session_id", "fixture-private-value"),
        ("source", "Bearer secret"),
        ("source", "a1b2c3d4e5f6a1b2c3d4e5f6"),
        ("source", "delete/evil"),
    ] {
        let html = format!(
            r#"<form action="/search">
                <input type="search" name="query">
                <input type="hidden" name="searchtype" value="all">
                <input type="hidden" name="{name}" value="{value}">
            </form>"#
        );
        let Some(fixture) = Fixture::new(html).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("search transformer")).await else {
            return;
        };
        fixture.assert_no_unsafe_requests();
        assert!(
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|path| !path.starts_with("/search")),
            "unsafe hidden input reached the GET form: {name}={value}"
        );
        assert!(
            output
                .frames
                .iter()
                .all(|frame| frame.url.path() != "/search"),
            "unsafe hidden input was captured: {name}={value}"
        );
    }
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
async fn explicit_cross_origin_search_destination_is_not_submitted() {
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
    assert!(destination.requests.lock().unwrap().is_empty());
    assert!(output.frames.is_empty());
    assert_eq!(output.final_url.as_str().trim_end_matches('/'), fixture.url);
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
async fn custom_search_openers_are_activated_once() {
    for (html, expected_path) in [
        (
            r#"<div role="button" onclick="fetch('/api/search')">Search</div>"#,
            "/api/search",
        ),
        (
            r#"<a role="button" href="/search?query=books" onclick="event.preventDefault();fetch('/api/search')">Search books</a>"#,
            "/api/search",
        ),
        (
            r#"<search-trigger role="button" onclick="fetch('/api/custom-search')">Search</search-trigger>"#,
            "/api/custom-search",
        ),
        (
            r#"<form action="/search"><div role="button" onclick="fetch('/api/search')">Search</div></form>"#,
            "/api/search",
        ),
    ] {
        let Some(fixture) = Fixture::new(html.into()).await else {
            return;
        };
        let Some(output) = fixture.probe(None).await else {
            return;
        };
        assert!(
            output
                .frames
                .iter()
                .any(|frame| frame.url.path() == expected_path),
            "safe search opener did not run: {html}; final_url={}; requests={:?}",
            output.final_url,
            fixture.requests.lock().unwrap()
        );
        assert_eq!(
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|path| path.starts_with(expected_path))
                .count(),
            1,
            "safe search opener should run once: {html}"
        );
        fixture.assert_no_unsafe_requests();
    }
}

#[tokio::test]
async fn custom_search_openers_keep_existing_safety_guards() {
    for html in [
        r#"<div role="button" onclick="fetch('/api/unsafe-post',{method:'POST',body:'fixture'})">Search</div>"#,
        r#"<div role="button" onclick="fetch('/api/delete')">Search and Delete</div>"#,
        r#"<div role="button" aria-expanded="true" onclick="fetch('/api/unsafe-expanded')">Search</div>"#,
        r#"<div role="button" onclick="fetch('/api/logout')">Search and Logout</div>"#,
        r#"<x-search hidden></x-search><script>const root=document.querySelector('x-search').attachShadow({mode:'open'});const button=document.createElement('div');button.setAttribute('role','button');button.onclick=()=>fetch('/api/unsafe-hidden');button.textContent='Search';root.append(button);</script>"#,
        r#"<a role="button" href="https://evil.test/search">Search</a>"#,
        r#"<form method="post" action="/unsafe-submit"><div role="button" onclick="fetch('/api/unsafe-form')">Search</div></form>"#,
        r#"<form action="/search"><div role="button" formaction="/api/unsafe-override" onclick="fetch('/api/unsafe-formaction')">Search</div></form>"#,
        r#"<div role="button" type="submit" onclick="fetch('/api/unsafe-submit-type')">Search</div>"#,
    ] {
        let Some(fixture) = Fixture::new(html.into()).await else {
            return;
        };
        let Some(output) = fixture.probe(None).await else {
            return;
        };
        fixture.assert_no_unsafe_requests();
        assert_eq!(
            output.final_url.as_str().trim_end_matches('/'),
            fixture.url,
            "unsafe opener navigated away: {html}"
        );
        assert!(
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|path| matches!(path.as_str(), "/" | "/favicon.ico")),
            "unsafe custom search opener caused a request: {html}; requests={:?}",
            fixture.requests.lock().unwrap()
        );
        assert!(
            output.frames.is_empty(),
            "unsafe custom search opener produced frames: {html}"
        );
    }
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
        // Includes cold Chromium startup and context teardown as well as observation.
        // The 30-second response must still outlast the entire successful probe.
        assert!(
            output.duration_ms < 15_000,
            "probe waited for a stalled action response: {}ms",
            output.duration_ms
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

#[tokio::test]
async fn search_reveal_is_followed_once_by_shadow_input_submission() {
    let Some(fixture) = Fixture::new(r#"
        <button aria-controls="drawer" aria-expanded="false" onclick="fetch('/api/metadata');this.setAttribute('aria-expanded','true');document.getElementById('drawer').hidden=false">Search</button>
        <div id="drawer" hidden><ol-search-modal></ol-search-modal></div>
        <script>for(let i=0;i<110;i++){const host=document.createElement('span');document.body.append(host);host.attachShadow({mode:'open'}).innerHTML='<i></i>';}
        document.querySelector('ol-search-modal').attachShadow({mode:'open'}).innerHTML = `<input type="search" aria-label="Search books" onkeydown="if(event.key==='Enter')location.href='/search?query='+encodeURIComponent(this.value)">`;</script>
    "#.into()).await else { return };
    let Some(output) = fixture.probe(Some("search papers")).await else {
        return;
    };
    let frame = output
        .frames
        .iter()
        .find(|frame| frame.url.path() == "/search")
        .expect("reveal -> shadow input -> Enter must capture a search document");
    assert_eq!(frame.url.query(), Some("query=papers"));
    assert!(frame.response_headers.contains_key("x-reify-form-controls"));
    assert_eq!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.starts_with("/search"))
            .count(),
        1
    );
}

#[tokio::test]
async fn expanded_toggle_does_not_preempt_a_revealed_input_and_sticky_toggle_cannot_loop() {
    for expanded in [true, false] {
        let html = if expanded {
            r#"<button aria-controls="drawer" aria-expanded="true" onclick="fetch('/api/unsafe-reselect')">Search</button><div id="drawer"><form action="/search"><input type="search" name="query"></form></div>"#
        } else {
            r#"<button aria-controls="drawer" aria-expanded="false" onclick="this.dataset.clicks=String(+(this.dataset.clicks||0)+1);if(+this.dataset.clicks>1)fetch('/api/unsafe-loop')">Search</button><div id="drawer" hidden></div>"#
        };
        let Some(fixture) = Fixture::new(html.into()).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("search papers")).await else {
            return;
        };
        fixture.assert_no_unsafe_requests();
        assert_eq!(
            output
                .frames
                .iter()
                .any(|frame| frame.url.path() == "/search"),
            expanded
        );
    }
}

#[tokio::test]
async fn shadow_search_controls_respect_composed_hosts_and_forms() {
    for (host, content) in [
        ("hidden", "<input type='search' style='visibility:visible'>"),
        ("inert", "<input type='search'>"),
        ("aria-hidden='true'", "<input type='search'>"),
        ("aria-disabled='true'", "<input type='search'>"),
        ("aria-label='Account email search'", "<input type='search'>"),
        (
            "formaction='https://evil.test/search'",
            "<input type='search'>",
        ),
        ("", "<input type='password' name='query'>"),
        ("", "<input type='search'><input type='password'>"),
        ("", "<form method='post'><input type='search'></form>"),
        (
            "",
            "<form action='https://evil.test/search'><input type='search'></form>",
        ),
        ("", "<form target='_blank'><input type='search'></form>"),
    ] {
        let html = format!(
            r#"<div id="host" {host}></div><script>
            const root=document.getElementById('host').attachShadow({{mode:'open'}});
            root.innerHTML={};
            root.addEventListener('input',()=>fetch('/api/unsafe-shadow'));
            root.addEventListener('focusin',()=>fetch('/api/unsafe-shadow'));
        </script>"#,
            serde_json::to_string(content).unwrap()
        );
        let Some(fixture) = Fixture::new(html).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("search papers")).await else {
            return;
        };
        fixture.assert_no_unsafe_requests();
        assert!(output.frames.is_empty(), "host={host} content={content}");
    }
    let Some(fixture) = Fixture::new(r#"<form method="post"><div id="host"></div></form><script>document.getElementById('host').attachShadow({mode:'open'}).innerHTML=`<input type="search" oninput="fetch('/api/unsafe-ancestor')">`;</script>"#.into()).await else { return };
    let Some(output) = fixture.probe(Some("search papers")).await else {
        return;
    };
    fixture.assert_no_unsafe_requests();
    assert!(output.frames.is_empty());
}

#[tokio::test]
async fn discovery_network_guard_blocks_handler_mutations_and_private_queries() {
    for html in [
        r#"<input type="search" oninput="fetch('/api/unsafe-post',{method:'POST',body:'fixture'})">"#,
        r#"<form action="/search" onsubmit="this.method='POST';this.action='/api/unsafe-submit'"><input type="search" name="q"></form>"#,
        r#"<input type="search" oninput="fetch('/api/unsafe-private?csrf=fixture-private-value')">"#,
        r#"<form action="/search"><input type="search" name="q"><input type="hidden" name="csrf" value="fixture-private-value"></form>"#,
        r#"<form action="/search"><input type="search" name="q"><input type="hidden" name="api_key" value="fixture-private-value"></form>"#,
        r#"<input type="search" oninput="fetch('/api/search?query='+encodeURIComponent(this.value)+'&cookie=fixture-private-value')">"#,
        r#"<form action="/search"><input type="search" name="q"><input type="hidden" name="passwd" value="fixture-private-value"></form>"#,
        r#"<input type="search" oninput="fetch('/api/search?query='+encodeURIComponent(this.value)+'&signature=fixture-private-value')">"#,
        r#"<input type="search" oninput="fetch('/delete?query='+encodeURIComponent(this.value))">"#,
    ] {
        let Some(fixture) = Fixture::new(html.into()).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("search papers")).await else {
            return;
        };
        fixture.assert_no_unsafe_requests();
        assert!(
            !fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.starts_with("/delete") || path.contains("fixture-private-value"))
        );
        assert!(output.frames.is_empty());
    }
}

#[tokio::test]
async fn unrelated_same_path_html_and_upstream_markers_are_not_trusted() {
    let Some(fixture) = Fixture::new(r#"<form action="/search"><input type="search" name="q" oninput="fetch('/search?unrelated=1')" onkeydown="event.preventDefault()"></form>"#.into()).await else { return };
    let Some(output) = fixture.probe(Some("search papers")).await else {
        return;
    };
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path == "/search?unrelated=1")
    );
    assert!(
        output
            .frames
            .iter()
            .all(|frame| !frame.response_headers.contains_key("x-reify-form-controls"))
    );
}

#[tokio::test]
async fn shadow_discovery_node_and_depth_budgets_fail_closed() {
    for script in [
        "document.body.insertAdjacentHTML('afterbegin','<span></span>'.repeat(8200));",
        "for(let i=0;i<260;i++){const host=document.createElement('span');document.body.append(host);host.attachShadow({mode:'open'});}",
        "let host=document.body;for(let i=0;i<10;i++){const child=document.createElement('div');host.append(child);host=child.attachShadow({mode:'open'});}host.innerHTML='<input type=search oninput=fetch(\"/api/unsafe-depth\")>';",
    ] {
        let html = format!(
            r#"<input type="search" oninput="fetch('/api/unsafe-budget')"><script>{script}</script>"#
        );
        let Some(fixture) = Fixture::new(html).await else {
            return;
        };
        let Some(output) = fixture.probe(Some("search papers")).await else {
            return;
        };
        fixture.assert_no_unsafe_requests();
        assert!(output.frames.is_empty());
    }
}

#[tokio::test]
async fn search_navigation_outlasting_the_short_xhr_window_is_still_observed() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/results/slow"><input name="q" type="search"></form>"#.into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search papers")).await else {
        return;
    };
    assert_eq!(output.final_url.path(), "/results/slow");
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.url.path() == "/api/search" && frame.response_body.is_some())
    );
    assert!(output.duration_ms < 8000);
}

#[tokio::test]
async fn slotted_search_input_cannot_escape_a_hidden_shadow_ancestor() {
    let Some(fixture) = Fixture::new(r#"<div id="host"><input slot="search" type="search" oninput="fetch('/api/unsafe-slotted')"></div><script>document.getElementById('host').attachShadow({mode:'open'}).innerHTML='<div aria-hidden="true"><slot name="search"></slot></div>';</script>"#.into()).await else { return };
    let Some(output) = fixture.probe(Some("search papers")).await else {
        return;
    };
    fixture.assert_no_unsafe_requests();
    assert!(output.frames.is_empty());
}

#[tokio::test]
async fn public_keyword_search_name_is_not_mistaken_for_a_credential_key() {
    let Some(fixture) = Fixture::new(
        r#"<form action="/search"><input type="search" name="keyword"></form>"#.into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search papers")).await else {
        return;
    };
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.url.query() == Some("keyword=papers")
                && frame.response_headers.contains_key("x-reify-form-controls"))
    );
}

#[tokio::test]
async fn custom_role_button_respects_formmethod_and_formaction_and_non_html_controls() {
    let Some(fixture) = Fixture::new(
        r#"
        <div role="button" formmethod="post" onclick="fetch('/api/unsafe-post')">Search</div>
        <div role="button" formaction="https://evil.test/delete" onclick="fetch('/api/unsafe-action')">Search</div>
        <svg role="button"><title>Search</title></svg>
        <div role="button" tabindex="0" onclick="fetch('/api/search?q=safe')">Search</div>
        "#
        .into(),
    )
    .await
    else {
        return;
    };
    let Some(output) = fixture.probe(Some("search")).await else {
        return;
    };
    fixture.assert_no_unsafe_requests();
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url.path(), "/api/search");
}
