use super::*;

#[test]
fn provider_metadata_does_not_run_load_or_grant_host_authority() {
    let provider = inspect(
        Path::new("provider.scm"),
        r#"
        (define agent-provider
          (hash "kind" (string-append "fixture" "-agent") "executable" "/usr/bin/true"))
        (define (load configuration) (error "load must never run"))
        "#,
    )
    .unwrap();
    assert_eq!(provider.kind, "fixture-agent");
    let error = inspect(
        Path::new("provider.scm"),
        r#"(yinz-command "GetPluginIds")"#,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("host commands are unavailable"));
    assert!(inspect(Path::new("provider.scm"), "(define agent-provider (hash))").is_err());
}

#[test]
fn embedded_opencode_provider_matches_the_scheme_descriptor() {
    let source = &yinz_steel_builtins::fixture_source("agent-opencode").unwrap();
    let scheme = inspect(Path::new("agent-opencode.scm"), source).unwrap();
    assert_eq!(
        yinz_runtime::builtins::opencode::provider().unwrap(),
        scheme
    );
}
