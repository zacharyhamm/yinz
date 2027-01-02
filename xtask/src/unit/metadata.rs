use super::*;
use serde_json::json;
use std::fs;

/// Every library with all its allowed edges, and Agent with its authoring dev-dependency.
fn allowed_workspace() -> Value {
    json!({
        "packages": LIBRARY_DEPENDENCIES.iter().map(|(name, allowed)| json!({
            "id": name, "name": name,
            "dependencies": allowed.iter().map(|target| {
                let dev_only = DEV_ONLY_DEPENDENCIES
                    .iter()
                    .any(|(source, targets)| source == name && targets.contains(target));
                json!({"name": target, "kind": if dev_only { json!("dev") } else { json!(null) }, "target": null})
            }).collect::<Vec<_>>()
        })).collect::<Vec<_>>(),
        "workspace_members": LIBRARY_DEPENDENCIES.iter().map(|(name, _)| name).collect::<Vec<_>>()
    })
}

#[test]
fn boundaries_cover_all_dependency_kinds_targets_and_aliases() {
    let mut metadata = allowed_workspace();
    validate_dependency_boundaries(&metadata).unwrap();
    // Members `LIBRARY_DEPENDENCIES` does not list, including the composition root, which may
    // depend on the root-only crates under every kind and target.
    let root_dependencies: Vec<_> = ROOT_ONLY_DEPENDENCIES
        .iter()
        .flat_map(|target| {
            [json!(null), json!("build"), json!("dev")]
                .into_iter()
                .flat_map(move |kind| {
                    [json!(null), json!("cfg(unix)")].into_iter().map(
                        move |platform| json!({"name": target, "kind": kind, "target": platform}),
                    )
                })
        })
        .collect();
    for (name, dependencies) in [
        (COMPOSITION_ROOT, root_dependencies),
        ("yinz-server", vec![]),
        ("yinz-client", vec![]),
        ("yinz-integration-tests", vec![]),
    ] {
        metadata["packages"].as_array_mut().unwrap().push(json!({
            "id": name, "name": name, "dependencies": dependencies
        }));
        metadata["workspace_members"]
            .as_array_mut()
            .unwrap()
            .push(json!(name));
    }
    validate_dependency_boundaries(&metadata).unwrap();
    for (source, destination) in [
        ("yinz-types", "yinz-cli"),
        ("yinz-core", "yinz-types"),
        ("yinz-core", "yinz-agent-types"),
        ("yinz-agent-types", "yinz-types"),
        // The layout crate reaching up to the shared session, update, web and render models.
        ("yinz-layout-types", "yinz-types"),
        ("yinz-core", "yinz-layout-types"),
        ("yinz-agent-types", "yinz-layout-types"),
        ("yinz-core", "yinz-plugin-types"),
        ("yinz-agent-types", "yinz-plugin-types"),
        ("yinz-layout-types", "yinz-plugin-types"),
        ("yinz-plugin-types", "yinz-types"),
        ("yinz-plugin-location", "yinz-types"),
        ("yinz-key-codec", "yinz-agent-types"),
        ("yinz-terminal-graphics", "yinz-agent-types"),
        ("yinz-errors", "yinz-types"),
        ("yinz-tile", "yinz-runtime"),
        ("yinz-tile-markdown", "yinz-types"),
        ("yinz-key-codec", "yinz-types"),
        ("yinz-terminal-graphics", "yinz-types"),
        ("yinz-terminal", "yinz-ipc"),
        ("yinz-bus", "yinz-routing"),
        ("yinz-bus", "yinz-terminal"),
        ("yinz-bus", "yinz-server-os"),
        ("yinz-bus", "yinz-process"),
        ("yinz-process-api", "yinz-process"),
        ("yinz-process-api", "yinz-bus"),
        ("yinz-panes", "yinz-server-os"),
        ("yinz-routing", "yinz-server-os"),
        ("yinz-plugin-host", "yinz-server-os"),
        ("yinz-server", "yinz-server-os"),
        ("yinz-client", "yinz-server-os"),
        ("yinz-integration-tests", "yinz-server-os"),
        ("yinz-panes", "yinz-routing"),
        ("yinz-panes", "yinz-tab"),
        ("yinz-tab", "yinz-routing"),
        ("yinz-tab", "yinz-server-os"),
        ("yinz-routing", "yinz-plugin-host"),
        ("yinz-routing", "yinz-server"),
        ("yinz-routing", "yinz-panes"),
    ] {
        let index = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .position(|p| p["name"] == source)
            .unwrap();
        let original = metadata["packages"][index]["dependencies"].clone();
        let dev_exception = ROOT_ONLY_DEV_EXCEPTIONS.contains(&(source, destination));
        for kind in [json!(null), json!("build"), json!("dev")] {
            for target in [json!(null), json!("cfg(target_family = \"wasm\")")] {
                metadata["packages"][index]["dependencies"] = json!([{
                    "name": destination, "rename": "innocent_alias", "optional": true,
                    "kind": kind, "target": target
                }]);
                let result = validate_dependency_boundaries(&metadata);
                if dev_exception && kind == "dev" {
                    result.unwrap();
                    continue;
                }
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains(&format!("{source} may not depend on {destination}")));
            }
        }
        metadata["packages"][index]["dependencies"] = original;
    }

    // Exercise these contracts even if either entry is removed from the table.
    let dev_only_edges: BTreeSet<_> = DEV_ONLY_DEPENDENCIES
        .iter()
        .flat_map(|&(source, targets)| {
            targets
                .iter()
                .map(move |&destination| (source, destination))
        })
        .chain([("yinz-plugin-protocol", "yinz-test-support")])
        .collect();
    for (source, destination) in dev_only_edges {
        let index = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .position(|p| p["name"] == source)
            .unwrap();
        let original = metadata["packages"][index]["dependencies"].clone();
        metadata["packages"][index]["dependencies"] =
            json!([{"name": destination, "kind": "dev", "target": null}]);
        validate_dependency_boundaries(&metadata).unwrap();
        for kind in [json!(null), json!("build")] {
            metadata["packages"][index]["dependencies"] =
                json!([{"name": destination, "kind": kind, "target": null}]);
            assert!(validate_dependency_boundaries(&metadata)
                .unwrap_err()
                .to_string()
                .contains(&format!(
                    "{source} may depend on {destination} only as a dev-dependency"
                )));
        }
        metadata["packages"][index]["dependencies"] = original;
    }
}

/// Includes edges that once shipped test helpers in the release binary.
#[test]
fn test_only_features_are_enabled_only_from_dev_dependencies() {
    let mut metadata = allowed_workspace();
    metadata["packages"].as_array_mut().unwrap().push(json!({
        "id": COMPOSITION_ROOT, "name": COMPOSITION_ROOT, "dependencies": []
    }));
    metadata["workspace_members"]
        .as_array_mut()
        .unwrap()
        .push(json!(COMPOSITION_ROOT));
    for (source, destination) in [
        ("yinz-cli", "yinz-types"),
        ("yinz-ipc", "yinz-types"),
        ("yinz-plugin-host", "yinz-plugin-authoring"),
        ("yinz-plugin-host", "project-data"),
        ("yinz-tab", "yinz-panes"),
        ("yinz-screen", "yinz-panes"),
        ("yinz-screen", "yinz-tab"),
        (COMPOSITION_ROOT, "yinz-types"),
    ] {
        let index = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .position(|p| p["name"] == source)
            .unwrap();
        let original = metadata["packages"][index]["dependencies"].clone();
        for (kind, feature) in [
            (json!("dev"), "test-support"),
            (json!(null), "unrelated"),
            (json!("build"), "unrelated"),
        ] {
            metadata["packages"][index]["dependencies"] = json!([{
                "name": destination, "kind": kind, "target": null, "features": [feature]
            }]);
            validate_dependency_boundaries(&metadata).unwrap();
        }
        for kind in [json!(null), json!("build")] {
            for target in [json!(null), json!("cfg(unix)")] {
                metadata["packages"][index]["dependencies"] = json!([{
                    "name": destination, "rename": "innocent_alias", "optional": true,
                    "kind": kind, "target": target, "features": ["unrelated", "test-support"]
                }]);
                assert!(validate_dependency_boundaries(&metadata)
                    .unwrap_err()
                    .to_string()
                    .contains(&format!(
                        "{source} may enable {destination}'s test-support feature only from \
                             a dev-dependency"
                    )));
            }
        }
        metadata["packages"][index]["dependencies"] = original;
    }
}

#[test]
fn engine_free_crates_reject_engines_directly_and_through_workspace_crates() {
    let allowed = allowed_workspace();
    const AUTHORING: &str = "yinz-plugin-authoring";
    for (source, destination, kind, rejected_for) in [
        (AUTHORING, "wasmi", "dev", Some(AUTHORING)),
        (AUTHORING, "v8", "normal", Some(AUTHORING)),
        (AUTHORING, "wasmi_wasi", "normal", Some(AUTHORING)),
        (AUTHORING, "yinz-steel", "dev", Some(AUTHORING)),
        (AUTHORING, "steel-core", "normal", Some(AUTHORING)),
        ("yinz-types", "yinz-steel", "normal", Some("project-store")),
        ("yinz-runtime", "steel-core", "build", Some("project-store")),
        ("yinz-runtime", "deno_ast", "build", Some("project-store")),
        ("yinz-types", "yinz-bus", "normal", Some("project-store")),
        ("yinz-config", "yinz-steel", "dev", Some("yinz-config")),
        ("yinz-builtins", "yinz-steel", "dev", Some("yinz-builtins")),
        // A dependency's dev-dependencies are not built.
        ("yinz-runtime", "deno_core", "dev", None),
    ] {
        let mut metadata = allowed.clone();
        let package = metadata["packages"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|p| p["name"] == source)
            .unwrap();
        package["dependencies"].as_array_mut().unwrap().push(json!({
            "name": destination, "rename": "innocent_alias", "optional": true,
            "kind": if kind == "normal" { json!(null) } else { json!(kind) },
            "target": "cfg(unix)"
        }));
        let workspace: Vec<_> = metadata["packages"].as_array().unwrap().iter().collect();
        let result = validate_engine_free(&workspace);
        match rejected_for {
            Some(root) => assert!(
                result.unwrap_err().to_string().contains(&format!(
                    "{root} may not build {destination}, a dependency of {source}"
                )),
                "{source} -> {destination} ({kind})"
            ),
            None => result.unwrap(),
        }
    }
}

// A new member can silently opt out of every lint simply by omitting this table.
// The Cargo lint for missing inheritance cannot itself be inherited in that case.
#[test]
fn every_workspace_package_inherits_the_workspace_lints() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let metadata = get_cargo_metadata(&sh).unwrap();
    for package in workspace_packages(&metadata).unwrap() {
        let path = package["manifest_path"].as_str().unwrap();
        let manifest: toml::Table = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(
            manifest
                .get("lints")
                .and_then(|v| v.get("workspace"))
                .and_then(toml::Value::as_bool),
            Some(true),
            "{path} must inherit workspace lints with [lints] workspace = true",
        );
    }
}

// The workspace only denies unsafe code, which an `expect` overrides. See docs/UNSAFE.md.
#[test]
fn every_crate_root_without_unsafe_code_forbids_it() {
    // These roots have unsafe code, some only in tests or test support.
    const UNSAFE: [&str; 10] = [
        "yinz-config/src/lib.rs",
        "yinz-display/src/lib.rs",
        "yinz-integration-tests/src/lib.rs",
        "yinz-integration-tests/tests/new_agent_modal.rs",
        "yinz-native-terminal/src/lib.rs",
        "yinz-plugin-protocol/src/lib.rs",
        "yinz-plugin-protocol/src/unit/supervisor_native.rs",
        "yinz-plugin-sdk/src/lib.rs",
        "yinz-process/src/lib.rs",
        "yinz-server/tests/remote_pane_ssh.rs",
    ];
    let sh = Shell::new().unwrap();
    let root = crate::project_root();
    let _dir = sh.push_dir(&root);
    let metadata = get_cargo_metadata(&sh).unwrap();
    let mut found = BTreeSet::new();
    for package in workspace_packages(&metadata).unwrap() {
        // The crate for unsafe code.
        if package["name"] == "yinz-sys" {
            continue;
        }
        for target in package["targets"].as_array().unwrap() {
            let path = Path::new(target["src_path"].as_str().unwrap());
            let source = fs::read_to_string(path).unwrap();
            if !source.lines().any(|line| line == "#![forbid(unsafe_code)]") {
                let path = path.strip_prefix(&root).unwrap();
                found.insert(path.to_str().unwrap().to_owned());
            }
        }
    }
    assert_eq!(found, UNSAFE.map(str::to_owned).into());
}

#[test]
fn http_clients_do_not_inherit_openssl_from_the_binary() {
    let mut workspace = allowed_workspace();
    let dependency = json!({"name": "isahc", "features": ["http2"]});
    workspace["packages"][0]["dependencies"]
        .as_array_mut()
        .unwrap()
        .push(dependency);
    let error = validate_dependency_boundaries(&workspace).unwrap_err();
    assert!(error.to_string().contains("static-ssl"), "{error}");
    workspace["packages"][0]["dependencies"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["features"] = json!(["http2", "static-ssl"]);
    validate_dependency_boundaries(&workspace).unwrap();
}

#[test]
fn current_workspace_respects_dependency_boundaries() {
    check_dependency_boundaries(&Shell::new().unwrap(), &crate::project_root()).unwrap();
}

#[test]
fn resolved_yinz_config_graph_is_engine_free() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let root = "yinz-config";
    let query = dependency_tree_command(&sh, &cargo, root, "normal,build,dev");
    let tree = query
        .read()
        .context("Failed to resolve the yinz-config dependency graph")
        .unwrap();
    let command: std::process::Command = query.into();
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            "tree",
            "--locked",
            "-p",
            "yinz-config",
            "--edges",
            "normal,build,dev",
            "--target",
            "all",
            "--prefix",
            "none",
            "--format",
            "{p}",
            "--color",
            "never",
        ]
    );
    validate_resolved_graph(root, &tree, "engine-free dependency graph", ENGINES).unwrap();
}

#[test]
fn resolved_yinz_plugin_protocol_graph_is_engine_free() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let root = "yinz-plugin-protocol";
    let metadata = get_cargo_metadata(&sh).unwrap();
    let protocol = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == root)
        .unwrap();
    let declared = protocol["dependencies"].as_array().unwrap();
    // Only these opt-in features make the protocol link system-call crates. What the SDK links
    // for its stdio transport is in resolved_yinz_plugin_sdk_graph_is_engine_free.
    const SYSTEM: [&str; 3] = ["libc", "nix", "rustix"];
    let system: Vec<_> = declared
        .iter()
        .filter(|dep| SYSTEM.iter().any(|name| dep["name"] == *name) && dep["kind"].is_null())
        .collect();
    assert_eq!(system.len(), SYSTEM.len(), "{system:?}");
    for dep in system {
        assert_eq!(dep["optional"], true, "{dep}");
        assert_eq!(dep["rename"], Value::Null, "{dep}");
        assert_eq!(
            dep["target"],
            "cfg(any(target_os = \"linux\", target_os = \"macos\"))"
        );
    }
    assert_eq!(
        protocol["features"],
        json!({
            "process-supervisor": ["dep:libc", "dep:nix", "dep:rustix"],
            "test-support": ["dep:nix"],
            "schema": ["dep:schemars", "yinz-types/schema"],
        })
    );
    for name in ["tempfile", "yinz-test-support"] {
        let deps: Vec<_> = declared.iter().filter(|dep| dep["name"] == name).collect();
        let [dep] = deps.as_slice() else {
            panic!("expected exactly one declared {name} dependency, got {deps:?}");
        };
        assert_eq!(dep["kind"], "dev");
        assert_eq!(dep["uses_default_features"], false);
    }

    for (mode, flags, expected_features) in [
        ("default features", &[][..], ""),
        ("no default features", &["--no-default-features"][..], ""),
        ("schema", &["--features", "schema"][..], "schema"),
        (
            "test support",
            &["--no-default-features", "--features", "test-support"][..],
            "test-support",
        ),
        (
            "process supervisor",
            &["--no-default-features", "--features", "process-supervisor"][..],
            "process-supervisor",
        ),
        (
            "process supervisor and test support",
            &[
                "--no-default-features",
                "--features",
                "process-supervisor,test-support",
            ][..],
            "process-supervisor,test-support",
        ),
    ] {
        // Offline verification sets CARGO_NET_OFFLINE for the test invocation.
        let query = dependency_tree_command(&sh, &cargo, root, "normal,build,dev").args(flags);
        let tree = query
            .read()
            .with_context(|| format!("Failed to resolve the {root} dependency graph with {mode}"))
            .unwrap();
        let command = std::process::Command::from(query);
        assert!(
            !command.get_args().any(|arg| arg == "--offline"),
            "{mode} graph query must inherit the caller's Cargo network policy"
        );
        validate_resolved_graph(
            root,
            &tree,
            &format!("engine-free dependency graph with {mode}"),
            ENGINES,
        )
        .unwrap();

        let format = "{p}\t{f}";
        let direct = cmd!(
            sh,
            "{cargo} tree --locked -p {root} --edges normal,build --depth 1 --prefix none --format {format} --color never"
        )
        .args(flags)
        .read()
        .with_context(|| format!("Failed to resolve direct {root} dependencies with {mode}"))
        .unwrap();
        let mut lines = direct.lines();
        let root_line = lines.next().unwrap();
        assert_eq!(root_line.split_whitespace().next(), Some(root));
        assert_eq!(
            root_line
                .split_once('\t')
                .map_or("", |(_, features)| features),
            expected_features,
            "{mode}"
        );
        let linked: Vec<_> = lines
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| SYSTEM.contains(name))
            .collect();
        let expected: &[&str] = if cfg!(not(any(target_os = "linux", target_os = "macos"))) {
            &[]
        } else if expected_features.contains("process-supervisor") {
            &SYSTEM
        } else if expected_features.contains("test-support") {
            &["nix"]
        } else {
            &[]
        };
        assert_eq!(linked, expected, "{mode}");
    }
}

/// The lockfile and `--target all` both list ring, which quinn-proto declares for other targets,
/// so this resolves each supported target by itself.
#[test]
fn tunnel_builds_only_the_aws_lc_rs_crypto_provider() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let format = "{p}";
    for triple in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "aarch64-apple-darwin",
    ] {
        // The root package is the shipped binary, whose other dependencies must not add ring either.
        for root in ["yinz-tunnel", "yinz"] {
            let tree = cmd!(
                sh,
                "{cargo} tree --locked -p {root} --edges normal,build --target {triple} --prefix none --format {format} --color never"
            )
            .read()
            .unwrap();
            assert!(
                tree.lines().any(|line| line.starts_with("aws-lc-rs ")),
                "{root} on {triple}"
            );
            validate_resolved_graph(root, &tree, &format!("{triple} graph"), &["ring"]).unwrap();
        }
    }
}

#[test]
fn plugin_graph_matches_exact_package_names() {
    let root = "yinz-tile-markdown";
    let clean = "yinz-tile-markdown v1.0.0 (/repo)\nyinz-tile v1.0.0\ntokio-util v0.7.0\nnix-extra v1.0.0\n";
    validate_plugin_graph(root, clean).unwrap();
    for name in [
        "tokio",
        "log4rs",
        "kdl",
        "nix",
        "yinz-runtime",
        "yinz-agent-runtime",
        "yinz-plugin-authoring",
        "yinz-project-config",
    ] {
        let tree = format!("{clean}{name} v0.1.0\n{name} v0.2.0 (*)\n");
        assert_eq!(
            validate_plugin_graph(root, &tree).unwrap_err().to_string(),
            format!("{root} plugin dependency graph contains forbidden packages: {name}")
        );
    }
    assert!(validate_plugin_graph(root, "yinz-tile v1.0.0")
        .unwrap_err()
        .to_string()
        .contains("did not list yinz-tile-markdown"));
}

#[test]
fn plugin_boundary_rejects_transitive_dependency_enabled_by_markdown() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let members: Vec<_> = LIBRARY_DEPENDENCIES.iter().map(|(name, _)| name).collect();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[workspace]\nresolver = \"3\"\nmembers = {members:?}\nexclude = [\"vendor/tokio\"]\n"
        ),
    )
    .unwrap();
    let write_manifest = |dir: &str, name: &str, sections: &str| {
        fs::write(
            root.join(dir).join("Cargo.toml"),
            format!(
                "[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2024\"\n{sections}"
            ),
        )
        .unwrap();
    };
    for (dir, name) in members
        .into_iter()
        .map(|&name| (name, name))
        .chain([("vendor/tokio", "tokio")])
    {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
        write_manifest(dir, name, "");
    }
    write_manifest(
        "yinz-tile",
        "yinz-tile",
        r#"[features]
fixture-host = ["dep:innocent_alias"]

[dependencies]
innocent_alias = { package = "tokio", path = "../vendor/tokio", optional = true }
"#,
    );
    let sh = Shell::new().unwrap();
    let cargo = crate::cargo().unwrap();
    for forbidden in [false, true] {
        let features = if forbidden {
            r#", features = ["fixture-host"]"#
        } else {
            ""
        };
        write_manifest(
            "yinz-tile-markdown",
            "yinz-tile-markdown",
            &format!(
                r#"[dependencies]
yinz-tile = {{ path = "../yinz-tile"{features} }}
"#
            ),
        );

        {
            let _dir = sh.push_dir(root);
            cmd!(sh, "{cargo} generate-lockfile --offline")
                .run()
                .unwrap();
            validate_dependency_boundaries(&get_cargo_metadata(&sh).unwrap()).unwrap();
        }
        let result = check_dependency_boundaries(&sh, root);
        if forbidden {
            assert_eq!(
                result.unwrap_err().to_string(),
                "yinz-tile-markdown plugin dependency graph contains forbidden packages: tokio"
            );
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn vendored_parser_is_not_a_yinz_dependency_layer() {
    let mut metadata = allowed_workspace();
    metadata["workspace_root"] = json!("/repo");
    metadata["workspace_members"]
        .as_array_mut()
        .unwrap()
        .push(json!("vte"));
    metadata["packages"].as_array_mut().unwrap().push(json!({
        "id": "vte", "name": "vte", "manifest_path": "/repo/vendor/vte/Cargo.toml", "dependencies": []
    }));
    let graphics = metadata["packages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|package| package["name"] == "yinz-terminal-graphics")
        .unwrap();
    graphics["dependencies"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "name": "vte", "kind": "dev", "target": null
        }));
    validate_dependency_boundaries(&metadata).unwrap();
}

const SUPERVISOR_OS: &str = r#"any(target_os="linux",target_os="macos")"#;
// Check the attribute at the actual declaration. A successful Cargo tree
// cannot prove that the selected Rust modules exist on that target.
fn declaration(source: &str, item: &str, predicate: &str) {
    let compact: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(str::split_whitespace)
        .collect();
    let item = item.replace(' ', "");
    assert_eq!(compact.matches(&item).count(), 1, "{item}");
    let before = compact.split_once(&item).unwrap().0;
    let before = if predicate.is_empty() {
        before
    } else {
        before
            .strip_suffix(&format!("#[cfg({predicate})]"))
            .unwrap_or_else(|| panic!("missing cfg({predicate}) on {item}"))
    };
    assert!(!before.ends_with(']'), "unexpected attribute on {item}");
}

fn runner_sources() {
    let root = crate::project_root().join("yinz-plugin-host/src/plugin_process");
    let client = fs::read_to_string(root.join("client.rs")).unwrap();
    let unix = fs::read_to_string(root.join("client/unix.rs")).unwrap();
    let attached = fs::read_to_string(root.join("client/attached.rs")).unwrap();
    let protocol =
        fs::read_to_string(crate::project_root().join("yinz-plugin-protocol/src/lib.rs")).unwrap();
    declaration(&client, "pub(crate) use transport::Process;", "");
    declaration(&client, "pub struct WorkerRuntime {", "");
    for item in ["mod attached;", "use attached as transport;"] {
        declaration(&client, item, SUPERVISOR_OS);
    }
    declaration(
        &client,
        "mod unix;",
        &format!("any(test,not({SUPERVISOR_OS}))"),
    );
    declaration(
        &client,
        "use unix as transport;",
        &format!("not({SUPERVISOR_OS})"),
    );
    for item in ["pub mod supervisor;", "pub mod exchange;"] {
        declaration(
            &protocol,
            item,
            &format!(r#"all(feature="process-supervisor",{SUPERVISOR_OS})"#),
        );
    }
    assert!(attached.contains("FrameExchange::spawn_ordered"));
    for source in [&unix, &client] {
        for prefix in ["exchange::", "supervisor::", "::exchange", "::supervisor"] {
            assert!(!source.contains(prefix), "shared process import {prefix}");
        }
    }
}

#[test]
fn runner_transport_target_boundary() {
    runner_sources();
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    for (triple, os, attached) in [
        ("x86_64-unknown-linux-gnu", "linux", true),
        ("aarch64-apple-darwin", "macos", true),
        ("x86_64-unknown-freebsd", "freebsd", false),
    ] {
        let cfg = cmd!(sh, "rustc --print cfg --target {triple}")
            .read()
            .unwrap();
        assert!(cfg.lines().any(|line| line == "unix"));
        assert!(cfg
            .lines()
            .any(|line| line == format!("target_os=\"{os}\"")));
        let tree = |package: &str, edges: &str, flags: &[&str]| {
            let format = "{p}\t{f}";
            let output=cmd!(sh,"{cargo} tree --locked -p {package} --target {triple} --edges {edges} --depth 1 --prefix depth --format {format} --color never")
                .args(flags).read().unwrap();
            output
                .lines()
                .map(|line| line.trim_end_matches(" (*)").trim_end().to_owned())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let protocol = "yinz-plugin-protocol";
        for edges in ["normal", "normal,dev"] {
            let rows = tree("yinz-plugin-host", edges, &[]);
            let direct: Vec<_> = rows
                .iter()
                .filter(|row| row.starts_with("1yinz-plugin-protocol "))
                .collect();
            assert_eq!(direct.len(), 1, "{triple} {edges}");
            let mut features = vec!["process-supervisor"];
            if edges == "normal,dev" {
                features.push("test-support");
            }
            assert_eq!(
                direct[0].split_once('\t').map_or("", |(_, f)| f),
                features.join(","),
                "{triple} {edges}"
            );
        }
        for feature in [None, Some("process-supervisor"), Some("test-support")] {
            let rows = match feature {
                Some(name) => tree(protocol, "normal", &["--features", name]),
                None => tree(protocol, "normal", &[]),
            };
            let root = rows
                .iter()
                .find(|row| row.starts_with("0yinz-plugin-protocol "))
                .unwrap();
            assert_eq!(
                root.split_once('\t').map_or("", |(_, f)| f),
                feature.unwrap_or_default()
            );
            for (name, features) in [
                ("libc", &["process-supervisor"][..]),
                ("nix", &["process-supervisor", "test-support"]),
                ("rustix", &["process-supervisor"]),
            ] {
                assert_eq!(
                    rows.iter().any(|row| row.starts_with(&format!("1{name} "))),
                    attached && feature.is_some_and(|feature| features.contains(&feature)),
                    "{triple} {feature:?} {name}"
                );
            }
        }
    }
}

#[test]
fn v1_runner_is_test_only() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let metadata = get_cargo_metadata(&sh).unwrap();
    for (package, name, kind) in [
        ("yinz-plugin-protocol", "v1_runner", "bin"),
        ("yinz-plugin-sdk", "sdk_runner", "bin"),
    ] {
        let pkg = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == package)
            .unwrap();
        let target = pkg["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        assert_eq!(target["kind"], json!([kind]));
        assert_eq!(target["required-features"], json!(["test-support"]));
        assert_eq!(target["test"], false);
        assert!(target["src_path"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/src/unit/{name}.rs")));
    }
    let cargo = crate::cargo().unwrap();
    let format = "{p}:{f}";
    let tree = cmd!(
        sh,
        "{cargo} tree --locked --offline -p yinz --edges normal --format {format}"
    )
    .read()
    .unwrap();
    assert!(!tree.lines().any(|l| (l.contains("yinz-steel v")
        || l.contains("yinz-plugin-protocol v"))
        && l.contains("test-support")));
}

fn normal_workspace_edges(deps: &[Value], paths: &[(&str, bool)]) -> bool {
    deps.len() == paths.len()
        && paths.iter().all(|(name, optional)| {
            deps.iter()
                .any(|d| workspace_edge(d, name, None, *optional, false, &[]))
        })
}

fn workspace_edge(
    dep: &Value,
    name: &str,
    kind: Option<&str>,
    optional: bool,
    default_features: bool,
    features: &[&str],
) -> bool {
    dep["name"] == name
        && dep["path"].as_str().map(Path::new) == Some(crate::project_root().join(name).as_path())
        && dep["kind"] == json!(kind)
        && ["target", "rename", "source", "registry"]
            .iter()
            .all(|key| dep[*key].is_null())
        && dep["optional"] == optional
        && dep["uses_default_features"] == default_features
        && dep["features"] == json!(features)
}

const SDK_FORBIDDEN_PACKAGES: &[&str] = &[
    "yinz",
    "yinz-server",
    "yinz-server-os",
    "yinz-test-support",
    "yinz-integration-tests",
];

#[test]
fn builtin_registry_is_a_leaf_and_only_hosts_reach_implementations() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let metadata = get_cargo_metadata(&sh).unwrap();
    let packages = workspace_packages(&metadata).unwrap();
    let package = |name: &str| *packages.iter().find(|p| p["name"] == name).unwrap();
    let registry = package("yinz-builtin-registry");
    assert_eq!(registry["dependencies"], json!([]));
    assert_eq!(registry["features"], json!({"builtin-sdk-fixture": []}));
    assert_eq!(
        package("yinz")["features"]["builtin-sdk-fixture"],
        json!(["yinz-builtin-registry/builtin-sdk-fixture"])
    );
    assert!(package("yinz-runtime")["features"]
        .get("builtin-sdk-fixture")
        .is_none());

    let cargo = crate::cargo().unwrap();
    let tree = cmd!(
        sh,
        "{cargo} tree --locked --workspace --all-features --invert yinz-builtins --edges normal,build --target all --prefix none --color never"
    )
    .read()
    .unwrap();
    let packages: BTreeSet<_> = tree
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(
        packages,
        BTreeSet::from([
            "yinz-builtins",
            "yinz-plugin-host",
            "yinz-server",
            "yinz-integration-tests",
            "yinz",
        ])
    );
}

#[test]
fn resolved_yinz_builtins_graph_is_engine_free() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let root = "yinz-builtins";
    let metadata = get_cargo_metadata(&sh).unwrap();
    let builtins = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == root)
        .unwrap();
    let deps = builtins["dependencies"].as_array().unwrap();
    let expected = [
        ("serde", None, Value::Null, false, json!(["derive", "std"])),
        (
            "serde_json",
            None,
            Value::Null,
            false,
            json!(["std", "preserve_order", "float_roundtrip"]),
        ),
        (
            "yinz-builtin-registry",
            Some("yinz-builtin-registry"),
            Value::Null,
            true,
            json!([]),
        ),
        (
            "yinz-errors",
            Some("yinz-errors"),
            Value::Null,
            true,
            json!([]),
        ),
        (
            "yinz-plugin-sdk",
            Some("yinz-plugin-sdk"),
            Value::Null,
            false,
            json!(["ui"]),
        ),
        (
            "project-data",
            Some("default-plugins/project-data"),
            Value::Null,
            true,
            json!([]),
        ),
        ("chrono", None, Value::Null, false, json!(["std", "clock"])),
        ("hegeltest", None, json!("dev"), true, json!([])),
        ("strum", None, json!("dev"), false, json!(["std"])),
        ("tempfile", None, json!("dev"), false, json!([])),
        (
            "yinz-plugin-sdk",
            Some("yinz-plugin-sdk"),
            json!("dev"),
            false,
            json!(["test-support"]),
        ),
        (
            "yinz-test-support",
            Some("yinz-test-support"),
            json!("dev"),
            true,
            json!([]),
        ),
        (
            "yinz-tile-markdown",
            Some("yinz-tile-markdown"),
            Value::Null,
            true,
            json!([]),
        ),
    ];
    assert_eq!(deps.len(), expected.len(), "{deps:?}");
    for (name, path, kind, defaults, features) in expected {
        let source = path
            .is_none()
            .then_some("registry+https://github.com/rust-lang/crates.io-index");
        let path = path.map(|p| crate::project_root().join(p));
        assert!(
            deps.iter().any(|d| {
                d["name"] == name
                    && d["kind"] == kind
                    && d["path"].as_str().map(Path::new) == path.as_deref()
                    && d["source"].as_str() == source
                    && ["target", "rename", "registry"]
                        .iter()
                        .all(|k| d[*k].is_null())
                    && d["optional"] == (name == "yinz-tile-markdown")
                    && d["uses_default_features"] == defaults
                    && d["features"] == features
            }),
            "missing {kind} dependency {name} in {deps:?}"
        );
    }
    assert_eq!(
        builtins["features"],
        json!({"web-render": ["dep:yinz-tile-markdown"]})
    );

    for (edges, fixture, web) in [
        ("normal,build", false, false),
        ("normal,build,dev", true, false),
        ("normal,build", false, true),
    ] {
        let mut command = dependency_tree_command(&sh, &cargo, root, edges);
        if web {
            command = command.args(["--features", "web-render"]);
        }
        let tree = command.read().unwrap();
        assert!(tree
            .lines()
            .any(|line| line.starts_with("yinz-plugin-sdk ")));
        assert!(tree.lines().any(|line| line.starts_with("project-data ")));
        validate_resolved_graph(root, &tree, edges, ENGINES).unwrap();
        validate_plugin_graph(root, &tree).unwrap();
        let forbidden: Vec<_> = SDK_FORBIDDEN_PACKAGES
            .iter()
            .copied()
            .filter(|package| !fixture || *package != "yinz-test-support")
            .collect();
        validate_resolved_graph(root, &tree, edges, &forbidden).unwrap();
        validate_resolved_graph(
            root,
            &tree,
            edges,
            &["agent-proto", "yinz-storage", "rusqlite", "libsqlite3-sys"],
        )
        .unwrap();
        for package in ["yinz-tile-markdown", "pulldown-cmark"] {
            assert_eq!(
                tree.lines()
                    .any(|line| line.split_whitespace().next() == Some(package)),
                web,
                "{package} in {edges}"
            );
        }
    }
}

#[test]
fn resolved_yinz_plugin_sdk_graph_is_engine_free() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let root = "yinz-plugin-sdk";
    let metadata = get_cargo_metadata(&sh).unwrap();
    let sdk = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == root)
        .unwrap();
    assert_eq!(
        sdk["features"],
        json!({
            "test-support": ["rustix/time"],
            "ui": ["dep:yinz-tile"],
            "markdown": ["ui", "dep:yinz-tile-markdown"],
        })
    );
    // The SDK calls the system through these two, on the targets that have a stdio transport.
    let (system, deps): (Vec<_>, Vec<_>) = sdk["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .partition(|dep| dep["name"] == "rustix" || dep["name"] == "yinz-sys");
    assert_eq!(system.len(), 2, "{system:?}");
    for dep in system {
        let features = if dep["name"] == "rustix" {
            json!(["std", "use-libc-auxv", "event", "stdio"])
        } else {
            // yinz-sys's default feature links more.
            assert_eq!(dep["uses_default_features"], false, "{dep}");
            json!([])
        };
        assert_eq!(dep["features"], features, "{dep}");
        assert_eq!(dep["kind"], Value::Null, "{dep}");
        assert_eq!(
            dep["target"],
            "cfg(any(target_os = \"linux\", target_os = \"macos\"))"
        );
    }
    let sdk_edges = [
        ("yinz-plugin-protocol", false),
        ("yinz-types", false),
        ("yinz-tile", true),
        ("yinz-tile-markdown", true),
    ];
    assert!(normal_workspace_edges(&deps, &sdk_edges), "{deps:?}");
    let mut extra = deps.clone();
    extra.push(json!({"name":"external","kind":"dev"}));
    assert!(!normal_workspace_edges(&extra, &sdk_edges));
    for (name, key, invalid) in [
        (
            "yinz-plugin-protocol",
            "features",
            json!(["process-supervisor"]),
        ),
        ("yinz-types", "optional", json!(true)),
        ("yinz-tile", "optional", json!(false)),
        ("yinz-tile-markdown", "path", json!("../yinz-tile")),
    ] {
        let mut changed = deps.clone();
        changed.iter_mut().find(|d| d["name"] == name).unwrap()[key] = invalid;
        assert!(!normal_workspace_edges(&changed, &sdk_edges));
    }

    // Retain indentation and repeated edges in the full normal tree comparison.
    let normal = cmd!(
        sh,
        "{cargo} tree --locked -p {root} -e normal --color never"
    );
    assert_eq!(
        normal.read().unwrap(),
        normal.arg("--no-default-features").read().unwrap()
    );

    // Every system crate that a plugin links, and the parts of rustix it compiles.
    const SYSTEM: [&str; 7] = [
        "close_fds",
        "errno",
        "libc",
        "linux-raw-sys",
        "nix",
        "rustix",
        "yinz-sys",
    ];
    let fmt = "{p}\t{f}";
    for (triple, raw) in [
        ("x86_64-unknown-linux-gnu", "linux-raw-sys"),
        ("aarch64-apple-darwin", "errno"),
    ] {
        let tree = cmd!(sh, "{cargo} tree --locked -p {root} --edges normal,build --target {triple} --prefix none --format {fmt} --color never").args(["--features", "markdown"]).read().unwrap();
        let linked: BTreeSet<_> = tree
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|name| SYSTEM.contains(name))
            .collect();
        assert_eq!(
            linked,
            BTreeSet::from(["libc", raw, "rustix", "yinz-sys"]),
            "{triple}"
        );
        let rustix = tree
            .lines()
            .find(|line| line.starts_with("rustix "))
            .unwrap();
        assert_eq!(
            rustix.split_once('\t').unwrap().1.trim_end_matches(" (*)"),
            "alloc,event,param,std,stdio,use-libc-auxv",
            "{triple}"
        );
    }

    for (edges, flags, expected) in [
        ("normal,build", &[][..], ""),
        (
            "normal,build,dev",
            &["--features", "test-support"],
            "test-support",
        ),
        ("normal", &[], ""),
        ("normal", &["--no-default-features"], ""),
        ("normal", &["--features", "ui"], "ui"),
        (
            "normal",
            &["--no-default-features", "--features", "markdown"],
            "markdown,ui",
        ),
        (
            "normal",
            &["--no-default-features", "--features", "ui,markdown"],
            "markdown,ui",
        ),
        ("normal,build", &["--features", "ui"], "ui"),
        (
            "normal,build",
            &["--no-default-features", "--features", "ui,markdown"],
            "markdown,ui",
        ),
    ] {
        let tree = cmd!(sh,"{cargo} tree --locked -p {root} --edges {edges} --target all --prefix none --format {fmt} --color never").args(flags).read().unwrap();
        validate_resolved_graph(root, &tree, edges, ENGINES).unwrap();
        validate_plugin_graph(root, &tree).unwrap();
        validate_resolved_graph(root, &tree, edges, SDK_FORBIDDEN_PACKAGES).unwrap();

        let packages: Vec<_> = tree
            .lines()
            .map(|line| {
                let (package, features) = line.split_once('\t').unwrap_or((line, ""));
                (
                    package.split_whitespace().next().unwrap(),
                    features.trim_end_matches(" (*)"),
                )
            })
            .collect();
        let ui = expected.split(',').any(|f| f == "ui");
        let markdown = expected.split(',').any(|f| f == "markdown");
        for (name, features) in [
            (root, Some(expected)),
            ("yinz-plugin-protocol", Some("")),
            ("yinz-tile", ui.then_some("")),
            ("yinz-tile-markdown", markdown.then_some("")),
        ] {
            let actual: BTreeSet<_> = packages
                .iter()
                .filter(|(pkg, _)| *pkg == name)
                .map(|(_, f)| *f)
                .collect();
            assert_eq!(actual, features.into_iter().collect(), "{flags:?}: {name}");
        }
        assert_eq!(
            packages.iter().any(|(name, _)| *name == "pulldown-cmark"),
            markdown,
            "{flags:?}"
        );
    }
}

#[test]
fn plugin_schema_is_opt_in_and_validator_is_dev_only() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let metadata = get_cargo_metadata(&sh).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    let owners = [
        "yinz-plugin-protocol",
        "yinz-types",
        "yinz-plugin-types",
        "yinz-layout-types",
        "yinz-agent-types",
        "yinz-core",
    ];
    for name in owners {
        let pkg = packages.iter().find(|p| p["name"] == name).unwrap();
        let deps = pkg["dependencies"].as_array().unwrap();
        // yinz-types forwards the feature to the crates that derive JsonSchema.
        if name == "yinz-types" {
            assert_eq!(
                pkg["features"]["schema"],
                json!(["yinz-plugin-types/schema"])
            );
            assert!(deps.iter().all(|d| d["name"] != "schemars"));
            continue;
        }
        let schema = deps
            .iter()
            .find(|d| d["name"] == "schemars" && d["kind"].is_null())
            .unwrap();
        assert_eq!(schema["optional"], true, "{name}");
        assert!(pkg["features"]["schema"]
            .as_array()
            .unwrap()
            .contains(&json!("dep:schemars")));
        if name == "yinz-plugin-protocol" {
            let target = pkg["targets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == "plugin-schema")
                .unwrap();
            assert_eq!(target["required-features"], json!(["schema"]));
            assert_eq!(target["test"], false);
            let validator = deps.iter().find(|d| d["name"] == "jsonschema").unwrap();
            assert_eq!(validator["kind"], "dev");
            assert_eq!(validator["uses_default_features"], false);
            assert_eq!(validator["features"], json!([]));
        }
    }
    // Resolve independently. Including dev edges would unify the protocol
    // tests' schema feature with the normal graphs we want to inspect.
    let format = "{p}\t{f}";
    for root in owners.into_iter().chain([
        "xtask",
        "yinz",
        "yinz-plugin-host",
        "yinz-plugin-sdk",
        "yinz-tile",
        "yinz-tile-markdown",
    ]) {
        let tree = cmd!(sh, "{cargo} tree --locked -p {root} --target all --edges normal,build --prefix none --format {format} --color never").read().unwrap();
        for line in tree.lines() {
            let name = line.split_whitespace().next().unwrap();
            assert!(
                !matches!(name, "schemars" | "schemars_derive" | "jsonschema"),
                "{root}: {line}"
            );
            if owners.contains(&name) {
                assert!(
                    !line
                        .split_once('\t')
                        .unwrap()
                        .1
                        .split(',')
                        .any(|f| f == "schema"),
                    "{root}: {line}"
                );
            }
        }
    }
    let tree = dependency_tree_command(&sh, &cargo, "yinz-plugin-protocol", "normal,build")
        .args(["--features", "schema"])
        .read()
        .unwrap();
    assert!(tree.lines().any(|l| l.starts_with("schemars ")));
    assert!(!tree.lines().any(|l| l.starts_with("jsonschema ")));
}

#[test]
fn standalone_builtin_dependency_boundaries() {
    let sh = Shell::new().unwrap();
    let _dir = sh.push_dir(crate::project_root());
    let cargo = crate::cargo().unwrap();
    let edges = "normal,build";
    let builtins = ["project-store", "agent-service"];
    for root in builtins {
        let tree = dependency_tree_command(&sh, &cargo, root, edges)
            .read()
            .unwrap();
        validate_resolved_graph(root, &tree, edges, ENGINES).unwrap();
        validate_resolved_graph(
            root,
            &tree,
            edges,
            &["yinz-storage", "rusqlite", "libsqlite3-sys"],
        )
        .unwrap();
    }

    let root = "yinz";
    let tree = dependency_tree_command(&sh, &cargo, root, edges)
        .arg("--all-features")
        .read()
        .unwrap();
    for builtin in builtins {
        assert!(
            tree.lines()
                .any(|line| line.split_whitespace().next() == Some(builtin)),
            "the binary runs the bundled {builtin}"
        );
    }
}

#[test]
fn workspace_excludes_retired_engine() {
    let sh = Shell::new().unwrap();
    let root = crate::project_root();
    let _dir = sh.push_dir(&root);
    let cargo = crate::cargo().unwrap();
    let metadata = cmd!(
        sh,
        "{cargo} metadata --format-version 1 --locked --offline --all-features"
    )
    .read()
    .unwrap();
    let graph: Value = serde_json::from_str(&metadata).unwrap();
    check_inventory(&graph).unwrap();
    let lock: Value =
        toml::from_str(&fs::read_to_string(root.join("Cargo.lock")).unwrap()).unwrap();
    for package in lock["package"].as_array().unwrap() {
        check_identity(package).unwrap();
    }
    for pkg in graph["packages"].as_array().unwrap() {
        if pkg["source"].is_null() {
            let path = pkg["manifest_path"].as_str().unwrap();
            check_manifest(&fs::read_to_string(path).unwrap()).unwrap();
        }
    }
    assert!(!root.join("yinz-steel").exists());
}

fn check_name(name: &str) -> anyhow::Result<()> {
    let normalized = name.to_ascii_lowercase().replace('_', "-");
    let retired = [
        "yinz-steel",
        "steel-core",
        "steel-engine",
        "steel-cli",
        "steel-parser",
        "steel-derive",
        "steel-gen",
        "steel-quickscope",
        "steel-history",
        "steel-sdk",
        "steel-runner",
        "steel-compiler",
        "steel-repl",
        "steel-interpreter",
        "steel-language-server",
        "steel-doc",
        "steel-bytecode",
        "steel-ffi",
        "cargo-steel",
    ];
    anyhow::ensure!(
        normalized != "steel"
            && !retired.iter().any(|base| normalized
                .strip_prefix(base)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))),
        "retired dependency or target {name}"
    );
    Ok(())
}

fn check_source(source: &str) -> anyhow::Result<()> {
    let repo = source
        .split(['?', '#'])
        .next()
        .unwrap()
        .trim_end_matches('/');
    if !repo.contains("://") || repo.contains("file://") {
        return Ok(());
    }
    check_name(repo.rsplit('/').next().unwrap().trim_end_matches(".git"))
}

fn check_identity(item: &Value) -> anyhow::Result<()> {
    for field in ["name", "rename", "package"] {
        if let Some(name) = item[field].as_str() {
            check_name(name)?;
        }
    }
    for field in ["source", "git"] {
        if let Some(source) = item[field].as_str() {
            check_source(source)?;
        }
    }
    Ok(())
}

fn check_inventory(graph: &Value) -> anyhow::Result<()> {
    for pkg in graph["packages"].as_array().unwrap() {
        check_identity(pkg)?;
        for dep in pkg["dependencies"].as_array().unwrap() {
            check_identity(dep)?;
        }
        for target in pkg["targets"].as_array().unwrap() {
            for kind in target["kind"].as_array().unwrap() {
                check_name(kind.as_str().unwrap())?;
            }
            check_identity(target).with_context(|| format!("target kind {}", target["kind"]))?;
        }
    }
    for node in graph["resolve"]["nodes"].as_array().unwrap() {
        for edge in node["deps"].as_array().unwrap() {
            check_identity(edge)?;
        }
    }
    Ok(())
}

// Cargo omits unused workspace dependencies and patches from its resolved graph.
fn check_manifest(text: &str) -> anyhow::Result<()> {
    fn declarations(table: &Value) -> anyhow::Result<()> {
        if let Some(deps) = table.as_object() {
            for (alias, spec) in deps {
                check_name(alias)?;
                check_identity(spec)?;
            }
        }
        Ok(())
    }
    let manifest: Value = toml::from_str(text)?;
    declarations(&manifest["workspace"]["dependencies"])?;
    if let Some(patches) = manifest["patch"].as_object() {
        for (source, deps) in patches {
            check_source(source)?;
            declarations(deps)?;
        }
    }
    for scope in std::iter::once(&manifest).chain(
        manifest["target"]
            .as_object()
            .into_iter()
            .flat_map(|targets| targets.values()),
    ) {
        for field in ["dependencies", "build-dependencies", "dev-dependencies"] {
            declarations(&scope[field])?;
        }
    }
    Ok(())
}

#[test]
fn retired_engine_inventory() {
    let path = "/example/yinz-steel";
    let clean = json!({
        "packages": [{"name":"steelworks", "manifest_path":path, "id":path,
            "dependencies":[{"name":"tools","path":path}],
            "targets":[{"name":"tools","kind":["lib"],"src_path":path}]}],
        "resolve":{"nodes":[{"id":path,"deps":[{"name":"tools","pkg":path}]}]}
    });
    check_inventory(&clean).unwrap();
    for (pointer, bad) in [
        ("/packages/0/name", "steel-core"),
        (
            "/packages/0/source",
            "git+https://github.com/mattwparas/steel.git#abc",
        ),
        ("/packages/0/dependencies/0/name", "steel_parser"),
        ("/packages/0/dependencies/0/rename", "yinz_steel_sdk"),
        (
            "/packages/0/dependencies/0/source",
            "https://github.com/zacharyhamm/steel?branch=main",
        ),
        ("/resolve/nodes/0/deps/0/name", "steel_history"),
    ] {
        let mut graph = clean.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        graph.pointer_mut(parent).unwrap()[field] = json!(bad);
        assert!(check_inventory(&graph).is_err(), "{pointer}");
    }
    let mut graph = clean.clone();
    graph["packages"][0]["targets"][0]["kind"] = json!(["steel_runner"]);
    assert!(check_inventory(&graph).is_err());
    for kind in ["bin", "example", "test", "bench"] {
        let mut graph = clean.clone();
        graph["packages"][0]["targets"][0] = json!({"kind":[kind],"name":"steel-compiler"});
        assert!(check_inventory(&graph).is_err(), "{kind}");
    }
    check_manifest("# steel-core\n[dependencies]\ntools = {path='/example/yinz-steel'}").unwrap();
    assert!(check_manifest(
        "[dependencies]\ntools = {package='steel-core', version='1', optional=true}"
    )
    .is_err());
    assert!(check_manifest("[workspace.dependencies]\nsteel_sdk = '1'").is_err());
    assert!(check_manifest(
        "[patch.crates-io]\ntools = {git='https://github.com/zacharyhamm/steel'}"
    )
    .is_err());
    for section in [
        "workspace.dependencies",
        "patch.crates-io",
        "target.'cfg(unix)'.dependencies",
        "dev-dependencies",
        "build-dependencies",
    ] {
        let text = format!("[{section}]\ntools = {{ package='steel_runner', version='1' }}");
        assert!(check_manifest(&text).is_err(), "{section}");
    }
}
