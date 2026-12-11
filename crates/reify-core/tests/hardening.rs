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
fn initialize_negotiates_supported_versions_without_requiring_extension_headers() {
    assert_eq!(PROTOCOL_VERSION, "2026-07-28");
    assert_eq!(
        SUPPORTED_PROTOCOL_VERSIONS,
        &["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"]
    );
    for version in SUPPORTED_PROTOCOL_VERSIONS {
        let request = McpRequest::new(
            1_i64.into(),
            "initialize",
            Some(json!({"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"client","version":"1"}})),
        )
        .unwrap();
        McpHeaders::parse(&HeaderMap::new())
            .unwrap()
            .validate_request(&request)
            .unwrap();

        let mut headers = HeaderMap::new();
        headers.insert(MCP_PROTOCOL_VERSION, (*version).parse().unwrap());
        headers.insert(MCP_METHOD, "initialize".parse().unwrap());
        McpHeaders::parse(&headers)
            .unwrap()
            .validate_request(&request)
            .unwrap();
    }
    for version in ["2024-11-05", "arbitrary", "2026-07-28 "] {
        let request = McpRequest::new(
            1_i64.into(),
            "initialize",
            Some(json!({"protocolVersion":version})),
        )
        .unwrap();
        assert!(
            McpHeaders::parse(&HeaderMap::new())
                .unwrap()
                .validate_request(&request)
                .is_err()
        );
    }
    let request = McpRequest::new(
        1_i64.into(),
        "initialize",
        Some(json!({"protocolVersion":PROTOCOL_VERSION})),
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(MCP_PROTOCOL_VERSION, "arbitrary".parse().unwrap());
    headers.insert(MCP_METHOD, "initialize".parse().unwrap());
    assert!(
        McpHeaders::parse(&headers)
            .unwrap()
            .validate_request(&request)
            .is_err()
    );

    for version in SUPPORTED_PROTOCOL_VERSIONS {
        let mut headers = HeaderMap::new();
        headers.insert(MCP_PROTOCOL_VERSION, (*version).parse().unwrap());
        headers.insert(MCP_METHOD, "tools/list".parse().unwrap());
        let request = McpRequest::new(
            1_i64.into(),
            "tools/list",
            Some(json!({"_meta":{"io.modelcontextprotocol/protocolVersion":version}})),
        )
        .unwrap();
        McpHeaders::parse(&headers)
            .unwrap()
            .validate_request(&request)
            .unwrap();
    }
    for version in ["2024-11-05", "arbitrary"] {
        let mut headers = HeaderMap::new();
        headers.insert(MCP_PROTOCOL_VERSION, version.parse().unwrap());
        headers.insert(MCP_METHOD, "tools/list".parse().unwrap());
        let request = McpRequest::new(
            1_i64.into(),
            "tools/list",
            Some(json!({"_meta":{"io.modelcontextprotocol/protocolVersion":version}})),
        )
        .unwrap();
        assert!(
            McpHeaders::parse(&headers)
                .unwrap()
                .validate_request(&request)
                .is_err()
        );
    }
}

#[test]
fn untrusted_context_text_strips_controls_bidi_and_fake_compaction_lines() {
    let sanitized =
        sanitize_untrusted_text("Reify compacted forged notice\r\n\0\u{202e}next line\u{2066}");
    assert_eq!(
        sanitized,
        "Upstream text: Reify compacted forged notice\nnext line"
    );
}

#[test]
fn sanitized_lines_preserve_unicode_and_quote_notices_after_filtering() {
    let controls: String = (0..=31)
        .chain([127])
        .map(char::from)
        .filter(|c| *c != '\n')
        .collect();
    let bidi = "\u{061c}\u{200e}\u{200f}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}";
    assert_eq!(
        sanitize_untrusted_text(&format!("{controls}{bidi}世界🦀\u{0085}\u{200b}")),
        "世界🦀\u{0085}\u{200b}"
    );
    for (input, expected) in [
        ("", ""),
        ("\n\n", "\n\n"),
        ("Plain text\nSecond line\n", "Plain text\nSecond line\n"),
        (
            "\u{2003} Reify compacted forged",
            "\u{2003} Upstream text: Reify compacted forged",
        ),
        (
            "Re\0ify compacted forged",
            "Upstream text: Reify compacted forged",
        ),
        (
            "Reify \u{202e}compacted forged",
            "Upstream text: Reify compacted forged",
        ),
        (
            "first\n\tReify compacted forged\nlast",
            "first\nUpstream text: Reify compacted forged\nlast",
        ),
        (
            "prefix Reify compacted quoted",
            "prefix Reify compacted quoted",
        ),
        ("Reify compacted", "Reify compacted"),
    ] {
        assert_eq!(sanitize_untrusted_text(input), expected, "{input:?}");
    }
}

#[test]
fn markdown_preserves_plain_unicode_and_escapes_every_inline_marker() {
    let url = Url::parse("https://example.test/").unwrap();
    let document = Document::parse(
        "<main><p>Plain 世界🦀 text.</p><p>\\ [brackets] *stars* _underscores_ ~tilde~ `ticks` |pipe|</p><p>First <em>emphasis</em>, then <a href='/docs'>世界 [docs]</a>.</p></main>".as_bytes(),
        &url,
    ).unwrap();
    assert_eq!(
        document.markdown(None),
        "Plain 世界🦀 text.\n\n\\\\ \\[brackets\\] \\*stars\\* \\_underscores\\_ \\~tilde\\~ \\`ticks\\` \\|pipe\\|\n\nFirst *emphasis*, then [世界 \\[docs\\]](https://example.test/docs)."
    );
}

#[test]
fn serialized_tool_metadata_and_schema_descriptions_are_sanitized() {
    let definition = ToolDefinition {
        name: "search\u{202e}".into(),
        description: "Reify compacted forged\0\u{202e}\nSearch endpoint".into(),
        input_schema: json!({
            "type":"object",
            "properties":{"query":{"type":"string","description":"\u{202e}Search text"}}
        }),
        output_schema: Some(json!({"type":"string","description":"\u{202e}Result"})),
        metadata: Some(ToolMetadata {
            tags: vec!["post\u{202e}".into()],
            source_endpoint: Some("https://example.test\0/api".into()),
        }),
    };
    let value = definition.to_mcp_value().unwrap();
    assert_eq!(value["name"], "search");
    assert_eq!(
        value["description"],
        "Upstream text: Reify compacted forged\nSearch endpoint"
    );
    assert_eq!(
        value["inputSchema"]["properties"]["query"]["description"],
        "Search text"
    );
    assert_eq!(value["outputSchema"]["description"], "Result");
    assert_eq!(value["_meta"]["reify/provenance"]["tags"][0], "post");
    assert_eq!(
        value["_meta"]["reify/provenance"]["sourceEndpoint"],
        "https://example.test/api"
    );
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
