use super::*;
#[path = "load.rs"]
mod harness;
#[test]
fn external_fixture_load() {
    harness::load(Web, &["HttpAssets", "HttpPublish", "HttpPublish"]);
}

#[test]
fn custom_web_login_verifies_the_bearer() {
    assert!(std::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/unit/login.test.mjs"
        ))
        .status()
        .expect("Node is required for the web login test")
        .success());
}
