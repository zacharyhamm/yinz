use super::*;
#[test]
fn lua_urls_fail_before_aliases() {
    for url in [
        "old.lua",
        "/tmp/old.lua",
        "file:old.lua",
        "file:/tmp/old.lua",
        "https://example.com/old.lua",
        "https://example.com/old%2Elua",
    ] {
        assert!(parse_plugin_location(url, None)
            .unwrap_err()
            .to_string()
            .contains("Lua plugins are no longer supported"));
        assert!(run_plugin_or_alias_from_url(url, &None, None, None).is_err());
    }
}

#[test]
fn legacy_scheme_refused_before_alias_or_directory_resolution() {
    for value in [
        "old.scm",
        "old.sld/",
        "file:old.ss",
        "file:/tmp/old%2Escm",
        "yinz:old.scm",
    ] {
        for result in [
            run_plugin_or_alias_from_url(value, &None, None, None),
            run_plugin_or_alias_from_url_unresolved(value, &None),
        ] {
            assert!(result.unwrap_err().contains("plugin.kdl"), "{value}");
        }
    }
    assert!(run_plugin_from_url_unresolved("file:literal%2Escm", None).is_ok());
}

#[cfg(unix)]
#[test]
fn a_name_is_checked_by_its_text_alone() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("old.scm");
    std::fs::write(&script, "").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&script, &link).unwrap();
    let name = format!("file:{}", link.display());
    assert!(validate_selector(&name).is_err());
    assert!(validate_selector_text(&name).is_ok());
    for name in ["old.scm", "file:old.ss", "yinz:old.scm", "git://plugin"] {
        assert!(validate_selector_text(name).is_err(), "{name}");
    }
}
