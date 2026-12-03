use reify_cli::Cli;

#[test]
fn discovery_controls_are_opt_in() {
    let cli = Cli::parse_checked_from(["reify", "https://example.com"]).unwrap();
    assert!(cli.allowed_api_hosts.is_empty());
    assert!(!cli.deep);
    assert!(!cli.render_search);
}

#[test]
fn discovery_controls_parse_before_and_after_targets_and_in_subcommands() {
    for args in [
        vec![
            "reify",
            "--allow-api-host",
            "API.Example.net.",
            "--deep",
            "--render-search",
            "https://example.com",
            "search",
            "articles",
        ],
        vec![
            "reify",
            "https://example.com",
            "search",
            "articles",
            "--allow-api-host=API.Example.net.",
            "--deep",
            "--render-search",
        ],
        vec![
            "reify",
            "probe",
            "https://example.com",
            "--allow-api-host",
            "API.Example.net.",
            "--deep",
            "--render-search",
        ],
        vec![
            "reify",
            "call",
            "https://example.com",
            "--list",
            "--allow-api-host",
            "API.Example.net.",
            "--deep",
            "--render-search",
        ],
        vec![
            "reify",
            "serve",
            "--allow-api-host",
            "API.Example.net.",
            "--deep",
            "--render-search",
        ],
    ] {
        let cli = Cli::parse_checked_from(args).unwrap();
        assert_eq!(cli.allowed_api_hosts, ["api.example.net"]);
        assert!(cli.deep);
        assert!(cli.render_search);
        if cli.command.is_none() {
            assert_eq!(cli.goal, ["search", "articles"]);
        }
    }
}

#[test]
fn api_host_flag_is_repeatable_and_rejects_unsafe_rules() {
    let cli = Cli::parse_checked_from([
        "reify",
        "probe",
        "https://example.com",
        "--allow-api-host",
        "api.example.net",
        "--allow-api-host",
        "*.example.org",
    ])
    .unwrap();
    assert_eq!(cli.allowed_api_hosts, ["api.example.net", "*.example.org"]);
    for rule in [
        "*",
        "*.com",
        "127.0.0.1",
        "localhost",
        "https://api.example.net",
        "api.example.net:443",
        "example.net/path",
    ] {
        assert!(
            Cli::parse_checked_from([
                "reify",
                "probe",
                "https://example.com",
                "--allow-api-host",
                rule,
            ])
            .is_err(),
            "accepted unsafe rule {rule}"
        );
    }
}
