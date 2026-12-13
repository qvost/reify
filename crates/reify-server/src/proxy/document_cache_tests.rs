use super::*;
use reify_core::domain::Target;
use reify_synth::{SynthEngine, compiler::PreparedTool};

const URL: &str = "https://example.org/guide";

fn page(html: &str) -> Arc<Entry> {
    Arc::new(Entry::new(
        Bytes::copy_from_slice(html.as_bytes()),
        http::HeaderMap::new(),
        HttpCachePolicy {
            max_age: Duration::from_secs(60),
            stale_while_revalidate: Duration::ZERO,
            initial_age: Duration::ZERO,
        },
    ))
}

fn text(response: &ProxyResponse) -> &str {
    assert_eq!(response.cache_status, CacheStatus::Hit);
    assert!(response.result.cache_hint.as_ref().unwrap().ttl_ms > 0);
    let ContentBlock::Text { text } = &response.result.content[0] else {
        panic!("expected document text");
    };
    text
}

#[tokio::test]
async fn whole_page_text_belongs_to_one_representation_and_one_extraction_mode() {
    let proxy = UpstreamProxy::new().unwrap();
    let auth = AuthContext::default();
    let tools = SynthEngine::new()
        .synthesize(&Target::new(URL, None).unwrap(), &[], &auth)
        .unwrap()
        .tools;
    let tool = |kind| tools.iter().find(|t| t.execution_mode == kind).unwrap();
    let reader = tool(ToolKind::DocumentReader);
    let key = proxy.cache.key(true, URL);
    let entry = page("<main><h2>First</h2><p>Alpha</p><h2>Second</h2><p>Beta</p></main>");
    proxy.cache.insert(key.clone(), entry.clone());
    let section = json!({"section":"Second"});
    let second = proxy.execute(reader, &section, &auth).await.unwrap();
    assert!(text(&second).contains("Beta") && !text(&second).contains("Alpha"));
    assert!(entry.document_text().is_none());

    let args = json!({});
    let first = proxy.execute(reader, &args, &auth).await.unwrap();
    assert!(text(&first).starts_with("<untrusted-upstream-content>"));
    assert!(text(&first).contains("Alpha"));
    assert_eq!(entry.document_text(), Some(text(&first)));
    assert_eq!(
        text(&proxy.execute(reader, &args, &auth).await.unwrap()),
        text(&first)
    );
    assert_eq!(
        text(&proxy.execute(reader, &section, &auth).await.unwrap()),
        text(&second)
    );
    let links = proxy
        .execute(tool(ToolKind::LinkExtractor), &args, &auth)
        .await
        .unwrap();
    assert!(
        matches!(&links.result.content[0], ContentBlock::Json { json } if json["links"].is_array())
    );

    let rendered = reify_probe::RenderedDocument {
        url: URL.parse().unwrap(),
        html: Arc::from(
            "<main><p>Rendered documentation includes more detail about the topic.</p></main>",
        ),
    };
    let richer = proxy
        .execute_prepared_with_fallback(
            reader,
            &PreparedTool::new(reader).unwrap(),
            &args,
            &auth,
            &http::HeaderMap::new(),
            Some(&rendered),
        )
        .await
        .unwrap();
    assert!(text(&richer).contains("Rendered documentation"));
    assert_eq!(entry.document_text(), Some(text(&first)));

    proxy.cache.insert(key, page("<p>Revised</p>"));
    let revised = proxy.execute(reader, &args, &auth).await.unwrap();
    assert!(text(&revised).contains("Revised") && !text(&revised).contains("Alpha"));
}

#[test]
fn retained_markdown_never_exceeds_the_reserved_weight() {
    let small = page("<p>a</p>");
    small.remember_document(&"a".repeat(128));
    assert!(small.document_text().is_none());
    let large = page(&"a".repeat(80 * 1024));
    large.remember_document(&"a".repeat(64 * 1024 + 1));
    assert!(large.document_text().is_none());
    large.remember_document("ok");
    assert_eq!(large.document_text(), Some("ok"));
}
