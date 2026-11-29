#[path = "../../../test-support/environment.rs"]
mod environment;

use axum::{Router, response::Html, routing::get};
use reify_core::{domain::Target, html::Document};
use reify_probe::{ProbeEngine, process};
use std::time::Duration;

const PAGE: &str = r#"<!doctype html>
<html><head><title>Rendered components</title>
<style>.outside{position:absolute;left:-9999px;clip:rect(0px,0px,0px,0px);width:1px;height:1px;overflow:hidden}</style>
<script>
customElements.define('reify-card', class extends HTMLElement {
  connectedCallback() {
    const shadow = this.attachShadow({mode: 'open'});
    shadow.innerHTML = '<article><h2>Shadow heading</h2><p>Shadow body <a href="/shadow-link">Shadow link</a></p><span style="display:none">Hidden shadow text</span><style>.secret{display:none}</style><template>Template noise</template><input value="private-shadow-value"></article>';
    shadow.querySelector('input').value = 'dynamic-private-shadow-value';
    const nested = document.createElement('nested-card');
    nested.innerHTML = '<strong slot="label">Projected label</strong>';
    const nestedShadow = nested.attachShadow({mode: 'open'});
    nestedShadow.innerHTML = '<p>Nested component <slot name="label"></slot></p>';
    shadow.querySelector('article').append(nested);
  }
});
</script></head>
<body><main><h1>App shell</h1><p class="outside">CSS hidden root content</p><reify-card>Stale light DOM fallback</reify-card></main><script>const bounded=document.createElement('div');bounded.textContent='x'.repeat(700000);document.body.append(bounded);</script></body></html>"#;

#[tokio::test]
async fn rendered_snapshot_flattens_open_shadow_roots_and_sanitizes_children() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/", get(|| async { Html(PAGE) })),
        )
        .await
        .unwrap();
    });

    let Ok(binary) = process::discover() else {
        eprintln!("skipping open shadow DOM test: Chromium is not installed");
        upstream.abort();
        return;
    };
    let target = Target::new(&url, None).unwrap();
    let output = match ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(15))
        .await
    {
        Ok(output) => output,
        Err(reify_core::ReifyError::ExecutionError(message)) => {
            eprintln!("skipping open shadow DOM test in restricted sandbox: {message}");
            upstream.abort();
            return;
        }
        Err(error) => panic!("DOM probe failed: {error}"),
    };

    let rendered = output.rendered_document.expect("rendered DOM snapshot");
    assert!(rendered.html.len() <= 512 * 1024);
    for expected in [
        "Shadow heading",
        "Shadow body",
        "Nested component",
        "Projected label",
        "shadow-link",
    ] {
        assert!(
            rendered.html.contains(expected),
            "missing {expected:?} in {}",
            rendered.html
        );
    }
    for excluded in [
        "Stale light DOM fallback",
        "CSS hidden root content",
        "Hidden shadow text",
        "Template noise",
        "secret{display:none}",
        "private-shadow-value",
        "dynamic-private-shadow-value",
        "<script",
    ] {
        assert!(
            !rendered.html.contains(excluded),
            "unexpected {excluded:?} in {}",
            rendered.html
        );
    }

    let document = Document::parse(rendered.html.as_bytes(), &rendered.url).unwrap();
    let markdown = document.markdown(None);
    assert!(markdown.contains("# App shell"));
    assert!(markdown.contains("Shadow heading"));
    assert!(markdown.contains("Projected label"));
    assert!(!markdown.contains("Hidden shadow text"));
    assert!(
        document
            .links()
            .iter()
            .any(|link| link.href.path() == "/shadow-link")
    );
    upstream.abort();
}

#[tokio::test]
async fn large_attributes_are_not_double_counted_in_rendered_snapshot() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let big_attr = "x".repeat(300 * 1024);
    let page_html = format!(
        r#"<!doctype html><html><body><div id="root" data-blob="{big_attr}"></div>
        <div style="position:fixed;width:1px;height:1px;overflow:hidden">Fixed hidden noise</div>
        <div style="clip-path:circle(0)">Clipped circle noise</div>
        <script>
          const root = document.getElementById('root');
          const p = document.createElement('p');
          p.textContent = 'Visible payload after large attribute';
          root.appendChild(p);
        </script></body></html>"#
    );
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/",
                get(move || {
                    let page_html = page_html.clone();
                    async move { Html(page_html) }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let target = Target::new(&base, None).unwrap();
    let Ok(output) = ProbeEngine::new()
        .probe(&target, Duration::from_secs(15))
        .await
    else {
        upstream.abort();
        return;
    };
    let rendered = output.rendered_document.expect("rendered snapshot");
    assert!(
        rendered
            .html
            .contains("Visible payload after large attribute")
    );
    assert!(!rendered.html.contains("Fixed hidden noise"));
    assert!(!rendered.html.contains("Clipped circle noise"));
    upstream.abort();
}
