#[path = "../../../test-support/profile_registry.rs"]
mod fixture;
use reify_core::{
    domain::Target,
    profiles::{
        self, PrewarmedProfile, PrewarmedTool,
        registry::{ProfileCatalog, TrustStore},
    },
};
use serde_json::json;

fn embedded(keyword: &'static str) -> PrewarmedProfile {
    let tool = PrewarmedTool {
        name: "fixture",
        description: "Fixture",
        method: "GET",
        endpoint: "https://example.test",
        path_parameters: &[],
        query_parameters: &[],
        keywords: Box::leak(Box::new([keyword])),
        parameters: &[],
        body_template: None,
        path_defaults: &[],
        required_auth_keys: &[],
    };
    PrewarmedProfile {
        domain: "example.test",
        aliases: &[],
        name: "Fixture",
        description: "Fixture",
        tools: Box::leak(Box::new([tool])),
    }
}

#[test]
fn embedded_and_signed_profiles_share_goal_singularization() {
    for (plural, singular) in [
        ("repositories", "repository"),
        ("queries", "query"),
        ("classes", "class"),
        ("boxes", "box"),
        ("searches", "search"),
        ("wishes", "wish"),
        ("statuses", "status"),
        ("buses", "bus"),
        ("aliases", "alias"),
        ("issues", "issue"),
        ("stories", "story"),
        ("cookies", "cookie"),
        ("movies", "movie"),
        ("series", "series"),
        ("news", "news"),
    ] {
        for (keyword, goal) in [(plural, singular), (singular, plural)] {
            assert!(
                profiles::selected_tools(&embedded(keyword), Some(goal)).is_some(),
                "{keyword} / {goal}"
            );
            let mut payload = fixture::payload(
                "catalog.example",
                "https://api.catalog.example",
                fixture::clock(),
            );
            payload["tools"][0]["keywords"] = json!([keyword]);
            let policy = TrustStore::from_json(
                &serde_json::to_vec(&fixture::trust_json(
                    &["catalog.example"],
                    &["https://api.catalog.example"],
                ))
                .unwrap(),
            )
            .unwrap();
            let profile = policy
                .verify(
                    &fixture::sign(&payload),
                    "catalog.example",
                    fixture::clock(),
                )
                .unwrap();
            let catalog = ProfileCatalog::new([profile]).unwrap();
            let (_, tools) = catalog
                .for_target(
                    &Target::new("https://catalog.example", Some(goal.into())).unwrap(),
                    fixture::clock(),
                )
                .unwrap();
            assert!(
                tools
                    .iter()
                    .any(|tool| tool.definition.name == "search_items"),
                "{keyword} / {goal}"
            );
        }
    }
}
