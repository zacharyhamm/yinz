use super::*;

#[test]
fn offline_manifest_urls_and_aliases_use_the_same_search_order() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let name = format!(
        "check-{}",
        directory.path().file_name().unwrap().to_string_lossy()
    );
    let url = format!("file:{name}");
    let cwd = std::env::current_dir().unwrap();
    assert!(!cwd.join(&name).exists());
    let plugin =
        yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(&url, Some(cwd)).unwrap();
    let mut config = Config::default();
    config.plugins.aliases.insert("alias".into(), plugin);
    let mut targets = Targets {
        config: Some(&config),
        dir: Some(root.join("site")),
        bootstrap: Some(root.join("user")),
        data: &root,
    };
    let install = |base: &str| {
        let folder = root.join(base).join(&name);
        std::fs::create_dir_all(&folder).unwrap();
        let manifest = folder.join("plugin.kdl");
        std::fs::write(&manifest, "runner \"exec\"\ncommand \"/usr/bin/true\"").unwrap();
        RunPluginLocation::File(manifest)
    };
    let check = |targets: &Targets<'_>, expected| {
        for name in ["alias", &url] {
            let selected = targets.select(Some(name), None).unwrap().unwrap();
            assert_eq!(selected.location, expected, "{name}");
        }
    };
    for selector in ["alias", &url] {
        let Err(error) = targets.select(Some(selector), None) else {
            panic!("resolved missing plugin {selector}");
        };
        let message = format!("{error:#}");
        for base in ["user", "site"] {
            let candidate = root.join(base).join(&name);
            assert!(
                message.contains(&candidate.display().to_string()),
                "{message}"
            );
        }
    }
    let site = install("site");
    check(&targets, site.clone());
    check(&targets, install("user"));
    targets.bootstrap = None;
    check(&targets, site);
}
