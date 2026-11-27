//! Deterministic adversarial corpora for the public extraction/wire boundaries.
use http::HeaderMap;
use reify_core::{html::Document, mcp::*};
use serde_json::{Value, json};
use url::Url;

#[test]
fn every_byte_and_unicode_name_roundtrips_without_header_injection() {
    let mut names = vec![
        String::new(),
        "=?base64??=".into(),
        "=?base64?%%%?=".into(),
        "\r\nMcp-Method: tools/call".into(),
        " tab\tand\0null ".into(),
        "世界🦀\u{202e}\u{ffff}".repeat(512),
    ];
    for byte in 0..=u8::MAX {
        names.push(format!("prefix{}suffix", char::from(byte)));
        names.push(char::from(byte).to_string());
    }
    for name in names {
        let encoded = encode_header_value(&name).unwrap();
        assert!(
            encoded
                .as_bytes()
                .iter()
                .all(|b| *b == b'\t' || (32..=126).contains(b))
        );
        assert_eq!(
            decode_header_value(encoded.to_str().unwrap()).unwrap(),
            name
        );
        let mut headers = HeaderMap::new();
        headers.insert(MCP_NAME, encoded);
        headers.insert(MCP_METHOD, "tools/call".parse().unwrap());
        headers.insert(MCP_PROTOCOL_VERSION, PROTOCOL_VERSION.parse().unwrap());
        let request = McpRequest::new(
            1_i64.into(),
            "tools/call",
            Some(json!({
                "name":name,"_meta":{"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION}
            })),
        )
        .unwrap();
        McpHeaders::parse(&headers)
            .unwrap()
            .validate_request(&request)
            .unwrap();
    }
}

#[test]
fn infallible_request_id_values_preserve_json_types_and_numeric_precision() {
    for value in [
        json!("\0\n\"世界🦀"),
        json!(""),
        json!(i64::MIN),
        json!(i64::MAX),
        json!(u64::MAX),
        json!(0),
        json!(-0.0),
        json!(1.25),
        json!(1.0e308),
    ] {
        let id: RequestId = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(Value::from(&id), value);
        assert_eq!(Value::from(&id), serde_json::to_value(&id).unwrap());
    }
}

#[test]
fn malformed_html_bytes_and_tags_keep_extraction_bounded() {
    let url = Url::parse("https://example.test/docs/").unwrap();
    let tokens: &[&[u8]] = &[
        b"<main>",
        b"</main>",
        b"<div><div>",
        b"</p></a></div>",
        b"<h1 id=x>Title</h1>",
        b"<p hidden>hidden</p>",
        b"\0\xff\xfe",
        b"<a href='/docs/page'>Visible</a>",
        b"<a href='javascript:alert(1)'>JS</a>",
        b"<a href='https://user:pass@evil.test/'>Credentials</a>",
        b"<a href='mailto:a%40example.test,b%40example.test'>Mail</a>",
        b"<a href='tel:+1-415-555-0123'>Phone</a>",
        b"<a href='/cdn-cgi/l/email-protection#z0ff'>Bad encoding</a>",
        b"<base href='data:text/html,ignored'>",
        b"<script>if (1 < 2) {\"</script>",
        "🦀世界é &amp; &bogus; &#x110000;".as_bytes(),
        b"<!-- unterminated",
        b"<table><tr><td><svg><template>",
        b"<a href=\"https://example.test/unterminated",
        b"<style>body{}",
    ];
    for seed in 1..=256_u64 {
        let mut state = seed;
        let mut bytes = Vec::new();
        for _ in 0..64 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            bytes.extend_from_slice(tokens[(state as usize) % tokens.len()]);
        }
        let document = Document::parse(&bytes, &url).unwrap();
        let markdown = document.markdown(None);
        assert!(
            markdown.len() <= 48_000 + "\n\n[Document truncated]".len(),
            "seed {seed}"
        );
        assert!(
            document.markdown(Some("missing section")).is_empty(),
            "seed {seed}"
        );
        let links = document.links();
        assert!(links.len() <= 512, "seed {seed}");
        for link in links {
            assert!(matches!(
                link.href.scheme(),
                "http" | "https" | "mailto" | "tel"
            ));
            assert!(link.href.username().is_empty());
            assert!(link.href.password().is_none());
        }
        let contacts = document.contact_points();
        assert!(
            contacts.emails.len() <= 128
                && contacts.phones.len() <= 128
                && contacts.social_profiles.len() <= 128
        );
    }
}

#[test]
fn multibyte_markdown_limits_and_contact_limits_survive_large_documents() {
    let url = Url::parse("https://example.test/").unwrap();
    let mut html = format!("<main><p>{}</p></main>", "🦀é世界".repeat(6000));
    for i in 0..600 {
        html.push_str(&format!(
            "<a href='/page/{i}'>Page</a><a href='mailto:a{i}@example.test'>Mail</a>"
        ));
    }
    let document = Document::parse(html.as_bytes(), &url).unwrap();
    let markdown = document.markdown(None);
    assert!(markdown.ends_with("[Document truncated]"));
    assert!(markdown.len() <= 48_000 + "\n\n[Document truncated]".len());
    assert_eq!(document.links().len(), 512);
    assert_eq!(document.contact_points().emails.len(), 128);
}
