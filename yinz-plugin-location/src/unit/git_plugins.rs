use super::*;
use yinz_layout_types::git_plugin::{GitPlugin, GitRevision};

#[test]
fn legacy_scheme_repository_entrypoints_are_rejected() {
    for extension in ["scm", "ss", "sld"] {
        let mut plugin = GitPlugin {
            repo: "/tmp/scheme-tools".into(),
            entrypoint: format!("src/main.{extension}").into(),
            revision: None,
        };
        assert!(git_plugin_from_descriptor(&plugin.descriptor())
            .unwrap_err()
            .contains("plugin.kdl"));
        plugin.entrypoint = format!("../main.{extension}").into();
        assert!(validate_git_plugin(&plugin).is_err());
    }
}

#[test]
fn git_plugin_descriptors_serialize_and_preserve_identity() {
    for repo in [
        "https://example.com/plugins.git?x=1&y=2",
        "git@example.com:team/plugins.git",
        "ssh://git@example.com/plugins.git",
        "/tmp/tools with spaces",
    ] {
        let revision = (!repo.starts_with('/')).then(|| GitRevision::Tag("release/one".into()));
        let plugin = GitPlugin {
            repo: repo.into(),
            entrypoint: "src/my panel/plugin.kdl".into(),
            revision,
        };
        let location = RunPluginLocation::Git(plugin.clone());
        assert_eq!(
            parse_plugin_location(&location.display(), None).unwrap(),
            location
        );
        assert_eq!(
            serde_json::from_str::<RunPluginLocation>(&serde_json::to_string(&location).unwrap())
                .unwrap(),
            location
        );
        assert_eq!(
            git_plugin_from_descriptor(&plugin.descriptor()).unwrap(),
            plugin
        );
    }
    for descriptor in [
        "git://plugin?repo=https%3A%2F%2Fexample.com%2Fp.git&branch=main&tag=v1",
        "git://plugin?repo=%2Ftmp%2Ftools&entrypoint=plugin.kdl&commit=abcdef0",
        "git://plugin?repo=ext%3A%3Abad",
        "git://plugin?repo=a&repo=b",
        "git://wrong?repo=a",
        "git://plugin?repo=a&entrypoint=%2Ftmp%2Fbad.scm",
    ] {
        assert!(
            parse_plugin_location(descriptor, None).is_err(),
            "{descriptor}"
        );
    }
}

#[test]
fn repository_paths_expand_and_saved_layouts_preserve_the_descriptor() {
    let mut plugin = GitPlugin {
        repo: "file:tools".into(),
        entrypoint: "plugin.kdl".into(),
        revision: None,
    };
    resolve_repository_path(&mut plugin, std::path::Path::new("")).unwrap();
    assert_eq!(plugin.repo, "tools");
    resolve_repository_path(&mut plugin, std::path::Path::new("/config")).unwrap();
    assert_eq!(plugin.repo, "/config/tools");
    let mut home = plugin.clone();
    home.repo = "~/src/tools".into();
    resolve_repository_path(&mut home, std::path::Path::new("/config")).unwrap();
    assert!(std::path::Path::new(&home.repo).is_absolute());
    assert!(!home.repo.contains('~'));
}

fn git(repo: &str, entrypoint: &str, revision: Option<GitRevision>) -> GitPlugin {
    GitPlugin {
        repo: repo.into(),
        entrypoint: entrypoint.into(),
        revision,
    }
}

/// Pins the url-based descriptor parser: these results were recorded from the `Url::parse`
/// implementation before it moved out of the layout types.
#[test]
fn git_plugin_descriptor_parsing_matches_the_recorded_url_behaviour() {
    let tools = || git("/tmp/tools", "plugin.kdl", None);
    let cases: [(&str, Result<GitPlugin, &str>); 22] = [
        ("git://plugin?repo=%2Ftmp%2Ftools&entrypoint=plugin.kdl", Ok(tools())),
        ("GIT://plugin?repo=%2Ftmp%2Ftools&entrypoint=plugin.kdl", Ok(tools())),
        (
            "git://PLUGIN?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "git://plugin/?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "git://u@plugin?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "git://u:p@plugin?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "git://plugin:9418?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "git://plugin?repo=%2Ftmp%2Ftools#x",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "git://wrong?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        (
            "https://plugin?repo=%2Ftmp%2Ftools",
            Err("invalid Git plugin descriptor"),
        ),
        ("not a descriptor", Err("invalid Git plugin descriptor")),
        (
            "git://plugin?repo=a&repo=b",
            Err("unknown or duplicate Git plugin property"),
        ),
        (
            "git://plugin?repo=%2Ftmp%2Ftools&entrypoint=a.scm&entrypoint=b.scm",
            Err("unknown or duplicate Git plugin property"),
        ),
        (
            "git://plugin?repo=https%3A%2F%2Fexample.com%2Fp.git&branch=main&tag=v1",
            Err("unknown or duplicate Git plugin property"),
        ),
        (
            "git://plugin?repo=%2Ftmp%2Ftools&color=red",
            Err("unknown or duplicate Git plugin property"),
        ),
        (
            "git://plugin?entrypoint=main.scm",
            Err("Git plugin requires repo"),
        ),
        ("git://plugin", Err("Git plugin requires repo")),
        (
            "git://plugin?repo=%2Ftmp%2Ftools+here&entrypoint=src%2Fmy+panel/plugin.kdl",
            Ok(git("/tmp/tools here", "src/my panel/plugin.kdl", None)),
        ),
        (
            "git://plugin?repo=https%3A%2F%2Fexample.com%2Fp.git&entrypoint=plugin.kdl&commit=ABCDEF0",
            Ok(git(
                "https://example.com/p.git",
                "plugin.kdl",
                Some(GitRevision::Commit("ABCDEF0".into())),
            )),
        ),
        (
            "git://plugin?repo=%2Ftmp%2Ftools&entrypoint=plugin.kdl&commit=abcdef0",
            Err("local repositories cannot select a branch, tag or commit"),
        ),
        (
            "git://plugin?repo=ext%3A%3Abad",
            Err("invalid SSH Git remote"),
        ),
        (
            "git://plugin?repo=a&entrypoint=%2Ftmp%2Fbad.scm",
            Err(crate::git_plugin::INVALID_ENTRYPOINT),
        ),
    ];
    for (descriptor, expected) in cases {
        assert_eq!(
            git_plugin_from_descriptor(descriptor),
            expected,
            "{descriptor}"
        );
    }
}

/// Pins the url-based remote check in Git plugin validation.
#[test]
fn git_remote_validation_matches_the_recorded_url_behaviour() {
    let cases: [(&str, Result<(), &str>); 17] = [
        ("https://example.com/p.git", Ok(())),
        ("http://example.com/p.git", Ok(())),
        ("ssh://git@example.com/p.git", Ok(())),
        ("ssh://git@example.com:2222/p.git", Ok(())),
        ("git://example.com/p.git", Ok(())),
        ("HTTPS://Example.com/p.git", Ok(())),
        ("ftp://example.com/p.git", Err("unsupported Git transport")),
        ("file://example.com/p.git", Err("unsupported Git transport")),
        ("ssh:///p.git", Err("unsupported Git transport")),
        ("https:///p.git", Ok(())),
        ("ssh://@/p.git", Err("invalid Git remote")),
        ("https://müller.de/p.git", Ok(())),
        ("https://exa mple.com/p.git", Err("invalid Git remote")),
        ("git@example.com:team/p.git", Ok(())),
        ("ext::bad", Err("invalid SSH Git remote")),
        (":x", Err("invalid SSH Git remote")),
        ("", Err("repo must be a nonempty path or Git remote")),
    ];
    for (repo, expected) in cases {
        assert_eq!(
            validate_git_plugin(&git(repo, "plugin.kdl", None)),
            expected,
            "{repo}"
        );
    }
}

/// The url-derived error variants keep their rendered text.
#[test]
fn plugin_location_url_errors_keep_their_messages() {
    let message = |location: &str| {
        parse_plugin_location(location, None)
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        message("my-plugin"),
        "Failed to parse url: RelativeUrlWithoutBase"
    );
    assert_eq!(message("ssh://@/x"), "Failed to parse url: EmptyHost");
    assert_eq!(
        message("https://exa mple.com"),
        "Failed to parse url: IdnaError"
    );
    assert_eq!(
        message("Custom:Thing"),
        "Only 'file:', 'yinz:' and 'git://plugin' locations are supported for plugin lookup. \
         'custom:Thing' does not match any of them."
    );
    assert_eq!(
        message("SSH://Host/x"),
        "Only 'file:', 'yinz:' and 'git://plugin' locations are supported for plugin lookup. \
         'ssh://Host/x' does not match any of them."
    );
    assert_eq!(
        message("https://Example.com"),
        "remote plugins are not supported ('https://example.com/'): load a local plugin with \
         file:<path>"
    );
    let mut remote_file = git("file://remotehost/tools", "plugin.kdl", None);
    assert_eq!(
        resolve_repository_path(&mut remote_file, std::path::Path::new("/config"))
            .unwrap_err()
            .to_string(),
        "Invalid repository plugin: file URLs must refer to the local machine"
    );
    let mut bad_file = git("file://exa mple/tools", "plugin.kdl", None);
    assert_eq!(
        resolve_repository_path(&mut bad_file, std::path::Path::new("/config"))
            .unwrap_err()
            .to_string(),
        "Failed to parse url: IdnaError"
    );
}

#[test]
fn manifest_location_descriptors() {
    assert!(git_plugin_from_descriptor("git://plugin?repo=.%2Ftools")
        .unwrap_err()
        .contains("main.scm"));
    let omitted = git("./tools", "plugin.kdl", None);
    for name in ["plugin.kdl", "a b&c=?%/plugin.kdl"] {
        let plugin = GitPlugin {
            entrypoint: name.into(),
            ..omitted.clone()
        };
        assert_eq!(
            git_plugin_from_descriptor(&plugin.descriptor()).unwrap(),
            plugin
        );
    }
    for name in [
        "",
        "tools",
        "Plugin.kdl",
        "plugin.kdl/",
        "plugin.kdl/.",
        "../plugin.kdl",
        "/plugin.kdl",
        "notplugin.kdl",
    ] {
        let plugin = GitPlugin {
            entrypoint: name.into(),
            ..omitted.clone()
        };
        assert!(
            git_plugin_from_descriptor(&plugin.descriptor()).is_err(),
            "{name}"
        );
    }
}

#[test]
fn legacy_scheme_selector_checks_the_entrypoint_only() {
    for extension in ["scm", "ss", "sld"] {
        let mut plugin = git(
            "https://example.com/p.git",
            "plugin.kdl",
            Some(GitRevision::Branch(format!("release.{extension}"))),
        );
        let descriptor = plugin.descriptor();
        validate_pane_tab(&descriptor, &PluginAliases::default()).unwrap();
        run_plugin_from_url(&descriptor).unwrap();
        plugin.entrypoint = format!("old.{extension}").into();
        plugin.revision = Some(GitRevision::Tag("valid".into()));
        assert!(validate_selector(&plugin.descriptor()).is_err());
        let mut aliases = PluginAliases::default();
        aliases.aliases.insert(
            "panel".into(),
            RunPlugin {
                location: RunPluginLocation::Git(plugin),
                ..Default::default()
            },
        );
        assert!(validate_pane_tab("panel", &aliases).is_err());
    }
}
