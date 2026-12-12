use reify_core::profiles::{self, PROFILES};
use serde_json::json;
use url::Url;

#[test]
fn every_requested_domain_alias_and_wikipedia_subdomain_is_indexed() {
    for url in [
        "https://news.ycombinator.com",
        "https://hn.algolia.com",
        "https://github.com",
        "https://api.github.com",
        "https://linear.app",
        "https://dummyjson.com",
        "https://wikipedia.org",
        "https://en.wikipedia.org",
        "https://fr.m.wikipedia.org",
        "https://open-meteo.com",
        "https://api.open-meteo.com",
        "https://reddit.com",
        "https://www.reddit.com",
        "https://stripe.com",
        "https://api.stripe.com",
        "https://arxiv.org",
        "https://export.arxiv.org",
        "https://coingecko.com",
        "https://api.coingecko.com",
        "https://crates.io",
        "https://api.crates.io",
        "https://duckduckgo.com",
        "https://api.duckduckgo.com",
        "https://frankfurter.app",
        "https://api.frankfurter.app",
        "https://gitlab.com",
        "https://gutendex.com",
        "https://jsonplaceholder.typicode.com",
        "https://npmjs.com",
        "https://registry.npmjs.org",
        "https://registry.npmjs.com",
        "https://openlibrary.org",
        "https://open-elevation.com",
        "https://api.open-elevation.com",
        "https://pypi.org",
        "https://pypi.python.org",
        "https://pokeapi.co",
        "https://api.pokeapi.co",
        "https://restcountries.com",
        "https://semanticscholar.org",
        "https://api.semanticscholar.org",
        "https://stackoverflow.com",
        "https://api.stackexchange.com",
        "https://wikidata.org",
        "https://www.wikidata.org",
    ] {
        assert!(
            profiles::lookup(&Url::parse(url).unwrap(), None).is_some(),
            "{url}"
        );
    }
    assert!(profiles::lookup(&Url::parse("https://notwikipedia.org").unwrap(), None).is_none());
    assert!(profiles::lookup(&Url::parse("https://github.com.evil.test").unwrap(), None).is_none());
    for url in [
        "ftp://github.com",
        "https://user:password@github.com",
        "https://github.com:8443",
    ] {
        assert!(profiles::lookup(&Url::parse(url).unwrap(), None).is_none());
    }
    assert_eq!(PROFILES.len(), 25);
    assert_eq!(
        PROFILES
            .iter()
            .map(|profile| profile.tools.len())
            .sum::<usize>(),
        40
    );
}

#[test]
fn goals_choose_the_best_matching_tools_and_unrelated_goals_fall_through() {
    let url = Url::parse("https://news.ycombinator.com").unwrap();
    let profile = profiles::lookup(&url, Some("search stories")).unwrap();
    let tools = profiles::selected_tools(profile, Some("search stories")).unwrap();
    assert_eq!(
        tools.iter().map(|tool| tool.name).collect::<Vec<_>>(),
        ["search_stories"]
    );
    assert!(profiles::lookup(&url, Some("weather forecast")).is_none());
    assert!(profiles::lookup(&url, Some("delete story")).is_none());
    let github = profiles::lookup(
        &Url::parse("https://api.github.com").unwrap(),
        Some("list issues"),
    )
    .unwrap();
    assert_eq!(
        profiles::selected_tools(github, Some("list issues")).unwrap()[0].name,
        "list_issues"
    );
}

#[test]
fn all_catalog_tools_compile_to_valid_typed_plans() {
    for profile in PROFILES {
        let tools = profiles::compile_tools(profile, None).unwrap().unwrap();
        assert_eq!(tools.len(), profile.tools.len());
        for (tool, plan) in profile.tools.iter().zip(tools) {
            assert_eq!(tool.name, plan.definition.name);
            plan.definition.validate().unwrap();
            assert!(!plan.execution.upstream_url_template.is_empty());
        }
    }
    let hn = profiles::lookup_str("https://hn.algolia.com", Some("search stories")).unwrap();
    assert_eq!(
        profiles::signature(&hn.tools[0]),
        "search_stories(q: string, tags?: string, page?: integer)"
    );
}

fn npm_version_tool() -> reify_core::domain::CompiledTool {
    let profile = profiles::lookup_str("https://npmjs.com", None).unwrap();
    let tool = profiles::compile_tools(profile, None)
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|tool| tool.definition.name == "get_package_version");
    assert!(
        tool.is_some(),
        "npm profile must expose get_package_version"
    );
    tool.unwrap()
}

#[test]
fn npm_version_goal_preserves_metadata_and_search_selection() {
    let profile = profiles::lookup_str("https://npmjs.com", None).unwrap();
    for (goal, expected) in [
        ("get package version manifest", vec!["get_package_version"]),
        // Preserve the existing tie from search's package/packages keywords.
        ("package metadata", vec!["search_packages", "get_package"]),
        ("search packages", vec!["search_packages"]),
    ] {
        let tools = profiles::compile_tools(profile, Some(goal))
            .unwrap()
            .unwrap();
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.definition.name.as_str())
                .collect::<Vec<_>>(),
            expected,
            "goal: {goal}"
        );
    }
}

#[test]
fn npm_version_manifest_has_a_distinct_endpoint_and_latest_default() {
    let profile = profiles::lookup_str("https://npmjs.com", None).unwrap();
    let tool = npm_version_tool();
    assert_eq!(tool.execution.http_method, "GET");
    assert_eq!(
        tool.execution.upstream_url_template,
        "https://registry.npmjs.org/{package}/{version}"
    );
    assert_eq!(
        tool.execution.path_parameter_defaults,
        [("version".to_owned(), "latest".to_owned())].into()
    );
    assert!(tool.execution.query_param_mappings.is_empty());
    assert!(tool.execution.body_template.is_none());
    assert!(tool.execution.required_auth_keys.is_empty());
    assert!(!tool.is_mutation);
    assert!(tool.definition.output_schema.is_none());
    let manifest = profile
        .tools
        .iter()
        .find(|tool| tool.name == "get_package_version")
        .unwrap();
    assert_eq!(manifest.path_parameters, ["package", "version"]);
    assert_eq!(
        profiles::signature(manifest),
        "get_package_version(package: string, version?: string)"
    );
    let metadata = profiles::compile_tools(profile, Some("package metadata"))
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|tool| tool.definition.name == "get_package")
        .unwrap();
    assert_eq!(metadata.definition.name, "get_package");
    assert_eq!(metadata.execution.http_method, "GET");
    assert_eq!(
        metadata.execution.upstream_url_template,
        "https://registry.npmjs.org/{package}"
    );
    assert!(metadata.execution.path_parameter_defaults.is_empty());
    assert_eq!(
        metadata.definition.input_schema,
        json!({
            "$schema":"https://json-schema.org/draft/2020-12/schema",
            "type":"object",
            "properties":{"package":{"type":"string","description":"npm package name."}},
            "required":["package"],
            "additionalProperties":false
        })
    );
    assert!(metadata.definition.output_schema.is_none());
}

#[test]
fn npm_version_manifest_requires_package_and_accepts_optional_string_selectors() {
    let tool = npm_version_tool();
    let schema = &tool.definition.input_schema;
    assert_eq!(schema["required"], json!(["package"]));
    assert_eq!(schema["properties"]["package"]["type"], "string");
    assert_eq!(schema["properties"]["version"]["type"], "string");
    assert_eq!(schema["additionalProperties"], false);
    let validator = jsonschema::validator_for(schema).unwrap();
    for arguments in [
        json!({"package":"react"}),
        json!({"package":"react", "version":"19.0.0"}),
        json!({"package":"react", "version":"next"}),
        json!({"package":"@scope/widget"}),
        json!({"package":"@scope/widget", "version":"19.0.0-rc.1+build.7"}),
    ] {
        assert!(validator.is_valid(&arguments), "{arguments}");
    }
    for arguments in [
        json!({}),
        json!({"version":"latest"}),
        json!({"package":42}),
        json!({"package":"react", "version":19}),
        json!({"package":"react", "version":null}),
        json!({"package":"react", "unexpected":true}),
    ] {
        assert!(!validator.is_valid(&arguments), "{arguments}");
    }
}
