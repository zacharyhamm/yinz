use crate::session_serialization::serialize_session_layout;
use std::path::Path;
use yinz_config::plugin_manifest::{
    parse_manifest, ManifestLaunch, ManifestProgram, ManifestTextError, PluginManifest,
};
use yinz_config::plugins::PluginConfig;
use yinz_types::{
    input::layout::{PluginAlias, Run, RunPlugin, RunPluginLocation, RunPluginOrAlias},
    pane_size::{Dimension, PaneGeom},
    session_manifest::{GlobalLayoutManifest, PaneLayoutManifest, TabLayoutManifest},
};

#[test]
fn parse_manifest_public_api() {
    let path = Path::new("./fixtures/../plugin.kdl");
    let manifest: PluginManifest =
        parse_manifest(path, "runner \"exec\"\ncommand \"demo\" \"kept\"\n").unwrap();
    let ManifestLaunch::Exec(command) = manifest.launch else {
        panic!("expected an exec launch");
    };
    assert_eq!(command.program, ManifestProgram::Lookup("demo".into()));
    assert_eq!(command.args, ["kept"]);

    let syntax: ManifestTextError =
        parse_manifest(path, "runner \"exec\"\ncommand \"demo\" /-\n").unwrap_err();
    let ManifestTextError::Syntax { diagnostic, .. } = syntax else {
        panic!("expected a syntax error, got {syntax:?}");
    };
    assert_eq!(diagnostic.source_path.as_os_str(), path.as_os_str());
    assert_eq!(diagnostic.field, "command");

    let validation: ManifestTextError = parse_manifest(path, "runner \"exec\"\n").unwrap_err();
    let ManifestTextError::Validation(diagnostic) = validation else {
        panic!("expected a validation error, got {validation:?}");
    };
    assert_eq!(diagnostic.source_path.as_os_str(), path.as_os_str());
    assert_eq!(diagnostic.field, "command");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn discover_manifest_path_public_api() {
    use std::{
        ffi::CString,
        fs::{self, File, Metadata},
        os::{
            fd::{AsFd, AsRawFd},
            unix::fs::{symlink, MetadataExt},
        },
    };
    use yinz_config::plugin_manifest::{
        discover_manifest_path, ManifestPathField as Field, ManifestPathLinkRole as Link,
        ManifestPathOperand as Operand, ManifestPathOutcome as Outcome, ManifestPathStep as Step,
        NativePathMetadata,
    };

    fn assert_native(value: NativePathMetadata, witness: &Metadata) {
        // POSIX mode bits above the permission and special bits encode the file type.
        assert_eq!(
            u64::from(value.file_type),
            u64::from(witness.mode() & 0o170000)
        );
        #[cfg(target_os = "linux")]
        assert_eq!(value.device, witness.dev());
        #[cfg(target_os = "macos")]
        assert_eq!(value.device as u64, witness.dev());
        assert_eq!(value.inode, witness.ino());
    }

    fn relative(program: &ManifestProgram) -> &str {
        match program {
            ManifestProgram::RelativePath(path) => path,
            other => panic!("expected a parsed relative path, got {other:?}"),
        }
    }

    fn entrypoint(launch: &ManifestLaunch) -> &str {
        match launch {
            ManifestLaunch::Configured { entrypoint, .. } => entrypoint,
            other => panic!("expected a configured launch, got {other:?}"),
        }
    }

    fn live_stat(parent: &impl AsFd) -> Metadata {
        File::from(parent.as_fd().try_clone_to_owned().unwrap())
            .metadata()
            .unwrap()
    }

    fn assert_same_object(left: &Metadata, right: &Metadata) {
        assert_eq!((left.dev(), left.ino()), (right.dev(), right.ino()));
    }

    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    let repo = dir.path().join("repo");
    let tools = repo.join("tools");
    let shared = repo.join("shared");
    let links = repo.join("links");
    fs::create_dir_all(local.join("target/release")).unwrap();
    for path in [&tools, &shared, &links] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(local.join("target/release/my-plugin"), "").unwrap();
    fs::write(tools.join("plugin.py"), "tools").unwrap();
    fs::write(shared.join("plugin.py"), "shared").unwrap();
    symlink("../shared", links.join("hop")).unwrap();
    symlink("../shared/plugin.py", links.join("plugin-link.py")).unwrap();

    let label = Path::new("./diagnostics/../plugin.kdl");
    let local_text = r#"
runner "exec"
command "./target/release/my-plugin" "--mode" "stdio"
build "cargo" "build" "--release" "--bin" "my-plugin"
"#;
    let tools_text = "runner \"python\"\nentrypoint \"./plugin.py\"\n";
    fs::write(local.join("plugin.kdl"), local_text).unwrap();
    fs::write(tools.join("plugin.kdl"), tools_text).unwrap();
    let local_fd = File::open(&local).unwrap();
    let tools_fd = File::open(&tools).unwrap();
    let tools_stat = tools_fd.metadata().unwrap();
    let repo_stat = fs::metadata(&repo).unwrap();
    let shared_stat = fs::metadata(&shared).unwrap();
    let links_stat = fs::metadata(&links).unwrap();

    let local_manifest = parse_manifest(label, local_text).unwrap();
    let ManifestLaunch::Exec(command) = &local_manifest.launch else {
        panic!("expected local exec launch");
    };
    let build = local_manifest.build.as_ref().unwrap();
    assert_eq!(build.program, ManifestProgram::Lookup("cargo".into()));
    let lookup = discover_manifest_path(Field::Build, local_fd.as_fd(), Operand::Lookup);
    assert_eq!(lookup.field, Field::Build);
    assert!(matches!(lookup.outcome, Outcome::Lookup));
    let tools_manifest = parse_manifest(label, tools_text).unwrap();
    let sibling_manifest = parse_manifest(
        label,
        "runner \"python\"\nentrypoint \"../shared/plugin.py\"\n",
    )
    .unwrap();
    for (field, anchor, spelling, terminal, expected_path, expected_parent, expected_steps) in [
        (
            Field::Command,
            &local_fd,
            relative(&command.program),
            c"my-plugin",
            local.join("target/release/my-plugin"),
            local.join("target/release"),
            2,
        ),
        (
            Field::Entrypoint,
            &tools_fd,
            entrypoint(&tools_manifest.launch),
            c"plugin.py",
            tools.join("plugin.py"),
            tools.clone(),
            0,
        ),
        (
            Field::Entrypoint,
            &tools_fd,
            entrypoint(&sibling_manifest.launch),
            c"plugin.py",
            shared.join("plugin.py"),
            shared.clone(),
            2,
        ),
    ] {
        let prepared = CString::new(spelling).unwrap();
        let result = discover_manifest_path(field, anchor.as_fd(), Operand::Relative(&prepared));
        assert_eq!(result.field, field);
        let Outcome::Regular {
            initial_selection,
            named,
            name,
            steps,
            parent,
        } = result.outcome
        else {
            panic!("expected regular outcome, got {:?}", result.outcome);
        };
        assert_eq!(name.as_c_str(), terminal);
        assert_eq!(steps.len(), expected_steps);
        assert_native(initial_selection, &fs::metadata(&expected_path).unwrap());
        assert_native(named, &fs::symlink_metadata(&expected_path).unwrap());
        let live = live_stat(&parent);
        assert_same_object(&live, &fs::metadata(&expected_parent).unwrap());
        if expected_parent == shared {
            assert_ne!(
                (live.dev(), live.ino()),
                (tools_stat.dev(), tools_stat.ino())
            );
            let [Step::Parent { name, from, to }, Step::Forward {
                name: sibling,
                named,
                held,
                ..
            }] = steps.as_slice()
            else {
                panic!("expected native parent and sibling steps, got {steps:?}");
            };
            assert_eq!(name.as_c_str(), c"..");
            assert_eq!(sibling.as_c_str(), c"shared");
            assert_native(*from, &tools_stat);
            assert_native(*to, &repo_stat);
            assert_native(*named, &shared_stat);
            assert_native(*held, &live);
        } else if expected_parent == tools {
            assert_eq!(parent.as_fd().as_raw_fd(), tools_fd.as_raw_fd());
        }
        drop(parent);
        assert_same_object(&anchor.metadata().unwrap(), &live_stat(anchor));
    }
    assert_ne!(
        fs::metadata(tools.join("plugin.py")).unwrap().ino(),
        fs::metadata(shared.join("plugin.py")).unwrap().ino(),
    );

    let intermediate_exec = parse_manifest(
        label,
        "runner \"exec\"\ncommand \"../links/hop/plugin.py\" \"kept\"\n",
    )
    .unwrap();
    let ManifestLaunch::Exec(intermediate_command) = &intermediate_exec.launch else {
        panic!("expected intermediate-link exec launch");
    };
    let intermediate_provider = parse_manifest(label, "runner \"python\"\nentrypoint \"./plugin.py\"\nagent-provider \"../links/hop/plugin.py\"\n").unwrap();
    let terminal = parse_manifest(label, "runner \"python\"\nentrypoint \"../links/plugin-link.py\"\nbuild \"../links/plugin-link.py\" \"kept\"\n").unwrap();
    let terminal_build = terminal.build.as_ref().unwrap();
    for (field, role, operand, component) in [
        (
            Field::Command,
            Link::Intermediate,
            relative(&intermediate_command.program),
            c"hop",
        ),
        (
            Field::AgentProvider,
            Link::Intermediate,
            intermediate_provider.agent_provider.as_deref().unwrap(),
            c"hop",
        ),
        (
            Field::Build,
            Link::Terminal,
            relative(&terminal_build.program),
            c"plugin-link.py",
        ),
        (
            Field::Entrypoint,
            Link::Terminal,
            entrypoint(&terminal.launch),
            c"plugin-link.py",
        ),
    ] {
        let prepared = CString::new(operand).unwrap();
        let result = discover_manifest_path(field, tools_fd.as_fd(), Operand::Relative(&prepared));
        assert_eq!(result.field, field);
        let Outcome::LinkHandoff {
            initial_selection,
            named,
            role: actual_role,
            name,
            steps,
            parent,
        } = result.outcome
        else {
            panic!("expected link handoff, got {:?}", result.outcome);
        };
        assert_eq!(actual_role, role);
        assert_eq!(name.as_c_str(), component);
        let witness = fs::symlink_metadata(links.join(component.to_str().unwrap())).unwrap();
        assert!(witness.is_symlink());
        assert_native(named, &witness);
        assert_native(
            initial_selection,
            &fs::metadata(tools.join(operand)).unwrap(),
        );
        let [Step::Parent {
            name: up,
            from: tools_observed,
            to: repo_observed,
        }, Step::Forward {
            name: forward,
            from: from_repo,
            named: named_links,
            held: held_links,
        }] = steps.as_slice()
        else {
            panic!("expected ordered parent and links steps, got {steps:?}");
        };
        assert_eq!(up.as_c_str(), c"..");
        assert_eq!(forward.as_c_str(), c"links");
        assert_native(*tools_observed, &tools_stat);
        assert_native(*repo_observed, &repo_stat);
        assert_native(*from_repo, &repo_stat);
        assert_native(*named_links, &links_stat);
        let live = live_stat(&parent);
        assert_native(*held_links, &live);
        assert_same_object(&live, &links_stat);
        assert_ne!(
            (live.dev(), live.ino()),
            (tools_stat.dev(), tools_stat.ino())
        );
        assert_ne!(
            (live.dev(), live.ino()),
            (shared_stat.dev(), shared_stat.ino())
        );
        drop(parent);
        assert_same_object(&tools_fd.metadata().unwrap(), &tools_stat);
    }

    let missing =
        parse_manifest(label, "runner \"python\"\nentrypoint \"./missing.py\"\n").unwrap();
    let operand = CString::new(entrypoint(&missing.launch)).unwrap();
    let result = discover_manifest_path(
        Field::Entrypoint,
        tools_fd.as_fd(),
        Operand::Relative(&operand),
    );
    assert_eq!(result.field, Field::Entrypoint);
    let witness = fs::metadata(tools.join("./missing.py")).unwrap_err();
    assert!(
        matches!(result.outcome, Outcome::OriginalError { errno } if Some(errno) == witness.raw_os_error())
    );
    assert_eq!(operand.as_c_str(), c"./missing.py");
    assert_eq!(command.args, ["--mode", "stdio"]);
    assert_eq!(build.args, ["build", "--release", "--bin", "my-plugin"]);
    assert_eq!(intermediate_command.args, ["kept"]);
    assert_eq!(terminal_build.args, ["kept"]);
    assert_eq!(
        fs::read_to_string(local.join("plugin.kdl")).unwrap(),
        local_text
    );
    assert_eq!(
        fs::read_to_string(tools.join("plugin.kdl")).unwrap(),
        tools_text
    );
    assert_same_object(&tools_fd.metadata().unwrap(), &tools_stat);
}

#[test]
fn file_plugins_survive_saved_layouts_with_directory_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let name = format!(
        "{} # %20?.scm",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let source = "(define (render rows cols) \"\")";
    std::fs::write(directory.path().join(&name), source).unwrap();
    std::fs::write(cwd.path().join("existing.scm"), source).unwrap();
    let file_url = |path| {
        RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        }
        .location_for_serialization()
    };
    let mut cases = vec![
        (format!("file:{name}"), Some(directory.path().join(&name))),
        (
            "file:existing.scm".into(),
            Some(cwd.path().join("existing.scm")),
        ),
        (file_url(cwd.path().join(&name)), None),
    ];
    for name in [
        "hash#.scm",
        "percent%20.scm",
        "query?.scm",
        "space name.scm",
    ] {
        let path = cwd.path().join(name);
        std::fs::write(&path, source).unwrap();
        cases.push((file_url(path.clone()), Some(path)));
    }
    #[cfg(unix)]
    {
        let path = cwd.path().join("current # %20?.scm");
        std::os::unix::fs::symlink(cwd.path().join("existing.scm"), &path).unwrap();
        cases.push((file_url(path.clone()), Some(path)));
    }
    for (url, expected_source) in cases {
        let direct = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            &url,
            &None,
            None,
            Some(cwd.path().to_owned()),
        )
        .unwrap();
        let plugin = direct.get_run_plugin().unwrap();
        let alias = RunPluginOrAlias::Alias(PluginAlias {
            name: "panel".into(),
            run_plugin: Some(plugin.clone()),
            ..Default::default()
        });
        for run in [direct, alias] {
            for floating in [false, true] {
                let pane = PaneLayoutManifest {
                    run: Some(Run::Plugin(run.clone())),
                    geom: PaneGeom {
                        rows: Dimension::fixed(24),
                        cols: Dimension::fixed(80),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut tab = TabLayoutManifest::default();
                if floating {
                    tab.floating_panes.push(pane);
                } else {
                    tab.tiled_panes.push(pane);
                }
                let (raw, _) = serialize_session_layout(GlobalLayoutManifest {
                    tabs: vec![("files".into(), tab)],
                    ..Default::default()
                })
                .unwrap();
                let restored = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
                let (_, tiled, floats) = &restored.tabs[0];
                let restored = if floating {
                    floats[0].run.as_ref()
                } else {
                    tiled.children[0].run.as_ref()
                }
                .unwrap()
                .get_run_plugin()
                .unwrap();
                let resolved = PluginConfig::from_run_plugin(&restored)
                    .unwrap()
                    .resolve_source(Some(directory.path()));
                if let Some(path) = &expected_source {
                    assert_eq!(resolved.unwrap(), (path.clone(), source.to_owned()));
                } else {
                    assert!(resolved.is_err());
                }
                if url.starts_with("file:/") || url == "file:existing.scm" {
                    assert_eq!(restored.location, plugin.location);
                    assert_eq!(restored.relative_path, None);
                    assert_eq!(restored.declared_path, plugin.declared_path);
                } else {
                    assert_eq!(restored.relative_path, plugin.relative_path);
                }
            }
        }
    }
}
