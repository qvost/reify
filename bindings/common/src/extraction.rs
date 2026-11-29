//! Network-free access to the core document extractor and embedded catalog.
use crate::{bounded, encode, target};
use reify_core::{ReifyError, html::Document, profiles};
use serde_json::json;

fn document(html: &str, url: &str) -> Result<Document, ReifyError> {
    bounded(html)?;
    let target = target(url, None)?;
    Document::parse(html.as_bytes(), &target.url)
}

/// Extract visible Markdown without a browser or network request.
pub fn parse_document_markdown(
    html: &str,
    url: &str,
    section: Option<&str>,
) -> Result<String, ReifyError> {
    if let Some(section) = section {
        bounded(section)?;
    }
    Ok(document(html, url)?.markdown(section))
}

/// Extract bounded absolute links as JSON `[{title, href}, ...]`.
pub fn parse_document_links(html: &str, url: &str) -> Result<String, ReifyError> {
    encode(&document(html, url)?.links())
}

/// Extract bounded email, phone and social-profile lists as JSON.
pub fn parse_document_contacts(html: &str, url: &str) -> Result<String, ReifyError> {
    encode(&document(html, url)?.contact_points())
}

/// Resolve embedded metadata and compiled tools, or JSON null when unmatched.
pub fn lookup_profile(url: &str, goal: Option<String>) -> Result<String, ReifyError> {
    let target = target(url, goal)?;
    let profile = profiles::for_target(&target)?.map(|(profile, tools)| {
        json!({
            "name": profile.name, "domain": profile.domain, "aliases": profile.aliases,
            "description": profile.description, "tools": tools,
        })
    });
    encode(&profile)
}

/// List embedded profile metadata and tool names without probing or installing.
pub fn list_profiles() -> Result<String, ReifyError> {
    encode(
        &profiles::PROFILES
            .iter()
            .map(|profile| {
                json!({
                    "name": profile.name, "domain": profile.domain, "aliases": profile.aliases,
                    "description": profile.description,
                    "tools": profile.tools.iter().map(|tool| tool.name).collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>(),
    )
}
