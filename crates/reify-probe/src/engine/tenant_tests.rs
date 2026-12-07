use super::*;
use reify_core::tenant::{TenantId, TenantTokens};

#[test]
fn changing_tenants_discards_seed_credentials_and_keeps_only_the_selected_identity() {
    let mut tokens = TenantTokens::default();
    tokens
        .insert(
            TenantId::new("a").unwrap(),
            "agent-a-probe-secret-12345".into(),
        )
        .unwrap();
    tokens
        .insert(
            TenantId::new("b").unwrap(),
            "agent-b-probe-secret-12345".into(),
        )
        .unwrap();
    let mut original = ProbeEngine::with_chromium_options(ChromiumLaunchOptions {
        executable: Some(PathBuf::from("/missing/fixture-browser")),
        sandbox: crate::process::ChromiumSandbox::Disabled,
    });
    original.initial_auth = Some(AuthContext {
        authorization_header: Some("Bearer root-secret".into()),
        ..Default::default()
    });
    let a = original.for_tenant(tokens.context_for(&TenantId::new("a").unwrap()));
    let b = a.for_tenant(tokens.context_for(&TenantId::new("b").unwrap()));
    assert!(a.initial_auth.is_none());
    assert!(b.initial_auth.is_none());
    assert_eq!(a.tenant.namespace().as_str(), "a");
    assert_eq!(a.tenant.bearer_token(), Some("agent-a-probe-secret-12345"));
    assert_eq!(b.tenant.namespace().as_str(), "b");
    assert_eq!(b.tenant.bearer_token(), Some("agent-b-probe-secret-12345"));
    assert!(original.initial_auth.is_some());
    assert!(original.tenant.bearer_token().is_none());
    for probe in [&original, &a, &b] {
        assert_eq!(
            probe.chromium_override(),
            Some(Path::new("/missing/fixture-browser"))
        );
        assert_eq!(
            probe.chromium_options().sandbox,
            crate::process::ChromiumSandbox::Disabled
        );
    }
}
