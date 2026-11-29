use reify_core::html::{Document, is_challenge_html};
use url::Url;

fn markdown(html: &str) -> String {
    Document::parse(
        html.as_bytes(),
        &Url::parse("https://example.test/docs/").unwrap(),
    )
    .unwrap()
    .markdown(None)
}

#[test]
fn inline_links_resolve_once_preserve_formatting_and_escape_destinations() {
    let output = markdown(
        r#"<main><p>Read <a href="page?q=(one)"><strong>the guide</strong>!</a>.</p>
        <p><a href="/next">Next</a><a href="/next">Next</a><a href="/other">Next</a></p>
        <p><a href="/empty"></a><a href="/accessible" aria-label="Accessible"></a></p>
        <a href="/escaped">[label] | name</a></main>"#,
    );
    assert!(
        output.contains("Read [**the guide**!](https://example.test/docs/page?q=%28one%29)."),
        "{output}"
    );
    assert_eq!(
        output.matches("[Next](https://example.test/next)").count(),
        1
    );
    assert!(output.contains("[Next](https://example.test/other)"));
    assert!(output.contains("[Accessible](https://example.test/accessible)"));
    assert!(!output.contains("/empty"));
    assert!(output.contains(r"[\[label\] \| name](https://example.test/escaped)"));
}

#[test]
fn unsafe_links_cannot_become_markdown_destinations() {
    let output = markdown(
        r#"<main><p><a href="JaVaScRiPt:alert(1)">JS</a>
        <a href="data:text/html,test">Data</a><a href="vbscript:test">VB</a>
        <a href="https://user:password@evil.test">Credentials</a><a href="">Empty</a></p>
        <a href="/safe"><span hidden>Hidden</span>Visible</a>
        <p>[untrusted](javascript:alert(1))</p></main>"#,
    );
    assert!(output.contains("JS Data VB Credentials Empty"), "{output}");
    assert!(!output.contains("[JS]("));
    assert!(
        output.contains(r"\[untrusted\](javascript:alert(1))"),
        "{output}"
    );
    assert!(!output.contains("](data:"));
    assert!(!output.contains("evil.test"));
    assert!(!output.contains("Hidden"));
    assert!(output.contains("[Visible](https://example.test/safe)"));
}

#[test]
fn body_fallback_keeps_sibling_articles_forms_and_asides() {
    let output = markdown(
        r#"<header><h1>Site banner</h1></header><nav>Menu</nav>
        <form><input name=q value="private"><aside role="complementary">
        <article><header><h2>First result</h2></header><p>First summary.</p></article>
        <article><h2>Second result</h2><p>Second summary.</p></article>
        </aside><button>Submit</button></form><footer>Legal</footer>"#,
    );
    for text in [
        "First result",
        "First summary.",
        "Second result",
        "Second summary.",
    ] {
        assert!(output.contains(text), "missing {text} in {output}");
    }
    for text in ["Site banner", "Menu", "private", "Submit", "Legal"] {
        assert!(!output.contains(text), "unexpected {text} in {output}");
    }
    assert_eq!(output.matches("First summary.").count(), 1);
}

#[test]
fn catalogs_without_articles_survive_form_and_aside_wrappers() {
    for wrapper in ["form", "aside", "section role='complementary'"] {
        let end = wrapper.split_whitespace().next().unwrap();
        let output = markdown(&format!(
            "<{wrapper}><h1>Catalog</h1><p>Result one</p><p>Result two</p></{end}>"
        ));
        assert!(
            output.contains("Result one") && output.contains("Result two"),
            "{output}"
        );
    }
    assert!(
        markdown("<header id='intro'><h1>Anchored introduction</h1></header><p>Body</p>")
            .contains("Anchored introduction")
    );
}

#[test]
fn main_and_single_article_precedence_and_sections_remain_intact() {
    assert_eq!(
        markdown("<p>Outside</p><article><p>Article</p></article>"),
        "Article"
    );
    assert_eq!(
        markdown("<article><p>Other</p></article><main><p>Main</p></main>"),
        "Main"
    );
    assert_eq!(
        markdown("<nav><article>Menu article</article></nav><p>Body</p>"),
        "Body"
    );
    let document = Document::parse(
        b"<article><h2 id=first>First</h2><p>Alpha</p></article><article><h2>Second</h2><p>Beta</p></article>",
        &Url::parse("https://example.test").unwrap(),
    ).unwrap();
    assert_eq!(document.markdown(Some("first")), "## First\n\nAlpha");
    assert!(document.markdown(Some("missing")).is_empty());
}

#[test]
fn gfm_tables_separate_headers_and_preserve_multiblock_cells() {
    let output = markdown(
        r#"<main><table><thead><tr><th>Name</th><th><p>Value</p></th></tr></thead>
        <tbody><tr><td><p>First</p><p>Second</p></td><td><strong>Ready</strong><br>Now | later</td></tr>
        <tr><th>Row header</th><td>Last</td></tr></tbody></table>
        <table><tr><th>Other</th></tr><tr><td>Separate</td></tr></table></main>"#,
    );
    assert!(
        output.contains(
            "| Name | Value |\n| --- | --- |\n| First Second | **Ready** Now \\| later |"
        ),
        "{output}"
    );
    assert_eq!(output.matches("| --- | --- |").count(), 1);
    assert!(output.contains("| Other |\n| --- |\n| Separate |"));
}

#[test]
fn inline_formatting_handles_whitespace_nesting_empty_nodes_and_rules() {
    let output = markdown(
        "<main><p>A <strong> bold <em>and italic </em></strong> word <del> old </del>.</p><p><strong> </strong><em hidden>secret</em>Text</p><hr><p>After</p></main>",
    );
    assert!(
        output.contains("A **bold *and italic*** word ~~old~~."),
        "{output}"
    );
    assert!(output.contains("\n\nText\n\n---\n\nAfter"), "{output}");
    assert!(!output.contains("secret"));
}

#[test]
fn fenced_code_retains_language_indentation_blank_lines_and_embedded_ticks() {
    let output = markdown(
        "<main><pre><code class='highlight language-rust'>fn main() {\n\n    // ```\n}</code></pre></main>",
    );
    assert_eq!(output, "````rust\nfn main() {\n\n    // ```\n}\n````");
    assert_eq!(
        markdown("<pre><code class='language-'>plain</code></pre>"),
        "```\nplain\n```"
    );
}

#[test]
fn css_hidden_bounds_are_consistent_across_text_links_and_contacts() {
    let output = markdown(
        r#"<main><p style="position:absolute;left:-1000px">Boundary hidden</p>
        <p style="position:absolute;left:-999px">Still visible</p>
        <p style="position:fixed;width:1px;height:0;overflow:hidden">Tiny hidden</p>
        <p style="opacity:-0.1">Clamped hidden</p><p style="opacity:0.01">Faint visible</p>
        <p style="position:absolute;left:-infpx">Invalid visible</p>
        <p style="clip-path:circle(0px at 50% 50%)">Circle hidden</p>
        <p style="clip-path:circle(0pxjunk)">Invalid circle visible</p></main>"#,
    );
    for hidden in [
        "Boundary hidden",
        "Tiny hidden",
        "Clamped hidden",
        "Circle hidden",
    ] {
        assert!(!output.contains(hidden), "{output}");
    }
    for visible in [
        "Still visible",
        "Faint visible",
        "Invalid visible",
        "Invalid circle visible",
    ] {
        assert!(output.contains(visible), "{output}");
    }
}

#[test]
fn challenge_classification_requires_correlated_shell_signals() {
    for (status, html) in [
        (
            200,
            "<title>Just a moment...</title><script src='/cdn-cgi/challenge-platform/a.js'></script><h1>Checking your browser</h1>",
        ),
        (
            403,
            "<title>Attention Required! | Cloudflare</title><script>window._cf_chl_opt={};</script><p>Enable JavaScript and cookies</p>",
        ),
        (
            200,
            "<h1>Client Challenge</h1><p>Please enable JavaScript</p><script src='/_fs-ch-123/script.js'></script>",
        ),
        (
            403,
            "<h1>Access denied</h1><p>Enable JavaScript to continue</p><script src='/check.js'></script>",
        ),
        (
            429,
            "<h1>Too many requests</h1><p>Verify you are human</p><iframe src='https://captcha.example/challenge'></iframe>",
        ),
        (401, "<h1>Sign in</h1><form><input type=password></form>"),
    ] {
        assert!(is_challenge_html(status, html), "{status}: {html}");
    }
    for (status, html) in [
        (
            200,
            "<article><h1>Cloudflare and CAPTCHA</h1><p>Cloudflare uses CAPTCHA to prevent bots.</p></article>",
        ),
        (
            403,
            "<article><h1>Cloudflare and CAPTCHA</h1><p>Cloudflare uses CAPTCHA to prevent bots.</p></article>",
        ),
        (
            200,
            "<title>Just a moment...</title><article>Discussing /cdn-cgi/challenge-platform/ and CAPTCHA.</article>",
        ),
        (
            200,
            "<h1>Contact us</h1><script src='https://captcha.example/widget.js'></script><p>Send a message.</p>",
        ),
        (
            403,
            "<h1>Access denied</h1><p>This resource is private.</p>",
        ),
        (429, "<h1>Too many requests</h1><p>Retry later.</p>"),
        (
            200,
            "<article><h1>Normal article</h1><pre>&lt;h1&gt;Just a moment&lt;/h1&gt;</pre><script>const text='Cloudflare CAPTCHA';</script></article>",
        ),
    ] {
        assert!(!is_challenge_html(status, html), "{status}: {html}");
    }
    let article = format!(
        "<h1>Checking your browser</h1><article>{}</article><script src='/cdn-cgi/challenge-platform/a.js'></script>",
        "Article prose. ".repeat(150)
    );
    assert!(!is_challenge_html(200, &article));
}

#[test]
fn dynamically_loaded_fastly_challenge_requires_both_prompt_and_script_reference() {
    let script = "<script>loadScript('/_fs-ch-1T1wmsGaOgGaSxcX/errors.js').then(() => { const script = document.createElement('script'); script.src = '/_fs-ch-1T1wmsGaOgGaSxcX/script.js?reload=true'; document.body.appendChild(script); });</script>";
    let shell = format!(
        "<title>Client Challenge</title><div id='loading-error'>A required part of this site could not load.</div>{script}"
    );
    assert!(is_challenge_html(200, &shell));
    assert!(!is_challenge_html(200, script));
    assert!(!is_challenge_html(
        200,
        "<title>Client Challenge</title><article>How browser verification works.</article>"
    ));
}

#[test]
fn contact_schemes_reject_hierarchical_userinfo_in_both_document_views() {
    let html = r#"<main><a href="mailto://user:password@example.test/">Email</a><a href="tel://user:password@example.test/">Phone</a></main>"#;
    let document = Document::parse(
        html.as_bytes(),
        &Url::parse("https://example.test").unwrap(),
    )
    .unwrap();
    assert_eq!(document.markdown(None), "Email Phone");
    assert!(document.links().is_empty());
}

#[test]
fn code_pipes_in_cells_and_links_do_not_create_table_columns_or_leak_hidden_text() {
    let output = markdown(
        r#"<table><tr><th>Code</th><th>Link</th></tr><tr><td><code>a|b<span hidden>secret</span></code></td><td><a href="/code"><code>c|d</code></a></td></tr></table>"#,
    );
    assert!(
        output.contains("| `a\\|b` | [`c\\|d`](https://example.test/code) |"),
        "{output}"
    );
    assert!(!output.contains("secret"));
    assert_eq!(
        markdown("<pre class='language-rust'><code>a<span hidden>secret</span>b</code></pre>"),
        "```rust\nab\n```"
    );
}

#[test]
fn repeated_links_in_separate_blocks_are_preserved() {
    let output = markdown("<p><a href='/item'>Item</a></p><p><a href='/item'>Item</a></p>");
    assert_eq!(
        output.matches("[Item](https://example.test/item)").count(),
        2
    );
}

#[test]
fn captcha_tutorial_with_embedded_demo_is_not_a_challenge_shell() {
    let html = "<article><h1>Cloudflare CAPTCHA guide</h1><h2>Verify you are human</h2><p>Explanation of a CAPTCHA widget.</p></article><script src='https://captcha.example/widget.js'></script>";
    assert!(!is_challenge_html(200, html));
    assert!(!is_challenge_html(403, html));
    assert!(!is_challenge_html(
        200,
        "<title>Verify you are human</title><article><h1>Verify you are human</h1><p>CAPTCHA guide.</p></article><script src='https://captcha.example/widget.js'></script>"
    ));
}

#[test]
fn blocked_articles_with_challenge_titles_and_captcha_demos_are_still_articles() {
    for title in [
        "Verify you are human",
        "Verify you are human: Cloudflare CAPTCHA guide",
    ] {
        let html = format!(
            "<title>{title}</title><article><h1>Cloudflare CAPTCHA guide</h1><p>Explanation of CAPTCHA.</p></article><script src='https://captcha.example/widget.js'></script>"
        );
        for status in [200, 401, 403, 429] {
            assert!(!is_challenge_html(status, &html), "{status}: {title}");
        }
    }
}
