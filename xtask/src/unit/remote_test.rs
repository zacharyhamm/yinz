use super::*;

#[test]
fn update_fixture_version_sorts_after_a_release_and_a_prerelease() {
    for (current, next) in [
        ("0.1.2", "0.1.3-update-fixture"),
        ("0.1.9", "0.1.10-update-fixture"),
        ("0.1.2-alpha.50", "0.1.2-alpha.50.update-fixture"),
    ] {
        assert_eq!(update_fixture_version(current).unwrap(), next);
    }
    assert!(update_fixture_version("unknown").is_err());
}

#[test]
fn update_fixture_stamps_only_the_packages_of_the_workspace() {
    let manifest = "[workspace.package]\nversion = \"0.1.2\"\n\n[workspace.dependencies]\n\
                    dpi = \"0.1.2\"\nhyper-util = { version = \"0.1.21\" }\n\
                    yinz-core = { path = \"yinz-core\", version = \"0.1.2\" }\n\
                    yinz-terminal = { path = \"yinz-terminal\", version = \"0.1.2-alpha.31\" }\n\
                    vte = { path = \"vendor/vte\", version = \"0.15\" }\n";
    assert_eq!(
        stamp_update_fixture(manifest, "0.1.2", "0.1.3-update-fixture"),
        "[workspace.package]\nversion = \"0.1.3-update-fixture\"\n\n[workspace.dependencies]\n\
         dpi = \"0.1.2\"\nhyper-util = { version = \"0.1.21\" }\n\
         yinz-core = { path = \"yinz-core\", version = \"0.1.3-update-fixture\" }\n\
         yinz-terminal = { path = \"yinz-terminal\", version = \"0.1.3-update-fixture\" }\n\
         vte = { path = \"vendor/vte\", version = \"0.15\" }\n"
    );
    let lock = "version = 4\n\n[[package]]\nname = \"dpi\"\nversion = \"0.1.2\"\nsource = \
                \"registry\"\n\n[[package]]\nname = \"yinz-core\"\nversion = \"0.1.2\"\n";
    assert_eq!(
        stamp_update_fixture(lock, "0.1.2", "0.1.3-update-fixture"),
        "version = 4\n\n[[package]]\nname = \"dpi\"\nversion = \"0.1.2\"\nsource = \
         \"registry\"\n\n[[package]]\nname = \"yinz-core\"\nversion = \"0.1.3-update-fixture\"\n"
    );
}
