use reify_bindings as api;
use reify_core::{domain::Target, html::Document, profiles};
use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn document_helpers_delegate_to_core_without_network_or_credentials() -> TestResult {
    let html = "<main><h1>Research</h1><p>Public methods.</p><a href='/about'>About</a><a href='mailto:research@example.com'>Contact</a></main>";
    let url = "https://example.com/docs";
    let target = Target::new(url, None)?;
    let document = Document::parse(html.as_bytes(), &target.url)?;
    assert_eq!(
        api::parse_document_markdown(html, url, None)?,
        document.markdown(None)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&api::parse_document_links(html, url)?)?,
        serde_json::to_value(document.links())?
    );
    assert_eq!(
        serde_json::from_str::<Value>(&api::parse_document_contacts(html, url)?)?,
        serde_json::to_value(document.contact_points())?
    );
    assert!(api::parse_document_links(html, "https://user:SECRET@example.com").is_err());
    let error = api::parse_document_markdown(&"x".repeat(api::MAX_JSON_BYTES + 1), url, None)
        .expect_err("HTML bound");
    assert_eq!(api::public_error(&error).0, "REIFY_CAPACITY");
    Ok(())
}

#[test]
fn embedded_catalog_lookup_matches_core_and_unknown_profiles_are_null() -> TestResult {
    let catalog: Vec<Value> = serde_json::from_str(&api::list_profiles()?)?;
    assert_eq!(catalog.len(), profiles::PROFILES.len());
    let url = "https://news.ycombinator.com/";
    let target = Target::new(url, None)?;
    let (profile, tools) = profiles::for_target(&target)?.ok_or("embedded profile missing")?;
    let found: Value = serde_json::from_str(&api::lookup_profile(url, None)?)?;
    assert_eq!(found["name"], profile.name);
    assert_eq!(found["tools"], serde_json::to_value(tools)?);
    assert_eq!(
        api::lookup_profile("https://unmatched.example/", None)?,
        "null"
    );
    Ok(())
}
