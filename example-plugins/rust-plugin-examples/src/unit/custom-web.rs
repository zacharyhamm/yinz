use super::*;
#[path = "load.rs"]
mod harness;
#[test]
fn external_fixture_load() {
    harness::load(Web, &["HttpAssets", "HttpPublish", "HttpPublish"]);
}
