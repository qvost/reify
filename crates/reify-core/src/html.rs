//! Semantic extraction from HTML without executing scripts.
use crate::ReifyError;
use ego_tree::{NodeRef, iter::Edge};
use percent_encoding::percent_decode_str;
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use serde::Serialize;
use std::{borrow::Cow, collections::HashSet, fmt::Write, sync::LazyLock};
use url::Url;

const MARKDOWN_LIMIT: usize = 48_000;
const LINK_LIMIT: usize = 512;
const CONTACT_LIMIT: usize = 128;

// Cache initialization failures as well as successes. A document is published
// only with a complete, usable rule set; extraction never silently loses data.
static RULES: LazyLock<Result<Rules, String>> = LazyLock::new(Rules::compile);
struct Rules {
    anchors: Selector,
    base: Selector,
    body: Selector,
    main: Selector,
    article: Selector,
    search_results: Selector,
    search_summary: Selector,
    email: Regex,
    phone: Regex,
    punctuation: Regex,
}
impl Rules {
    fn compile() -> Result<Self, String> {
        let selector = |css| {
            Selector::parse(css).map_err(|error| format!("HTML extraction selector: {error}"))
        };
        let pattern = |source| {
            Regex::new(source).map_err(|error| format!("HTML extraction pattern: {error}"))
        };
        Ok(Self {
            anchors: selector("a[href]")?,
            base: selector("base[href]")?,
            body: selector("body")?,
            main: selector("main, [role='main']")?,
            article: selector("article")?,
            search_results: selector("#search-results")?,
            search_summary: selector(".search-summary")?,
            email: pattern(r"^[^\s@<>]+@[^\s@<>.]+(?:\.[^\s@<>.]+)+$")?,
            phone: pattern(r"(?:\+?[0-9]|\([0-9])[0-9(). \-]{5,24}[0-9]")?,
            punctuation: pattern(r"\s+([,.!?;:])")?,
        })
    }
}

/// Identify thin anti-bot or authentication interstitials using corroborating signals.
/// Provider names or CAPTCHA mentions in ordinary prose are not sufficient evidence.
/// A blocked status alone is also insufficient; the page must contain a matching
/// challenge prompt and active challenge markup, or a blocked authentication form.
pub fn is_challenge_html(status: u16, html: &str) -> bool {
    let document = Html::parse_document(html);
    let root = document.root_element();
    let visible = normalize(&anchor_text(root)).to_ascii_lowercase();
    if visible.split_whitespace().take(201).count() > 200 {
        return false;
    }
    let mut prompt = false;
    let mut challenge = false;
    let mut captcha = false;
    let mut script = false;
    let mut password = false;
    let mut article_content = false;
    for element in root.descendants().filter_map(ElementRef::wrap) {
        match element.value().name() {
            "title" | "h1"
                if !element.ancestors().any(|node| {
                    hidden_node(node)
                        || ElementRef::wrap(node)
                            .is_some_and(|ancestor| ancestor.value().name() == "article")
                }) =>
            {
                let heading = normalize(&anchor_text(element)).to_ascii_lowercase();
                prompt |= [
                    "just a moment",
                    "attention required",
                    "checking your browser",
                    "one moment",
                    "please wait",
                    "verify your browser",
                    "human verification",
                    "verify you are human",
                    "verify that you are human",
                    "verify you are a human",
                    "security check",
                    "client challenge",
                    "access denied",
                    "authentication required",
                    "sign in",
                    "log in",
                    "too many requests",
                    "pardon our interruption",
                    "robot or human",
                ]
                .iter()
                .any(|text| heading.starts_with(text));
            }
            "article" if !hidden(element) && !element.ancestors().any(hidden_node) => {
                article_content |= has_visible_text(element);
            }
            "script" => {
                script = true;
                let source = element.attr("src").unwrap_or("").to_ascii_lowercase();
                let inline = element.text().collect::<String>().to_ascii_lowercase();
                challenge |= [
                    "/cdn-cgi/challenge-platform/",
                    "/_fs-ch-",
                    "waf-challenge",
                    "challenge.js",
                ]
                .iter()
                .any(|signal| source.contains(signal) || inline.contains(signal))
                    || inline.contains("_cf_chl_opt")
                    || (inline.contains("fastly") && inline.contains("challenge"))
                    || (source.contains("fastly") && source.contains("challenge"));
                captcha |=
                    source.contains("captcha") || source.contains("challenges.cloudflare.com");
            }
            "input" => {
                password |= element
                    .attr("type")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("password"))
            }
            "iframe" => {
                captcha |= element.attr("src").is_some_and(|source| {
                    let source = source.to_ascii_lowercase();
                    source.contains("captcha") || source.contains("challenges.cloudflare.com")
                })
            }
            _ => {}
        }
    }
    let javascript_gate = [
        "enable javascript",
        "javascript is required",
        "javascript and cookies",
        "checking your browser",
        "verify you are human",
    ]
    .iter()
    .any(|signal| visible.contains(signal));
    let blocked = matches!(status, 401 | 403 | 429);
    (prompt && challenge)
        || (blocked
            && !article_content
            && prompt
            && (password || ((script || captcha) && javascript_gate)))
}

/// An HTTP(S) link resolved against the document's base URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    /// Visible anchor text or its accessible label.
    pub title: String,
    /// Absolute destination, including any fragment.
    pub href: Url,
}

/// Contact details found in the document, in discovery order within each field.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ContactPoints {
    /// Email addresses explicitly linked with `mailto:`.
    pub emails: Vec<String>,
    /// Phone numbers explicitly linked or shown in visible text.
    pub phones: Vec<String>,
    /// Linked social profiles on recognized providers.
    pub social_profiles: Vec<Url>,
}

/// A parsed document with separate views for reading, discovery, and contacts.
pub struct Document {
    html: Html,
    base: Url,
    rules: &'static Rules,
}

impl Document {
    /// Parse HTML bytes and use the page URL to resolve relative links.
    /// Rule initialization failures are returned before parsing the document.
    pub fn parse(bytes: &[u8], url: &Url) -> Result<Self, ReifyError> {
        let rules = RULES
            .as_ref()
            .map_err(|message| ReifyError::ExecutionError(message.clone()))?;
        let html = Html::parse_document(&String::from_utf8_lossy(bytes));
        let base = html
            .select(&rules.base)
            .next()
            .and_then(|element| url.join(element.attr("href")?).ok())
            .filter(is_http_link)
            .unwrap_or_else(|| url.clone());
        Ok(Self { html, base, rules })
    }

    /// Render visible prose. A section matches a heading's text or ID without
    /// regard to case and ends at the next heading of equal or higher rank.
    pub fn markdown(&self, section: Option<&str>) -> String {
        let visible_root = |el: ElementRef<'_>| !hidden(el) && !el.ancestors().any(hidden_node);
        let main = self
            .html
            .select(&self.rules.main)
            .find(|el| visible_root(*el));
        let mut articles = self.html.select(&self.rules.article).filter(|el| {
            visible_root(*el)
                && !el
                    .ancestors()
                    .filter_map(ElementRef::wrap)
                    .any(|ancestor| ancestor.value().name() == "article" || boilerplate(ancestor))
        });
        let first_article = articles.next();
        let article = first_article.filter(|_| articles.next().is_none());
        let root = main
            .or(article)
            .or_else(|| self.html.select(&self.rules.body).next());
        let Some(body) = root else {
            return String::new();
        };
        let body_fallback = body.value().name() == "body";
        let section = section.map(normalize).filter(|s| !s.is_empty());
        let mut started = section.is_none();
        let mut section_level = None;
        let mut out = Markdown::default();
        let mut skipped = 0;
        for edge in body.traverse() {
            let (node, opening) = match edge {
                Edge::Open(node) => (node, true),
                Edge::Close(node) => (node, false),
            };
            if skipped > 0 {
                if opening {
                    skipped += 1;
                } else {
                    skipped -= 1;
                }
                continue;
            }
            match ElementRef::wrap(node) {
                Some(element) => {
                    let name = element.value().name();
                    if opening {
                        if hidden(element)
                            || boilerplate(element)
                            || (body_fallback && unanchored_banner(element))
                        {
                            skipped = 1;
                            continue;
                        }
                        if let Some(level) = heading_level(name) {
                            if section_level.is_some_and(|start| level <= start) {
                                break;
                            }
                            if !started {
                                let heading = normalize(&anchor_text(element));
                                if section.as_ref().is_some_and(|section| {
                                    same_heading(section, &heading)
                                        || element
                                            .attr("id")
                                            .is_some_and(|id| same_heading(section, id))
                                }) {
                                    started = true;
                                    section_level = Some(level);
                                }
                            }
                        }
                    }
                    if started && out.element(element, opening, &self.base) {
                        skipped = 1;
                    }
                }
                None if started && opening => {
                    if let Node::Text(text) = node.value() {
                        out.text(text);
                    }
                }
                _ => {}
            }
            if out.text.len() > MARKDOWN_LIMIT {
                let end = out.text.floor_char_boundary(MARKDOWN_LIMIT);
                out.text.truncate(end);
                out.text.push_str("\n\n[Document truncated]");
                break;
            }
        }
        out.text.trim_end().to_owned()
    }

    /// Detect explicit pending state in a visible search result container.
    pub fn search_pending(&self) -> bool {
        let visible = |element: ElementRef<'_>| {
            !hidden(element)
                && !element.ancestors().any(|node| {
                    hidden_node(node) || ElementRef::wrap(node).is_some_and(boilerplate)
                })
        };
        self.html.select(&self.rules.search_results).any(|results| {
            visible(results)
                && (results
                    .attr("aria-busy")
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
                    || results
                        .select(&self.rules.search_summary)
                        .any(|summary| visible(summary) && !has_visible_text(summary)))
        })
    }

    /// Discover unique HTTP(S) destinations, including navigation and footer links.
    pub fn links(&self) -> Vec<Link> {
        let mut seen = HashSet::new();
        self.anchors()
            .filter_map(|(anchor, href)| {
                if !seen.insert(href.clone()) {
                    return None;
                }
                let title = self
                    .rules
                    .punctuation
                    .replace_all(&normalize(&anchor_text(anchor)), "$1")
                    .into_owned();
                let title = if title.is_empty() {
                    normalize(
                        anchor
                            .attr("aria-label")
                            .or_else(|| anchor.attr("title"))
                            .unwrap_or(""),
                    )
                } else if href.scheme() == "mailto" && title.contains("[email") {
                    href.path().into()
                } else {
                    title
                };
                Some(Link { title, href })
            })
            .take(LINK_LIMIT)
            .collect()
    }

    /// Extract linked contact details and phone numbers presented in visible text.
    pub fn contact_points(&self) -> ContactPoints {
        let mut contacts = ContactPoints::default();
        let (mut emails, mut phones, mut socials) =
            (HashSet::new(), HashSet::new(), HashSet::new());
        for (_, href) in self.anchors() {
            match href.scheme() {
                "mailto" if contacts.emails.len() < CONTACT_LIMIT => {
                    for address in percent_decode_str(href.path())
                        .decode_utf8_lossy()
                        .split(',')
                    {
                        let address = address.trim();
                        add_email(
                            address,
                            &self.rules.email,
                            &mut emails,
                            &mut contacts.emails,
                        );
                    }
                }
                "tel" => add_phone(
                    &percent_decode_str(href.path()).decode_utf8_lossy(),
                    &mut phones,
                    &mut contacts.phones,
                ),
                _ if contacts.social_profiles.len() < CONTACT_LIMIT && is_social_profile(&href) => {
                    let mut href = href;
                    href.set_query(None);
                    href.set_fragment(None);
                    if socials.insert(href.clone()) {
                        contacts.social_profiles.push(href);
                    }
                }
                _ => {}
            }
        }
        if contacts.phones.len() < CONTACT_LIMIT {
            let text = self.contact_text();
            for found in self.rules.phone.find_iter(&text) {
                let before = text[..found.start()].chars().next_back();
                let after = text[found.end()..].chars().next();
                if ![before, after]
                    .into_iter()
                    .flatten()
                    .any(char::is_alphanumeric)
                    && (found.as_str().starts_with('+')
                        || found.as_str().matches([' ', '-', '.', '(', ')']).count() >= 2)
                {
                    add_phone(found.as_str(), &mut phones, &mut contacts.phones);
                }
            }
        }
        contacts
    }

    fn contact_text(&self) -> String {
        let Some(body) = self.html.select(&self.rules.body).next() else {
            return String::new();
        };
        let mut text = String::new();
        let mut skipped = 0;
        for edge in body.traverse() {
            let (node, opening) = match edge {
                Edge::Open(node) => (node, true),
                Edge::Close(node) => (node, false),
            };
            if skipped > 0 {
                if opening {
                    skipped += 1;
                } else {
                    skipped -= 1;
                }
                continue;
            }
            if opening && ElementRef::wrap(node).is_some_and(hidden) {
                skipped = 1;
            } else if opening && let Node::Text(value) = node.value() {
                text.push_str(value);
                text.push(' ');
            }
        }
        text
    }

    fn anchors(&self) -> impl Iterator<Item = (ElementRef<'_>, Url)> {
        self.html.select(&self.rules.anchors).filter_map(|anchor| {
            let href = anchor.attr("href")?.trim();
            if href.is_empty()
                || hidden(anchor)
                || anchor.ancestors().any(hidden_node)
                || anchor.attr("class").is_some_and(|classes| {
                    classes
                        .split_ascii_whitespace()
                        .any(|class| matches!(class, "skip-link" | "skip-to-content"))
                })
            {
                return None;
            }
            let href = self.base.join(href).ok()?;
            if !is_safe_link(&href) {
                return None;
            }
            let href = cloudflare_email(&href, &self.rules.email)
                .and_then(|email| Url::parse(&format!("mailto:{email}")).ok())
                .unwrap_or(href);
            Some((anchor, href))
        })
    }
}

fn add_email(address: &str, pattern: &Regex, seen: &mut HashSet<String>, emails: &mut Vec<String>) {
    let address = address.trim();
    if emails.len() < CONTACT_LIMIT
        && pattern.is_match(address)
        && seen.insert(address.to_ascii_lowercase())
    {
        emails.push(address.into());
    }
}

fn cloudflare_email(url: &Url, pattern: &Regex) -> Option<String> {
    if !url.path().starts_with("/cdn-cgi/l/email-protection") {
        return None;
    }
    let bytes = url.fragment()?.as_bytes();
    if bytes.len() < 4 || bytes.len() % 2 != 0 || bytes.len() > 514 {
        return None;
    }
    let decode = |pair: &[u8]| {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        Some((digit(pair[0])? << 4) | digit(pair[1])?)
    };
    let key = decode(&bytes[..2])?;
    let decoded = bytes[2..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| decode(pair).map(|byte| byte ^ key))
        .collect::<Option<Vec<_>>>()?;
    let email = String::from_utf8(decoded).ok()?;
    pattern.is_match(&email).then_some(email)
}

fn anchor_text(anchor: ElementRef<'_>) -> String {
    let mut text = String::new();
    let mut skipped = 0;
    for edge in anchor.traverse() {
        let (node, opening) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        if skipped > 0 {
            if opening {
                skipped += 1;
            } else {
                skipped -= 1;
            }
            continue;
        }
        if opening {
            match node.value() {
                Node::Element(_) => {
                    if let Some(element) = ElementRef::wrap(node) {
                        if hidden(element) || boilerplate(element) {
                            skipped = 1;
                        } else if element.value().name() == "br" || is_block(element.value().name())
                        {
                            text.push(' ');
                        } else if element.value().name() == "img"
                            && let Some(alt) = element.attr("alt")
                        {
                            text.push_str(alt);
                            text.push(' ');
                        }
                    }
                }
                Node::Text(value) => {
                    text.push_str(value);
                }
                _ => {}
            }
        }
    }
    text
}

fn hidden_node(node: NodeRef<'_, Node>) -> bool {
    ElementRef::wrap(node).is_some_and(hidden)
}

fn hidden(el: ElementRef<'_>) -> bool {
    matches!(
        el.value().name(),
        "script" | "style" | "noscript" | "template" | "svg" | "dialog"
    ) || el.attr("hidden").is_some()
        || el
            .attr("aria-hidden")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
        || el
            .attr("aria-modal")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
        || el
            .attr("role")
            .is_some_and(|role| matches!(role, "dialog" | "alertdialog"))
        || el.attr("style").is_some_and(inline_hidden)
        || [el.attr("id"), el.attr("class")]
            .into_iter()
            .flatten()
            .flat_map(str::split_ascii_whitespace)
            .any(|name| {
                let name = name.to_ascii_lowercase();
                let normalized = name.replace('_', "-");
                is_visually_hidden_name(&normalized)
                    || normalized == "modal"
                    || normalized.starts_with("modal-")
                    || (normalized.contains("cookie")
                        && [
                            "banner", "consent", "notice", "popup", "modal", "dialog", "overlay",
                        ]
                        .iter()
                        .any(|part| normalized.contains(part)))
            })
}

fn is_visually_hidden_name(name: &str) -> bool {
    matches!(
        name,
        "sr-only"
            | "screen-reader-only"
            | "screen-reader-text"
            | "screenreader-only"
            | "visually-hidden"
            | "visuallyhidden"
            | "u-visually-hidden"
            | "u-sr-only"
    )
}

fn style_property<'a>(style: &'a str, property: &str) -> Option<&'a str> {
    let mut fallback = None;
    for declaration in style.split(';').rev() {
        let Some((name, raw)) = declaration.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case(property) {
            continue;
        }
        let (value, priority) = raw
            .split_once('!')
            .map_or((raw.trim(), ""), |(v, p)| (v.trim(), p.trim()));
        if priority.eq_ignore_ascii_case("important") {
            return Some(value);
        }
        if fallback.is_none() {
            fallback = Some(value);
        }
    }
    fallback
}

fn px_or_zero(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    if trimmed == "0" {
        return Some(0.0);
    }
    let lower = trimmed.to_ascii_lowercase();
    lower
        .strip_suffix("px")
        .and_then(|number| number.trim().parse::<f32>().ok())
        .filter(|number| number.is_finite())
}

fn inline_hidden(style: &str) -> bool {
    if ["display", "visibility", "opacity"]
        .into_iter()
        .any(|property| {
            style_property(style, property).is_some_and(|value| {
                let value = value.to_ascii_lowercase();
                match property {
                    "display" => value == "none",
                    "visibility" => matches!(value.as_str(), "hidden" | "collapse"),
                    "opacity" => value
                        .parse::<f32>()
                        .is_ok_and(|value| value.is_finite() && value <= 0.0),
                    _ => false,
                }
            })
        })
    {
        return true;
    }

    let position = style_property(style, "position")
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "absolute" | "fixed"));
    let offscreen = ["left", "top"].into_iter().any(|property| {
        style_property(style, property)
            .and_then(px_or_zero)
            .is_some_and(|value| value <= -1_000.0)
    });
    if position && offscreen {
        return true;
    }

    let clip = style_property(style, "clip").is_some_and(|value| {
        let compact: String = value
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        [
            "rect(0,0,0,0)",
            "rect(0px,0px,0px,0px)",
            "rect(0000)",
            "rect(0px0px0px0px)",
        ]
        .iter()
        .any(|pattern| compact.eq_ignore_ascii_case(pattern))
    });
    let clip_path = style_property(style, "clip-path").is_some_and(|value| {
        let compact: String = value
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        let lower = compact.to_ascii_lowercase();
        matches!(lower.as_str(), "inset(50%)" | "inset(100%)" | "circle(0)")
            || lower
                .strip_prefix("circle(")
                .and_then(|value| value.strip_suffix(')'))
                .and_then(|value| {
                    px_or_zero(value.split_once("at").map_or(value, |(radius, _)| radius))
                })
                == Some(0.0)
    });
    let one_pixel_box = ["width", "height"].into_iter().all(|property| {
        style_property(style, property)
            .and_then(px_or_zero)
            .is_some_and(|value| (0.0..=1.0).contains(&value))
    });
    let clipped_overflow = style_property(style, "overflow")
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "hidden" | "clip"));

    clip || clip_path || (position && one_pixel_box && clipped_overflow)
}

fn has_visible_text(root: ElementRef<'_>) -> bool {
    let mut skipped = 0;
    for edge in root.traverse() {
        let (node, opening) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        if skipped > 0 {
            if opening {
                skipped += 1;
            } else {
                skipped -= 1;
            }
            continue;
        }
        if opening
            && ElementRef::wrap(node).is_some_and(|element| hidden(element) || boilerplate(element))
        {
            skipped = 1;
            continue;
        }
        if opening
            && let Node::Text(text) = node.value()
            && !text.trim().is_empty()
        {
            return true;
        }
        if opening
            && ElementRef::wrap(node).is_some_and(|element| {
                element.value().name() == "img"
                    && element
                        .attr("alt")
                        .is_some_and(|alt| !alt.trim().is_empty())
            })
        {
            return true;
        }
    }
    false
}

fn boilerplate(el: ElementRef<'_>) -> bool {
    matches!(
        el.value().name(),
        "nav" | "footer" | "button" | "input" | "select" | "textarea"
    ) || el
        .attr("role")
        .is_some_and(|role| matches!(role, "navigation" | "contentinfo"))
        || el.attr("class").is_some_and(|classes| {
            classes
                .split_ascii_whitespace()
                .any(|class| matches!(class, "skip-link" | "skip-to-content" | "mobile-navigation"))
        })
}

fn unanchored_banner(el: ElementRef<'_>) -> bool {
    el.value().name() == "header"
        && el.attr("id").is_none()
        && !el.ancestors().filter_map(ElementRef::wrap).any(|ancestor| {
            matches!(
                ancestor.value().name(),
                "article" | "section" | "main" | "form" | "aside"
            )
        })
}

fn escape_inline(text: &str) -> Cow<'_, str> {
    if !text.contains(['\\', '[', ']', '*', '_', '~', '`', '|']) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '\\' | '[' | ']' | '*' | '_' | '~' | '`' | '|') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    Cow::Owned(escaped)
}

fn heading_level(name: &str) -> Option<usize> {
    match name.as_bytes() {
        [b'h', digit @ b'1'..=b'6'] => Some(usize::from(digit - b'0')),
        _ => None,
    }
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn same_heading(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right) || left.to_lowercase() == right.to_lowercase()
}

fn is_http_link(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "http")
        && url.username().is_empty()
        && url.password().is_none()
}

fn is_safe_link(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https" | "mailto" | "tel")
        && url.username().is_empty()
        && url.password().is_none()
}

fn is_social_profile(url: &Url) -> bool {
    if !is_http_link(url) {
        return false;
    }
    let mut segments = url.path().trim_matches('/').split('/');
    let first = segments.next().unwrap_or("");
    let second = segments.next();
    let host = url.host_str().unwrap_or("").trim_start_matches("www.");
    match host {
        "linkedin.com" => {
            matches!(first, "in" | "company" | "school")
                && second.is_some_and(|name| !name.is_empty())
        }
        "x.com" | "twitter.com" => {
            !first.is_empty()
                && second.is_none()
                && !matches!(
                    first,
                    "home" | "intent" | "share" | "search" | "explore" | "login" | "i"
                )
        }
        "github.com" => {
            !first.is_empty()
                && second.is_none()
                && !matches!(
                    first,
                    "topics"
                        | "explore"
                        | "features"
                        | "login"
                        | "signup"
                        | "marketplace"
                        | "sponsors"
                )
        }
        _ => false,
    }
}

fn add_phone(candidate: &str, seen: &mut HashSet<String>, phones: &mut Vec<String>) {
    if phones.len() == CONTACT_LIMIT {
        return;
    }
    let candidate = candidate.split(';').next().unwrap_or("").trim();
    let digits: String = candidate.chars().filter(char::is_ascii_digit).collect();
    if (7..=15).contains(&digits.len()) && seen.insert(digits) {
        phones.push(candidate.into());
    }
}

#[derive(Default)]
struct Table {
    columns: usize,
    header: bool,
    separated: bool,
}

#[derive(Default)]
struct Markdown {
    text: String,
    breaks: usize,
    space: bool,
    quotes: usize,
    lists: Vec<Option<i64>>,
    cell_depth: usize,
    pending_bullet: Option<String>,
    after_anchor: bool,
    last_anchor: Option<(String, String)>,
    formats: Vec<(&'static str, bool)>,
    tables: Vec<Table>,
}

impl Markdown {
    // True means this element was rendered in one operation and its subtree should be skipped.
    fn element(&mut self, el: ElementRef<'_>, opening: bool, base: &Url) -> bool {
        let name = el.value().name();
        if !opening {
            match name {
                "blockquote" => {
                    self.quotes = self.quotes.saturating_sub(1);
                    self.line(2);
                }
                "ul" | "ol" => {
                    self.lists.pop();
                    self.line(if self.lists.is_empty() { 2 } else { 1 });
                }
                "li" => {
                    self.pending_bullet = None;
                    self.line(1);
                }
                "strong" | "b" | "em" | "i" | "del" | "s" => {
                    if let Some((marker, true)) = self.formats.pop() {
                        self.text.push_str(marker);
                    }
                }
                "td" | "th" => {
                    self.cell_depth = self.cell_depth.saturating_sub(1);
                    self.breaks = 0;
                    self.space = false;
                    self.write(if self.text.ends_with(' ') { "|" } else { " |" });
                }
                "tr" => {
                    self.line(1);
                    let columns = self.tables.last_mut().and_then(|table| {
                        if table.header && !table.separated && table.columns > 0 {
                            table.separated = true;
                            Some(table.columns)
                        } else {
                            None
                        }
                    });
                    if let Some(columns) = columns.filter(|_| self.cell_depth == 0) {
                        self.write(&format!("|{}", " --- |".repeat(columns)));
                        self.line(1);
                    }
                }
                "table" => {
                    self.tables.pop();
                    self.line(2);
                }
                _ if is_block(name) || heading_level(name).is_some() => self.line(2),
                _ => {}
            }
            return false;
        }
        if name == "li" && !has_visible_text(el) {
            return true;
        }
        if name == "img" {
            if let Some(alt) = el.attr("alt").filter(|alt| !alt.trim().is_empty()) {
                self.write(&escape_inline(alt));
            }
            return true;
        }
        if let Some(level) = heading_level(name) {
            self.line(2);
            self.write(&format!("{} ", "#".repeat(level)));
        } else {
            match name {
                "a" => {
                    let label = normalize(&anchor_text(el));
                    let label = if label.is_empty() {
                        normalize(
                            el.attr("aria-label")
                                .or_else(|| el.attr("title"))
                                .unwrap_or(""),
                        )
                    } else {
                        label
                    };
                    if label.is_empty() {
                        return true;
                    }
                    let href = el
                        .attr("href")
                        .map(str::trim)
                        .filter(|href| !href.is_empty())
                        .and_then(|href| base.join(href).ok())
                        .filter(is_safe_link);
                    let destination = href.as_ref().map_or("", Url::as_str).to_owned();
                    if self.after_anchor
                        && self.last_anchor.as_ref() == Some(&(label.clone(), destination.clone()))
                    {
                        return true;
                    }
                    if self.after_anchor {
                        self.space = true;
                    }
                    let rendered_label = inline_label(el, base, self.cell_depth);
                    let rendered_label = if rendered_label.is_empty() {
                        escape_inline(&label).into_owned()
                    } else {
                        rendered_label
                    };
                    let rendered = if href.is_some() {
                        let destination = destination
                            .replace('(', "%28")
                            .replace(')', "%29")
                            .replace('|', "%7C");
                        format!("[{rendered_label}]({destination})")
                    } else {
                        rendered_label
                    };
                    self.write(&rendered);
                    self.last_anchor = Some((label, destination));
                    self.after_anchor = true;
                    return true;
                }
                "strong" | "b" => self.formats.push(("**", false)),
                "em" | "i" => self.formats.push(("*", false)),
                "del" | "s" => self.formats.push(("~~", false)),
                "hr" => {
                    self.line(2);
                    self.write("---");
                    self.line(2);
                    return true;
                }
                "br" => self.line(1),
                "table" => {
                    self.line(2);
                    self.tables.push(Table::default());
                }
                "tr" => {
                    if let Some(table) = self.tables.last_mut() {
                        table.columns = 0;
                        table.header = false;
                    }
                    self.line(1);
                    self.write("|");
                }
                "td" | "th" => {
                    if let Some(table) = self.tables.last_mut() {
                        table.columns += 1;
                        table.header |= name == "th"
                            || el
                                .ancestors()
                                .filter_map(ElementRef::wrap)
                                .any(|ancestor| ancestor.value().name() == "thead");
                    }
                    self.cell_depth = self.cell_depth.saturating_add(1);
                    self.space = true;
                }
                "blockquote" => {
                    self.line(2);
                    self.quotes += 1;
                }
                "ul" | "ol" => {
                    self.pending_bullet = None;
                    self.line(if self.lists.is_empty() { 2 } else { 1 });
                    self.lists.push(
                        (name == "ol")
                            .then(|| el.attr("start").and_then(|v| v.parse().ok()).unwrap_or(1)),
                    );
                }
                "li" => {
                    self.line(1);
                    let mut marker = "  ".repeat(self.lists.len().saturating_sub(1).min(12));
                    if let Some(Some(number)) = self.lists.last_mut() {
                        let _ = write!(marker, "{number}. ");
                        *number = number.saturating_add(1);
                    } else {
                        marker.push_str("- ");
                    }
                    self.pending_bullet = Some(marker);
                }
                "pre" | "code" => {
                    let code: String = el
                        .descendants()
                        .filter_map(|node| -> Option<&str> {
                            if node.ancestors().any(|ancestor| {
                                hidden_node(ancestor)
                                    || ElementRef::wrap(ancestor).is_some_and(boilerplate)
                            }) {
                                return None;
                            }
                            match node.value() {
                                Node::Text(text) => Some(text.as_ref()),
                                _ => None,
                            }
                        })
                        .collect();
                    let code = if self.cell_depth > 0 {
                        code.replace('|', "\\|")
                    } else {
                        code
                    };
                    let code = code.trim_matches('\n');
                    let ticks = code.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1;
                    if name == "pre" {
                        self.line(2);
                        let fence = "`".repeat(ticks.max(3));
                        let language = el
                            .children()
                            .filter_map(ElementRef::wrap)
                            .filter(|child| child.value().name() == "code")
                            .filter_map(|child| child.attr("class"))
                            .chain(el.attr("class"))
                            .flat_map(str::split_ascii_whitespace)
                            .filter_map(|class| class.strip_prefix("language-"))
                            .find(|language| {
                                !language.is_empty()
                                    && language.len() <= 64
                                    && language.bytes().all(|byte| {
                                        byte.is_ascii_alphanumeric() || b"_+-#.".contains(&byte)
                                    })
                            })
                            .unwrap_or("");
                        self.write(&format!("{fence}{language}"));
                        for line in code.split('\n') {
                            self.line(1);
                            self.write(line);
                        }
                        self.line(1);
                        self.write(&fence);
                        self.line(2);
                    } else if !code.is_empty() {
                        let fence = "`".repeat(ticks);
                        let code = normalize(code);
                        let padding = if code.starts_with('`') || code.ends_with('`') {
                            " "
                        } else {
                            ""
                        };
                        self.write(&format!("{fence}{padding}{code}{padding}{fence}"));
                    }
                    return true;
                }
                _ if is_block(name) => self.line(2),
                _ => {}
            }
        }
        false
    }

    fn line(&mut self, breaks: usize) {
        if self.cell_depth > 0 {
            if !self.text.ends_with('|') {
                self.space = true;
            }
            return;
        }
        self.breaks = self.breaks.max(breaks);
        self.space = false;
        self.after_anchor = false;
        self.last_anchor = None;
    }

    fn text(&mut self, text: &str) {
        for (index, word) in text.split_whitespace().enumerate() {
            if index == 0
                && !text.starts_with(char::is_whitespace)
                && word.starts_with([',', '.', '!', '?', ';', ':'])
            {
                self.space = false;
            }
            if index != 0 || text.starts_with(char::is_whitespace) {
                self.space = true;
            }
            self.write(&escape_inline(word));
        }
        self.space |= text.ends_with(char::is_whitespace);
    }

    fn write(&mut self, text: &str) {
        let prefix = self.pending_bullet.take();
        if self.breaks > 0 || self.text.is_empty() {
            if !self.text.is_empty() {
                for _ in 0..self.breaks {
                    self.text.push('\n');
                }
            }
            for _ in 0..self.quotes.min(12) {
                self.text.push_str("> ");
            }
            self.space = false;
        } else if self.space && !self.text.ends_with(' ') {
            self.text.push(' ');
            self.space = false;
        }
        self.breaks = 0;
        if let Some(bullet) = prefix {
            self.text.push_str(&bullet);
            self.space = false;
        } else if self.space && !self.text.ends_with(' ') {
            self.text.push(' ');
        }
        self.space = false;
        self.after_anchor = false;
        self.last_anchor = None;
        for (marker, emitted) in &mut self.formats {
            if !*emitted {
                self.text.push_str(marker);
                *emitted = true;
            }
        }
        self.text.push_str(text);
    }
}

// Render only phrasing content inside a link. This iterative walk retains inline
// formatting without permitting nested links or block syntax in a Markdown label.
fn inline_label(root: ElementRef<'_>, base: &Url, cell_depth: usize) -> String {
    let mut out = Markdown {
        cell_depth,
        ..Markdown::default()
    };
    let mut skipped = 0;
    for edge in root.traverse().skip(1) {
        let (node, opening) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        if node.id() == root.id() {
            break;
        }
        if skipped > 0 {
            if opening {
                skipped += 1;
            } else {
                skipped -= 1;
            }
            continue;
        }
        if let Some(element) = ElementRef::wrap(node) {
            if opening && (hidden(element) || boilerplate(element)) {
                skipped = 1;
            } else if matches!(
                element.value().name(),
                "strong" | "b" | "em" | "i" | "del" | "s" | "code" | "img"
            ) {
                if out.element(element, opening, base) {
                    skipped = 1;
                }
            } else if is_block(element.value().name()) || element.value().name() == "br" {
                out.space = true;
            }
        } else if opening && let Node::Text(text) = node.value() {
            out.text(text);
        }
    }
    out.text.trim().to_owned()
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "section"
            | "main"
            | "article"
            | "header"
            | "figure"
            | "figcaption"
            | "dd"
            | "dt"
            | "hr"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_pending_requires_visible_search_state() {
        let url = Url::parse("https://example.com/search?q=rust").unwrap();
        for (html, pending) in [
            (
                "<main><div id='search-results' aria-busy='true'><a href='/rust'>Rust</a></div></main>",
                true,
            ),
            (
                "<main><div id='search-results'><p class='search-summary'> </p><a href='/rust'>Rust</a></div></main>",
                true,
            ),
            (
                "<main><div id='search-results'><p class='search-summary'><span hidden>Finished</span></p></div></main>",
                true,
            ),
            (
                "<main><div id='search-results' aria-busy='false'><p class='search-summary'>Search finished, found 1 page.</p></div></main>",
                false,
            ),
            (
                "<main><div id='search-results' hidden aria-busy='true'></div></main>",
                false,
            ),
            (
                "<main hidden><div id='search-results' aria-busy='true'></div></main>",
                false,
            ),
            (
                "<nav><div id='search-results' aria-busy='true'></div></nav>",
                false,
            ),
            (
                "<main><div id='search-results'><p class='search-summary' hidden></p><a href='/rust'>Rust</a></div></main>",
                false,
            ),
            (
                "<main><p class='search-summary'></p><div aria-busy='true'>Other work</div></main>",
                false,
            ),
            (
                "<script>const html=\"<div id='search-results' aria-busy='true'></div>\";</script>",
                false,
            ),
        ] {
            let document = Document::parse(html.as_bytes(), &url).unwrap();
            assert_eq!(document.search_pending(), pending, "{html}");
        }
    }

    #[test]
    fn semantic_markdown_sections_navigation_and_contacts() {
        let url = Url::parse("https://example.com/notes/").unwrap();
        let html = r##"
            <nav>Navigation <a href="/nav">Nav link</a></nav>
            <main><a class="skip-link" href="#main">Skip to content</a>
              <h1>Research &amp; Notes</h1>
              <p>Useful prose with <strong>emphasis</strong> and <a href="paper.html">the paper</a>.</p>
              <h2 id="methods">Methods</h2><p>First step <code>sample()</code>.</p>
              <ul><li>Alpha</li><li>Beta</li></ul>
              <blockquote>Measured <em>carefully</em>.</blockquote><pre>let x = 1;</pre>
              <h2>Results</h2><p>Later results.</p>
            </main>
            <footer><a href="mailto:person%40example.org">Mail</a><a href="tel:+1-415-555-0123">Call</a>
              <a href="https://github.com/owner">GitHub</a>
              <a href="https://www.linkedin.com/in/researcher?trk=footer">LinkedIn</a>
              <a href="https://x.com/researcher">X</a><a href="https://github.com/owner/repo">Repository</a>
              <a href="javascript:alert(1)">Unsafe</a></footer><script>not document text</script>
        "##;
        let document = Document::parse(html.as_bytes(), &url).unwrap();
        let markdown = document.markdown(None);
        assert!(markdown.contains("# Research & Notes"));
        assert!(markdown.contains(
            "Useful prose with **emphasis** and [the paper](https://example.com/notes/paper.html)."
        ));
        assert!(markdown.contains("- Alpha\n- Beta"));
        assert!(markdown.contains("> Measured *carefully*."));
        assert!(!markdown.contains("Navigation"));
        assert!(markdown.contains("Later results."));
        let methods = document.markdown(Some(" METHODS "));
        assert!(methods.starts_with("## Methods"));
        assert!(methods.contains("sample()"));
        assert!(!methods.contains("Results"));
        assert!(!document.markdown(Some("missing")).contains("Research"));
        assert!(
            document
                .links()
                .iter()
                .any(|link| link.href.as_str() == "https://example.com/notes/paper.html")
        );
        assert_eq!(
            document
                .links()
                .iter()
                .find(|link| link.href.as_str() == "https://example.com/notes/paper.html")
                .unwrap()
                .title,
            "the paper"
        );
        let contacts = document.contact_points();
        assert_eq!(contacts.emails, ["person@example.org"]);
        assert_eq!(contacts.phones, ["+1-415-555-0123"]);
        assert_eq!(contacts.social_profiles.len(), 3);
        assert!(
            !document
                .links()
                .iter()
                .any(|link| link.href.scheme() == "javascript")
        );
    }

    #[test]
    fn markdown_omits_hidden_content_and_empty_list_items_and_separates_table_cells() {
        let url = Url::parse("https://example.com/").unwrap();
        let document = Document::parse(
            br#"
                <main>
                  <p>Visible text</p>
                  <p style="display: none">Inline hidden text</p>
                  <section style="color: red; visibility: hidden !important">
                    <p>Ancestor hidden text</p><a href="/hidden">Hidden link</a>
                  </section>
                  <a href="/label"><span style="display:none">Hidden label prefix</span>Visible label</a>
                  <span class="screen-reader-text">Visual-only noise</span>
                  <ul>
                    <li><svg aria-hidden="true"><path d="M0 0"></path></svg></li>
                    <li><span style="display:none">Hidden label</span></li>
                    <li><img src="/item.png" alt="Labeled item"></li>
                    <li><a href="/shown">Visible link</a></li>
                  </ul>
                  <table>
                    <tr><th>Name</th><th>Value</th></tr>
                    <tr><td>Alpha</td><td>Ready</td></tr>
                  </table>
                </main>
            "#,
            &url,
        )
        .unwrap();

        let markdown = document.markdown(None);
        assert!(markdown.contains("Visible text"));
        assert!(markdown.contains("- [Visible link](https://example.com/shown)"));
        assert!(markdown.contains("- Labeled item"));
        assert!(markdown.contains("| Name | Value |\n| --- | --- |\n| Alpha | Ready |"));
        for hidden in [
            "Inline hidden text",
            "Ancestor hidden text",
            "Hidden link",
            "Hidden label prefix",
            "Visual-only noise",
            "Hidden label",
        ] {
            assert!(
                !markdown.contains(hidden),
                "unexpected {hidden:?} in {markdown:?}"
            );
        }
        assert!(
            !markdown.contains("- \n"),
            "empty list item in {markdown:?}"
        );
        assert!(
            document
                .links()
                .iter()
                .all(|link| link.href.path() != "/hidden")
        );
        assert_eq!(
            document
                .links()
                .iter()
                .find(|link| link.href.path() == "/label")
                .unwrap()
                .title,
            "Visible label"
        );
    }

    #[test]
    fn markdown_handles_important_hidden_rules_block_table_cells_and_nested_lists() {
        let url = Url::parse("https://example.com/").unwrap();
        let document = Document::parse(
            br#"
                <main hidden><p>Hidden main should be skipped</p></main>
                <main>
                  <p style="display:none !important; display:block">Important hidden</p>
                  <p style="position:absolute; left:-2000PX">Uppercase offscreen</p>
                  <p style="position:fixed; width:0; height:0; overflow:clip">Zero size fixed</p>
                  <p style="position:absolute; clip:rect(0 0 0 0); width:1px; height:1px">Space rect clipped</p>
                  <p style="clip-path:inset(100%)">Inset clipped</p>
                  <ul><li><ul><li>Only nested item</li></ul></li></ul>
                  <table>
                    <tr><th>Col</th><th>Empty</th><th>Block</th></tr>
                    <tr><td><p>First</p><br><p>Line</p></td><td></td><td><p>Done</p></td></tr>
                  </table>
                </main>
            "#,
            &url,
        )
        .unwrap();

        let markdown = document.markdown(None);
        for hidden in [
            "Hidden main should be skipped",
            "Important hidden",
            "Uppercase offscreen",
            "Zero size fixed",
            "Space rect clipped",
            "Inset clipped",
        ] {
            assert!(
                !markdown.contains(hidden),
                "{hidden:?} leaked in {markdown:?}"
            );
        }
        assert!(markdown.contains("  - Only nested item"));
        assert!(!markdown.contains("- \n"));
        assert!(
            markdown
                .contains("| Col | Empty | Block |\n| --- | --- | --- |\n| First Line | | Done |")
        );
    }

    #[test]
    fn decodes_cloudflare_protected_email() {
        let url = Url::parse("https://example.com/").unwrap();
        assert_eq!(
            cloudflare_email(
                &Url::parse(
                    "https://example.com/cdn-cgi/l/email-protection#5a283f293f3b2839321a3f223b372a363f7435283d"
                )
                .unwrap(),
                &RULES.as_ref().unwrap().email
            )
            .as_deref(),
            Some("research@example.org")
        );
        let document = Document::parse(
            br#"<main><a href="/cdn-cgi/l/email-protection#5a283f293f3b2839321a3f223b372a363f7435283d">[email protected]</a></main>"#,
            &url,
        ).unwrap();
        let contacts = document.contact_points();
        assert_eq!(contacts.emails, ["research@example.org"]);
        assert!(
            document
                .links()
                .iter()
                .any(|link| link.href.as_str() == "mailto:research@example.org")
        );
    }
}
