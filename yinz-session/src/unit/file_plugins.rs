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
        fs::{self, File, Metadata},
        ops::Range,
        os::{
            fd::{AsFd, AsRawFd},
            unix::fs::{symlink, MetadataExt},
        },
    };
    use yinz_config::plugin_manifest::{
        discover_manifest_path, validate_manifest_path, ManifestAbsenceUncertainty as Uncertainty,
        ManifestCommand, ManifestJoinKind, ManifestPathAbsence as Absence,
        ManifestPathAdmissionError, ManifestPathAdmissionReason, ManifestPathComponent,
        ManifestPathDeclaration as Declaration, ManifestPathField as Field,
        ManifestPathLinkRole as Link, ManifestPathOrigin, ManifestPathOutcome as Outcome,
        ManifestPathParent, ManifestPathPhase, ManifestPathStep as Step, ManifestPathValidation,
        ManifestValidationOutcome as Verdict, NativeAttachment, NativeOperation,
        NativePathMetadata, ValidationOperation, ValidationReason, ValidationSide, ValidationStage,
    };

    #[cfg(target_os = "linux")]
    use yinz_config::plugin_manifest::{EvidenceGap, NativeSelection};
    const LABEL: &str = "./diagnostics//../plugin.kdl";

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

    // Cross-check any early refusal against a separate discovery of the
    // same declaration and an independent common metadata witness.
    fn unavailable(v: &ManifestPathValidation<'_, '_>, base: &File, witness: &Metadata) -> bool {
        let Verdict::Insufficient(d) = &v.outcome else {
            return false;
        };
        assert_ne!(
            std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
            Ok("1"),
            "{d}"
        );
        #[cfg(target_os = "linux")]
        if d.operation == ValidationOperation::QualificationOpen {
            let Outcome::LinkHandoff {
                name,
                steps,
                named,
                initial_selection,
                ..
            } = discover_manifest_path(v.declaration, base.as_fd())
                .unwrap()
                .outcome
            else {
                panic!("{d}")
            };
            assert_eq!(
                (d.stage, d.side, d.position),
                (
                    ValidationStage::Initial,
                    ValidationSide::Original,
                    steps.len()
                )
            );
            assert_eq!(d.native, Some(NativeOperation::QualificationOpen));
            assert_eq!(d.reason, ValidationReason::Native);
            assert!(matches!(d.errno, Some(38 | 22 | 95 | 1 | 13)));
            assert_eq!(d.named, Some(named));
            assert_eq!(d.original.as_ref().unwrap().component, name);
            assert_eq!(v.initial_selection, Some(initial_selection));
            assert_native(initial_selection, witness);
            eprintln!("required qualification unavailable {d}");
            return false; // Still exercise the live discovery handoff below.
        }
        assert_eq!(
            (d.stage, d.side, d.position),
            (ValidationStage::Initial, ValidationSide::Original, 0)
        );
        let discovery = discover_manifest_path(v.declaration, base.as_fd()).unwrap();
        let declaration = discovery.declaration();
        assert_eq!(declaration.field(), v.declaration.field());
        assert_eq!(declaration.source_path(), v.declaration.source_path());
        assert_eq!(declaration.spelling(), v.declaration.spelling());
        assert_eq!(declaration.args(), v.declaration.args());
        if let Some(selected) = v.initial_selection {
            assert_native(selected, witness);
        }
        match discovery.outcome {
            #[cfg(target_os = "linux")]
            Outcome::Insufficient {
                initial_selection,
                phase,
                component: None,
                operation: NativeOperation::Statx,
                gap,
                observed,
                ..
            } => {
                assert_eq!(
                    d.operation,
                    match phase {
                        None => ValidationOperation::WholeStat,
                        Some(ManifestPathPhase::BaseHeldStat) => ValidationOperation::BaseHeldStat,
                        _ => panic!("{d}"),
                    }
                );
                assert_eq!(d.native, Some(NativeOperation::Statx));
                assert_eq!(
                    (d.reason, d.errno, d.observed),
                    (ValidationReason::Evidence(gap), None, observed)
                );
                assert_eq!(v.initial_selection, initial_selection.metadata());
                match gap {
                    EvidenceGap::Partial(p) => {
                        assert!(p.mask & 0x101 != 0x101 || p.mask & 0x5000 == 0);
                        assert_eq!(p.mount.is_some(), p.mask & 0x5000 != 0);
                        let stat = if phase.is_none() {
                            assert_eq!(v.initial_partial, Some(p));
                            assert_eq!(initial_selection, NativeSelection::Partial(p));
                            witness.clone()
                        } else {
                            base.metadata().unwrap()
                        };
                        assert_eq!(
                            p.file_type,
                            (p.mask & 1 != 0).then_some(stat.mode() & 0o170000)
                        );
                        assert_eq!(p.inode, (p.mask & 0x100 != 0).then_some(stat.ino()));
                        assert_eq!(p.device, stat.dev());
                        assert_eq!(d.statx_errno, None);
                    },
                    EvidenceGap::StatxUnavailable { errno } => {
                        assert!(phase.is_none());
                        assert_eq!(
                            std::io::Error::from_raw_os_error(errno).kind(),
                            std::io::ErrorKind::Unsupported
                        );
                        assert_eq!(d.statx_errno, Some(errno));
                        assert_eq!(
                            v.initial_selection.unwrap().attachment,
                            NativeAttachment::StatxUnavailable { errno }
                        );
                    },
                    _ => panic!("{d}"),
                }
            },
            #[cfg(target_os = "macos")]
            Outcome::AuxiliaryError {
                initial_selection,
                error:
                    yinz_config::plugin_manifest::ManifestPathAuxiliaryError::Io {
                        phase: ManifestPathPhase::BaseHeldStat,
                        operation: NativeOperation::Fstatfs,
                        observed: Some(m),
                        component: None,
                        errno,
                    },
            } => {
                assert_eq!(d.operation, ValidationOperation::BaseHeldStat);
                assert_eq!(d.native, Some(NativeOperation::Fstatfs));
                assert_eq!(
                    (d.reason, d.errno, d.observed),
                    (ValidationReason::Native, Some(errno), Some(m))
                );
                assert_native(m, &base.metadata().unwrap());
                assert_eq!(v.initial_selection, Some(initial_selection));
            },
            other => panic!("unexpected validation refusal {d} with discovery {other:?}"),
        }
        true
    }

    fn exec(launch: &ManifestLaunch) -> &ManifestCommand {
        let ManifestLaunch::Exec(command) = launch else {
            panic!("expected an exec launch, got {launch:?}");
        };
        command
    }

    fn entrypoint(launch: &ManifestLaunch) -> &str {
        let ManifestLaunch::Configured { entrypoint, .. } = launch else {
            panic!("expected a configured launch, got {launch:?}");
        };
        entrypoint
    }

    fn declaration_matches(
        actual: Declaration<'_>,
        field: Field,
        field_name: &str,
        spelling: &str,
        args: Option<&[&str]>,
    ) {
        assert_eq!(actual.field(), field);
        assert_eq!(actual.field().as_kdl_name(), field_name);
        assert_eq!(
            actual.source_path().as_os_str().as_encoded_bytes(),
            LABEL.as_bytes()
        );
        assert_eq!(actual.spelling(), spelling);
        assert_eq!(
            actual
                .args()
                .map(|args| args.iter().map(String::as_str).collect::<Vec<_>>())
                .as_deref(),
            args
        );
    }

    fn assert_component(
        actual: &ManifestPathComponent,
        spelling: &str,
        range: Range<usize>,
        bytes: &[u8],
    ) {
        assert_eq!(actual.range(), range);
        assert_eq!(&spelling.as_bytes()[actual.range()], bytes);
        assert_eq!(actual.as_bytes(), bytes);
        assert_eq!(actual.as_c_str().to_bytes(), bytes);
    }

    fn assert_walk(
        steps: &[Step],
        spelling: &str,
        base: &Metadata,
        expected: &[(Range<usize>, &[u8], &Metadata)],
    ) {
        assert_eq!(steps.len(), expected.len());
        let mut before = base;
        for (step, (range, bytes, after)) in steps.iter().zip(expected) {
            let name = match step {
                Step::Forward {
                    name,
                    from,
                    named,
                    held,
                } => {
                    assert_ne!(*bytes, b"..");
                    assert_native(*from, before);
                    assert_native(*named, after);
                    assert_native(*held, after);
                    name
                },
                Step::Link { .. } => panic!("discovery crossed a link"),
                Step::Parent { name, from, to } => {
                    assert_eq!(*bytes, b"..");
                    assert_native(*from, before);
                    assert_native(*to, after);
                    name
                },
            };
            assert_component(name, spelling, range.clone(), bytes);
            before = after;
        }
    }

    fn identity(stat: &Metadata) -> (u64, u64) {
        (stat.dev(), stat.ino())
    }

    fn live_stat(parent: &impl AsFd) -> Metadata {
        File::from(parent.as_fd().try_clone_to_owned().unwrap())
            .metadata()
            .unwrap()
    }

    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    let repo = dir.path().join("repo");
    let tools = repo.join("tools");
    let shared = repo.join("shared");
    let nested = tools.join("nested");
    fs::create_dir_all(local.join("target/release")).unwrap();
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir(tools.join("é")).unwrap();
    fs::create_dir(&shared).unwrap();
    fs::write(local.join("target/release/my-plugin"), "").unwrap();
    fs::write(tools.join("plugin.py"), "tools").unwrap();
    fs::write(shared.join("plugin.py"), "shared").unwrap();
    fs::write(shared.join("name"), "shared").unwrap();
    fs::write(nested.join("name"), "nested").unwrap();
    symlink("../../shared", nested.join("hop")).unwrap();
    symlink("../../shared/name", nested.join("name-link")).unwrap();

    let label = LABEL.to_owned();
    let source = Path::new(&label);
    let local_text = r#"
runner "exec"
command "./target/release/my-plugin" "--mode" "stdio"
build "cargo" "build" "--release" "--bin" "my-plugin"
"#;
    let tools_text = "runner \"python\"\nentrypoint \"plugin.py\"\n";
    fs::write(local.join("plugin.kdl"), local_text).unwrap();
    fs::write(tools.join("plugin.kdl"), tools_text).unwrap();
    let local_fd = File::open(&local).unwrap();
    let tools_fd = File::open(&tools).unwrap();
    let local_stat = local_fd.metadata().unwrap();
    let tools_stat = tools_fd.metadata().unwrap();
    let repo_fd = File::open(&repo).unwrap();
    let repo_stat = repo_fd.metadata().unwrap();
    let shared_stat = File::open(&shared).unwrap().metadata().unwrap();
    let nested_stat = File::open(&nested).unwrap().metadata().unwrap();
    let first_stat = File::open(tools.join("é")).unwrap().metadata().unwrap();
    let target_stat = File::open(local.join("target"))
        .unwrap()
        .metadata()
        .unwrap();
    let release_stat = File::open(local.join("target/release"))
        .unwrap()
        .metadata()
        .unwrap();

    let local_manifest = parse_manifest(source, local_text).unwrap();
    let command = exec(&local_manifest.launch);
    let build = local_manifest.build.as_ref().unwrap();
    assert_eq!(build.program, ManifestProgram::Lookup("cargo".into()));
    let lookup = {
        let local_base = File::open(&local).unwrap();
        let result =
            discover_manifest_path(Declaration::build(source, build), local_base.as_fd()).unwrap();
        assert!(matches!(result.outcome, Outcome::Lookup));
        result.declaration()
    };
    declaration_matches(
        lookup,
        Field::Build,
        "build",
        "cargo",
        Some(&["build", "--release", "--bin", "my-plugin"]),
    );

    let lookup_manifest =
        parse_manifest(source, "runner \"exec\"\ncommand \"demo\" \"kept\"\n").unwrap();
    let result = discover_manifest_path(
        Declaration::command(source, exec(&lookup_manifest.launch)),
        tools_fd.as_fd(),
    )
    .unwrap();
    assert!(matches!(result.outcome, Outcome::Lookup));
    declaration_matches(
        result.declaration(),
        Field::Command,
        "command",
        "demo",
        Some(&["kept"]),
    );

    for declaration in [lookup, result.declaration()] {
        assert!(matches!(
            validate_manifest_path(declaration, tools_fd.as_fd(), repo_fd.as_fd())
                .unwrap()
                .outcome,
            Verdict::Lookup
        ));
    }
    let tools_manifest = parse_manifest(source, tools_text).unwrap();
    let sibling_manifest = parse_manifest(
        source,
        "runner \"python\"\nentrypoint \"../shared/plugin.py\"\n",
    )
    .unwrap();
    let unicode_manifest = parse_manifest(
        source,
        "runner \"python\"\nentrypoint \"./é//./../nested/name\"\n",
    )
    .unwrap();
    let regular_walk: &[(Range<usize>, &[u8], &Metadata)] = &[
        (2..4, "é".as_bytes(), &first_stat),
        (8..10, b"..", &tools_stat),
        (11..17, b"nested", &nested_stat),
    ];
    for (
        declaration,
        field,
        field_name,
        spelling,
        args,
        anchor,
        base,
        path,
        reached,
        walk,
        terminal_range,
        terminal,
    ) in [
        (
            Declaration::command(source, command),
            Field::Command,
            "command",
            "./target/release/my-plugin",
            Some(["--mode", "stdio"].as_slice()),
            &local_fd,
            &local_stat,
            local.join("target/release/my-plugin"),
            &release_stat,
            [
                (2..8, b"target".as_slice(), &target_stat),
                (9..16, b"release".as_slice(), &release_stat),
            ]
            .as_slice(),
            17..26,
            b"my-plugin".as_slice(),
        ),
        (
            Declaration::entrypoint(source, entrypoint(&tools_manifest.launch)),
            Field::Entrypoint,
            "entrypoint",
            "plugin.py",
            None,
            &tools_fd,
            &tools_stat,
            tools.join("plugin.py"),
            &tools_stat,
            &[],
            0..9,
            b"plugin.py".as_slice(),
        ),
        (
            Declaration::entrypoint(source, entrypoint(&sibling_manifest.launch)),
            Field::Entrypoint,
            "entrypoint",
            "../shared/plugin.py",
            None,
            &tools_fd,
            &tools_stat,
            shared.join("plugin.py"),
            &shared_stat,
            [
                (0..2, b"..".as_slice(), &repo_stat),
                (3..9, b"shared".as_slice(), &shared_stat),
            ]
            .as_slice(),
            10..19,
            b"plugin.py".as_slice(),
        ),
        (
            Declaration::entrypoint(source, entrypoint(&unicode_manifest.launch)),
            Field::Entrypoint,
            "entrypoint",
            "./é//./../nested/name",
            None,
            &tools_fd,
            &tools_stat,
            nested.join("name"),
            &nested_stat,
            regular_walk,
            18..22,
            b"name".as_slice(),
        ),
    ] {
        let root = if field == Field::Command {
            anchor
        } else {
            &repo_fd
        };
        let validation = validate_manifest_path(declaration, anchor.as_fd(), root.as_fd()).unwrap();
        declaration_matches(validation.declaration, field, field_name, spelling, args);
        if unavailable(&validation, anchor, &fs::metadata(&path).unwrap()) {
            continue;
        }
        let Verdict::Confirmed(proof) = validation.outcome else {
            panic!("{validation}")
        };
        assert_native(proof.root, &root.metadata().unwrap());
        #[cfg(target_os = "linux")]
        {
            assert!(matches!(
                proof.root.attachment,
                NativeAttachment::Mount { .. }
            ));
            assert_eq!(proof.original.named.attachment, proof.root.attachment);
        }
        #[cfg(target_os = "macos")]
        {
            assert!(matches!(
                proof.root.attachment,
                NativeAttachment::Filesystem(_)
            ));
            assert_eq!(proof.original.named.attachment, NativeAttachment::Object);
        }
        assert_eq!(validation.initial_selection, Some(proof.original.named));
        assert_native(proof.original.named, &fs::metadata(&path).unwrap());
        assert_walk(&proof.original.steps, spelling, base, walk);
        assert_component(
            &proof.original.terminal,
            spelling,
            terminal_range.clone(),
            terminal,
        );
        assert!(proof
            .joins
            .iter()
            .any(|j| j.kind == ManifestJoinKind::TerminalParent
                && j.stage == ValidationStage::Closing
                && j.observed == proof.original.terminal_parent));
        if spelling == "plugin.py" {
            assert_eq!(proof.recovered.len(), 1);
            let recovered = &proof.recovered[0];
            assert_eq!(recovered.name.to_bytes(), b"tools");
            assert_native(recovered.parent, &repo_stat);
            assert_native(recovered.child, &tools_stat);
            for stage in [ValidationStage::Initial, ValidationStage::Closing] {
                assert!(proof
                    .joins
                    .iter()
                    .any(|j| j.kind == ManifestJoinKind::RecoveredBase
                        && j.stage == stage
                        && j.observed == recovered.child));
            }
        }
        let result = discover_manifest_path(declaration, anchor.as_fd()).unwrap();
        let original = result.declaration();
        declaration_matches(original, field, field_name, spelling, args);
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
        assert_walk(&steps, original.spelling(), base, walk);
        assert_component(&name, original.spelling(), terminal_range, terminal);
        assert_native(initial_selection, &fs::metadata(&path).unwrap());
        assert_native(named, &fs::symlink_metadata(&path).unwrap());
        let live = live_stat(&parent);
        assert_eq!(identity(&live), identity(reached));
        if steps.is_empty() {
            assert!(
                matches!(parent, ManifestPathParent::BorrowedBase(fd) if fd.as_raw_fd() == anchor.as_raw_fd())
            );
        } else {
            assert!(matches!(parent, ManifestPathParent::OwnedReached(_)));
            assert_ne!(identity(&live), identity(base));
        }
        drop(parent);
        assert_eq!(identity(&live_stat(anchor)), identity(base));
    }

    let intermediate = parse_manifest(source, "runner \"exec\"\ncommand \"./é//./../nested/hop/name\" \"kept\"\nagent-provider \"./é//./../nested/hop/name\"\n").unwrap();
    let terminal = parse_manifest(source, "runner \"python\"\nentrypoint \"./é//./../nested/name-link\"\nbuild \"./é//./../nested/name-link\" \"kept\"\n").unwrap();
    // Both spellings select the same file, even when the first link names a directory.
    let selected = fs::metadata(shared.join("name")).unwrap();
    for (declaration, field, field_name, spelling, args, link_role, range, name_bytes, link_path) in [
        (
            Declaration::command(source, exec(&intermediate.launch)),
            Field::Command,
            "command",
            "./é//./../nested/hop/name",
            Some(["kept"].as_slice()),
            Link::Intermediate,
            18..21,
            b"hop".as_slice(),
            nested.join("hop"),
        ),
        (
            Declaration::agent_provider(source, intermediate.agent_provider.as_deref().unwrap()),
            Field::AgentProvider,
            "agent-provider",
            "./é//./../nested/hop/name",
            None,
            Link::Intermediate,
            18..21,
            b"hop".as_slice(),
            nested.join("hop"),
        ),
        (
            Declaration::build(source, terminal.build.as_ref().unwrap()),
            Field::Build,
            "build",
            "./é//./../nested/name-link",
            Some(["kept"].as_slice()),
            Link::Terminal,
            18..27,
            b"name-link".as_slice(),
            nested.join("name-link"),
        ),
        (
            Declaration::entrypoint(source, entrypoint(&terminal.launch)),
            Field::Entrypoint,
            "entrypoint",
            "./é//./../nested/name-link",
            None,
            Link::Terminal,
            18..27,
            b"name-link".as_slice(),
            nested.join("name-link"),
        ),
    ] {
        let validation =
            validate_manifest_path(declaration, tools_fd.as_fd(), repo_fd.as_fd()).unwrap();
        declaration_matches(validation.declaration, field, field_name, spelling, args);
        if unavailable(&validation, &tools_fd, &selected) {
            continue;
        }
        if let Verdict::Confirmed(proof) = &validation.outcome {
            let route = &proof.original;
            let Step::Link {
                named,
                name,
                role,
                from,
                target,
                restart,
            } = &route.steps[3]
            else {
                panic!("{validation}")
            };
            assert_eq!(*role, link_role);
            assert_eq!(*restart, None);
            assert_native(*from, &nested_stat);
            assert_component(name, spelling, range.clone(), name_bytes);
            assert_native(validation.initial_selection.unwrap(), &selected);
            assert_native(*named, &fs::symlink_metadata(&link_path).unwrap());
            assert_walk(&route.steps[..3], spelling, &tools_stat, regular_walk);
            assert_eq!(
                target.as_bytes(),
                fs::read_link(&link_path)
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes()
            );
            assert_native(route.terminal_parent, &shared_stat);
            assert_native(route.named, &selected);
            assert_eq!(route.terminal.as_bytes(), b"name");
            assert_eq!(
                route.terminal.origin(),
                if role == &Link::Terminal {
                    ManifestPathOrigin::Link(3)
                } else {
                    ManifestPathOrigin::Declaration
                }
            );
        } else {
            assert!(
                matches!(&validation.outcome,Verdict::Insufficient(d) if d.operation == ValidationOperation::QualificationOpen),
                "{validation}"
            );
        }
        let result = discover_manifest_path(declaration, tools_fd.as_fd()).unwrap();
        let original = result.declaration();
        declaration_matches(original, field, field_name, spelling, args);
        let Outcome::LinkHandoff {
            role,
            initial_selection,
            named,
            name,
            steps,
            parent,
        } = result.outcome
        else {
            panic!("expected link handoff, got {:?}", result.outcome);
        };
        assert_eq!(role, link_role);
        assert_walk(&steps, original.spelling(), &tools_stat, regular_walk);
        assert_component(&name, original.spelling(), range, name_bytes);
        assert_native(initial_selection, &selected);
        assert_native(named, &fs::symlink_metadata(link_path).unwrap());
        let live = live_stat(&parent);
        assert_eq!(identity(&live), identity(&nested_stat));
        assert_ne!(identity(&live), identity(&tools_stat));
        assert_ne!(identity(&live), identity(&shared_stat));
        assert_ne!(identity(&live), identity(&selected));
        assert!(matches!(parent, ManifestPathParent::OwnedReached(_)));
        drop(parent);
        assert_eq!(identity(&live_stat(&tools_fd)), identity(&tools_stat));
    }

    symlink("plugin.py", tools.join("base-link.py")).unwrap();
    let link = validate_manifest_path(
        Declaration::entrypoint(source, "./base-link.py"),
        tools_fd.as_fd(),
        repo_fd.as_fd(),
    )
    .unwrap();
    if !unavailable(
        &link,
        &tools_fd,
        &fs::metadata(tools.join("plugin.py")).unwrap(),
    ) {
        if let Verdict::Confirmed(proof) = &link.outcome {
            assert_native(proof.original.terminal_parent, &tools_stat);
            assert_eq!(proof.original.terminal.as_bytes(), b"plugin.py");
            assert!(matches!(
                &proof.original.steps[..],
                [Step::Link {
                    role: Link::Terminal,
                    ..
                }]
            ));
        } else {
            assert!(
                matches!(&link.outcome,Verdict::Insufficient(d) if d.operation == ValidationOperation::QualificationOpen),
                "{link}"
            );
        }
        let discovery = discover_manifest_path(link.declaration, tools_fd.as_fd()).unwrap();
        let Outcome::LinkHandoff {
            role: Link::Terminal,
            name,
            steps,
            parent: ManifestPathParent::BorrowedBase(fd),
            named,
            ..
        } = &discovery.outcome
        else {
            panic!("{discovery}")
        };
        assert_eq!(fd.as_raw_fd(), tools_fd.as_raw_fd());
        assert!(steps.is_empty());
        assert_component(name, "./base-link.py", 2..14, b"base-link.py");
        assert_native(
            link.initial_selection.unwrap(),
            &fs::metadata(tools.join("plugin.py")).unwrap(),
        );
        assert_native(
            *named,
            &fs::symlink_metadata(tools.join("base-link.py")).unwrap(),
        );
    }
    drop(link);
    assert_eq!(identity(&live_stat(&tools_fd)), identity(&tools_stat));

    let missing =
        parse_manifest(source, "runner \"python\"\nentrypoint \"./missing.py\"\n").unwrap();
    let result = discover_manifest_path(
        Declaration::entrypoint(source, entrypoint(&missing.launch)),
        tools_fd.as_fd(),
    )
    .unwrap();
    declaration_matches(
        result.declaration(),
        Field::Entrypoint,
        "entrypoint",
        "./missing.py",
        None,
    );
    let witness = fs::metadata(tools.join("./missing.py")).unwrap_err();
    assert!(
        matches!(result.outcome, Outcome::OriginalError { errno, .. } if Some(errno) == witness.raw_os_error())
    );

    let validation =
        validate_manifest_path(result.declaration(), tools_fd.as_fd(), repo_fd.as_fd()).unwrap();
    let Verdict::OriginalError(d) = validation.outcome else {
        panic!("{validation}")
    };
    assert_eq!(d.stage, ValidationStage::Initial);
    assert_eq!(d.errno, witness.raw_os_error());
    symlink("missing.py", nested.join("dangling")).unwrap();
    for (spelling, origin, parent) in [
        ("./missing.py", ManifestPathOrigin::Declaration, &tools_stat),
        (
            "./nested//./dangling",
            ManifestPathOrigin::Link(1),
            &nested_stat,
        ),
        (
            "./nested//./hop/missing.py",
            ManifestPathOrigin::Declaration,
            &shared_stat,
        ),
    ] {
        let command = ManifestCommand {
            program: ManifestProgram::RelativePath(spelling.into()),
            args: vec!["kept".into()],
        };
        let raw = fs::metadata(tools.join(spelling))
            .unwrap_err()
            .raw_os_error()
            .unwrap();
        for decl in [
            Declaration::command(source, &command),
            Declaration::build(source, &command),
            Declaration::entrypoint(source, spelling),
            Declaration::agent_provider(source, spelling),
        ] {
            let discovery = discover_manifest_path(decl, tools_fd.as_fd()).unwrap();
            let validation =
                validate_manifest_path(decl, tools_fd.as_fd(), repo_fd.as_fd()).unwrap();
            for actual in [discovery.declaration(), validation.declaration] {
                assert_eq!(actual.field(), decl.field());
                assert!(std::ptr::eq(actual.source_path(), source));
                assert!(std::ptr::eq(actual.spelling(), decl.spelling()));
                match (actual.args(), decl.args()) {
                    (Some(a), Some(b)) => assert!(std::ptr::eq(a, b)),
                    (None, None) => {},
                    _ => panic!("changed argv"),
                }
            }
            let Outcome::OriginalError {
                errno,
                operation,
                statx_errno,
            } = discovery.outcome
            else {
                panic!("{discovery}")
            };
            assert_eq!(errno, raw);
            let Verdict::OriginalError(d) = &validation.outcome else {
                panic!("{validation}")
            };
            assert_eq!(validation.initial_selection, None);
            assert_eq!(validation.initial_partial, None);
            assert_eq!(
                (d.stage, d.side, d.operation),
                (
                    ValidationStage::Initial,
                    ValidationSide::Original,
                    ValidationOperation::WholeStat
                )
            );
            assert_eq!(
                (d.errno, d.native, d.statx_errno),
                (Some(raw), Some(operation), statx_errno)
            );
            let proof = match &validation.absence {
                Some(Absence::Missing(p)) if origin == ManifestPathOrigin::Declaration => p,
                Some(Absence::Dangling { link: 1, proof })
                    if origin == ManifestPathOrigin::Link(1) =>
                {
                    proof
                },
                Some(Absence::Uncertain(Uncertainty::Stopped(stop))) => {
                    assert_ne!(
                        std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
                        Ok("1"),
                        "{stop}"
                    );
                    assert!(matches!(
                        stop.reason,
                        ValidationReason::Native | ValidationReason::Evidence(_)
                    ));
                    eprintln!("unavailable negative observation {stop}");
                    continue;
                },
                _ => panic!("{validation}"),
            };
            assert_eq!(proof.initial, proof.closing);
            assert_native(proof.initial.parent, parent);
            let component = &proof.initial.position.component;
            assert_eq!(component.as_bytes(), b"missing.py");
            assert_eq!(component.origin(), origin);
            let source_name = if origin == ManifestPathOrigin::Declaration {
                "missing.py"
            } else {
                "dangling"
            };
            assert_eq!(&spelling[component.declaration_range()], source_name);
            assert_eq!(proof.repeated_whole.errno, raw);
            eprintln!(
                "{:?} {spelling} {origin:?} validated and discovery preserved",
                decl.field()
            );
        }
    }
    assert_eq!(identity(&live_stat(&tools_fd)), identity(&tools_stat));
    assert_eq!(identity(&live_stat(&repo_fd)), identity(&repo_stat));

    let malformed = ManifestCommand {
        program: ManifestProgram::RelativePath("./nested/.".to_owned()),
        args: vec!["kept".to_owned()],
    };
    let declaration = {
        let parent = File::open(&tools).unwrap();
        let refused = validate_manifest_path(
            Declaration::command(source, &malformed),
            parent.as_fd(),
            repo_fd.as_fd(),
        )
        .unwrap_err();
        assert_eq!(
            refused.reason(),
            ManifestPathAdmissionReason::MalformedSpelling
        );
        refused.declaration()
    };
    declaration_matches(
        declaration,
        Field::Command,
        "command",
        "./nested/.",
        Some(&["kept"]),
    );
    let error: ManifestPathAdmissionError<'_> = {
        let base = File::open(&tools).unwrap();
        discover_manifest_path(Declaration::command(source, &malformed), base.as_fd()).unwrap_err()
    };
    assert_eq!(
        error.reason(),
        ManifestPathAdmissionReason::MalformedSpelling
    );
    declaration_matches(
        error.declaration(),
        Field::Command,
        "command",
        "./nested/.",
        Some(&["kept"]),
    );
    assert_eq!(
        fs::read_to_string(local.join("plugin.kdl")).unwrap(),
        local_text
    );
    assert_eq!(
        fs::read_to_string(tools.join("plugin.kdl")).unwrap(),
        tools_text
    );
}

#[test]
fn file_plugins_survive_saved_layouts_with_directory_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let name = format!(
        "{} # %20?/plugin.kdl",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let source = "runner \"exec\"\ncommand \"demo\"\n";
    std::fs::create_dir_all(directory.path().join(&name).parent().unwrap()).unwrap();
    std::fs::write(directory.path().join(&name), source).unwrap();
    std::fs::create_dir_all(cwd.path().join("existing/plugin.kdl").parent().unwrap()).unwrap();
    std::fs::write(cwd.path().join("existing/plugin.kdl"), source).unwrap();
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
            "file:existing/plugin.kdl".into(),
            Some(cwd.path().join("existing/plugin.kdl")),
        ),
        (file_url(cwd.path().join(&name)), None),
    ];
    for name in [
        "hash#/plugin.kdl",
        "percent%20/plugin.kdl",
        "query?/plugin.kdl",
        "space name/plugin.kdl",
    ] {
        let path = cwd.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, source).unwrap();
        cases.push((file_url(path.clone()), Some(path)));
    }
    #[cfg(unix)]
    {
        let path = cwd.path().join("current # %20?/plugin.kdl");
        std::os::unix::fs::symlink(
            cwd.path().join("existing/plugin.kdl").parent().unwrap(),
            path.parent().unwrap(),
        )
        .unwrap();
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
                let resolved = PluginConfig::resolve_in(&restored, [directory.path()]);
                if let Some(path) = &expected_source {
                    assert_eq!(
                        resolved.unwrap().manifest.unwrap().identity(),
                        path.canonicalize().unwrap()
                    );
                } else {
                    assert!(resolved.is_err());
                }
                if url.starts_with("file:/") || url == "file:existing/plugin.kdl" {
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "manifest_build_output.rs"]
mod build_output;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_build_output_public_api() {
    build_output::public_api();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "requires standalone native Cargo, rustc, linker and clean temporary ancestors"]
fn manifest_cargo_build_output() {
    build_output::cargo_output();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_cargo_fixture_cleanup() {
    build_output::cleanup();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn read_manifest_public_api() {
    use std::fs;
    use yinz_config::plugin_manifest::{read_manifest, ManifestFile, ManifestFileError};

    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::create_dir(root.join("tools")).unwrap();
    let text = "runner \"python\"\nentrypoint \"../shared\"";
    let (result, error): (ManifestFile, ManifestFileError) = {
        let path = root.join("tools//./plugin.kdl");
        let pin = root.join("./");
        fs::write(&path, text).unwrap();
        fs::write(root.join("shared"), "").unwrap();
        let parent = fs::File::open(root.join("tools")).unwrap();
        if let Some(gap) = build_output::held_attachment_gap(&parent) {
            for boundary in [None, Some(pin.as_path())] {
                let err = read_manifest(&path, boundary).unwrap_err();
                assert_eq!(err.selected.as_os_str(), path.as_os_str());
                let message = err.to_string();
                assert!(
                    message.contains("initial binding failed")
                        && message.contains(&format!("manifest parent held {gap}")),
                    "{message}"
                );
            }
            eprintln!("reader fixture lacks directory attachment evidence: {gap}");
            assert_ne!(
                std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
                Ok("1")
            );
            return;
        }
        (
            read_manifest(&path, Some(&pin)).unwrap(),
            read_manifest(&path, None).unwrap_err(),
        )
    };
    assert_eq!(
        result.selected.as_os_str(),
        root.join("tools//./plugin.kdl").as_os_str()
    );
    assert_eq!(
        result.pinned_root.unwrap().as_os_str(),
        root.join("./").as_os_str()
    );
    assert_eq!(
        result.manifest_dir,
        root.join("tools").canonicalize().unwrap()
    );
    assert_eq!(result.containment_root, root.canonicalize().unwrap());
    assert_eq!(
        result.manifest,
        parse_manifest(&result.selected, text).unwrap()
    );
    assert_eq!(error.selected.as_os_str(), result.selected.as_os_str());
    assert!(error.to_string().contains("entrypoint ../shared"));
    assert!(error.to_string().contains("Outside"));
}
