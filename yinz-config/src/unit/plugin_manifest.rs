use super::*;

const SOURCE: &str = "./checkout//tools/../tools/plugin.kdl";
const EXEC_MANIFEST: &str = "runner \"exec\"\ncommand \"demo\"\n";

fn parsed(input: &str) -> KdlDocument {
    input
        .parse()
        .unwrap_or_else(|error| panic!("invalid KDL fixture {input:?}: {error}"))
}

fn valid(input: &str) -> PluginManifest {
    validate_manifest(Path::new(SOURCE), &parsed(input)).unwrap()
}

fn invalid(input: &str) -> ManifestError {
    validate_manifest(Path::new(SOURCE), &parsed(input)).unwrap_err()
}

fn assert_diagnostic(
    error: &ManifestError,
    field: &str,
    expected: &str,
    span: Option<ManifestSpan>,
) {
    assert_eq!(error.source_path.as_os_str(), Path::new(SOURCE).as_os_str());
    assert_eq!(error.field, field);
    assert_eq!(error.expected, expected);
    assert_eq!(error.span, span);
}

fn span_of(input: &str, spelling: &str) -> Option<ManifestSpan> {
    Some(ManifestSpan {
        byte_offset: input.rfind(spelling).unwrap(),
        byte_len: spelling.len(),
    })
}

fn declaration_node(field: &str, spelling: String) -> KdlNode {
    let mut node = KdlNode::new(field);
    node.set_span(25..45);
    let mut entry = KdlEntry::new(spelling);
    entry.set_span(30..42);
    node.entries_mut().push(entry);
    node
}

#[test]
fn oversized_incompatible_launch_operands_keep_the_field_node_diagnostic() {
    let spelling = format!("./x{}", "é".repeat(32_767));
    assert_eq!(spelling.len(), 65_537);
    for (input, field, expected, detail) in [
        (
            "runner \"python\"\nentrypoint \"plugin.py\"",
            "command",
            r#"entrypoint "<relative file path>" for a configured runner"#,
            r#"incompatible with runner "python""#,
        ),
        (
            EXEC_MANIFEST,
            "entrypoint",
            r#"command "<program>" "<arg>"... for runner "exec""#,
            r#"incompatible with runner "exec""#,
        ),
    ] {
        let mut document = parsed(input);
        document
            .nodes_mut()
            .push(declaration_node(field, spelling.clone()));
        let error = validate_manifest(Path::new(SOURCE), &document).unwrap_err();
        assert_diagnostic(
            &error,
            field,
            expected,
            Some(ManifestSpan {
                byte_offset: 25,
                byte_len: 20,
            }),
        );
        assert_eq!(error.detail, detail);
        assert_eq!(error.admission_reason(), None);
    }
}

#[test]
fn constructed_ast_admits_exact_decoded_byte_boundary_for_each_path_field() {
    use ManifestPathAdmissionReason::*;
    for (field, prefix) in [
        ("command", "xx"),
        ("command", "./"),
        ("build", "xx"),
        ("build", "./"),
        ("entrypoint", "./"),
        ("agent-provider", "./"),
    ] {
        for (tail, len, reason) in [
            ("x", 65_535, None),
            ("xx", 65_536, None),
            (
                "xxx",
                65_537,
                Some(TooLong {
                    actual_bytes: 65_537,
                    limit: 65_536,
                }),
            ),
            (
                "x\0x",
                65_537,
                Some(TooLong {
                    actual_bytes: 65_537,
                    limit: 65_536,
                }),
            ),
            (
                "xx/",
                65_537,
                Some(TooLong {
                    actual_bytes: 65_537,
                    limit: 65_536,
                }),
            ),
            ("\0x", 65_536, Some(EmbeddedNul)),
            ("x/", 65_536, Some(MalformedSpelling)),
        ] {
            let spelling = format!("{prefix}{}{tail}", "é".repeat(32_766));
            assert_eq!(spelling.len(), len);
            let input = match field {
                "command" => "runner \"exec\"",
                "entrypoint" => "runner \"python\"",
                _ => EXEC_MANIFEST,
            };
            let mut document = parsed(input);
            document
                .nodes_mut()
                .push(declaration_node(field, spelling.clone()));
            let result = validate_manifest(Path::new(SOURCE), &document);
            if let Some(reason) = reason {
                let diagnostic = result.unwrap_err();
                assert_diagnostic(
                    &diagnostic,
                    field,
                    expected_form(field),
                    Some(ManifestSpan {
                        byte_offset: 30,
                        byte_len: 12,
                    }),
                );
                assert_eq!(diagnostic.admission_reason(), Some(reason));
                continue;
            }
            let manifest = result.unwrap();
            let as_program = || {
                if prefix == "./" {
                    ManifestProgram::RelativePath(spelling.clone())
                } else {
                    ManifestProgram::Lookup(spelling.clone())
                }
            };
            match field {
                "command" => assert_eq!(
                    manifest.launch,
                    ManifestLaunch::Exec(ManifestCommand {
                        program: as_program(),
                        args: Vec::new()
                    })
                ),
                "build" => assert_eq!(manifest.build.unwrap().program, as_program()),
                "entrypoint" => assert_eq!(
                    manifest.launch,
                    ManifestLaunch::Configured {
                        runner: "python".into(),
                        entrypoint: spelling.clone()
                    }
                ),
                "agent-provider" => {
                    assert_eq!(manifest.agent_provider.as_deref(), Some(spelling.as_str()))
                },
                _ => unreachable!(),
            }
            if len == 65_536 {
                let text = format!("{input}\n{field} \"{spelling}\"\n");
                assert!(matches!(
                    parse_manifest(Path::new(SOURCE), &text),
                    Err(ManifestTextError::Syntax { diagnostic, .. }) if diagnostic.field == "document" && diagnostic.admission_reason().is_none()
                ));
            }
        }
    }
}

pub(super) fn renderings(value: &(impl fmt::Display + fmt::Debug)) -> [String; 3] {
    [
        format!("{value}"),
        format!("{value:?}"),
        format!("{value:#?}"),
    ]
}

#[test]
fn all_diagnostic_text_fields_are_clipped_before_escaping() {
    use std::error::Error;

    const EXPECTED_BYTES: [u8; 6 * 1024] = {
        let mut bytes = [1; 6 * 1024];
        bytes[255] = b'E';
        bytes[256] = b'Z';
        bytes
    };
    const EXPECTED: &str = match std::str::from_utf8(&EXPECTED_BYTES) {
        Ok(value) => value,
        Err(_) => panic!("expected UTF-8 fixture"),
    };
    let mut diagnostic = invalid("runner \"exec\"");
    diagnostic.expected = EXPECTED;
    let validation = ManifestTextError::Validation(diagnostic.clone());
    for rendered in renderings(&diagnostic)
        .into_iter()
        .chain(renderings(&validation))
    {
        assert!(rendered.len() <= 5 * 1024);
        assert!(rendered.contains(r#"\x01E" [truncated]"#));
        assert!(!rendered.contains("EZ"));
    }
    assert!(validation.source().is_none());
    let nested = validation.diagnostic();
    assert_eq!(nested.expected, EXPECTED);
    assert_eq!(diagnostic.expected.as_bytes(), EXPECTED_BYTES);

    let source = format!("{}SSourceTail", "\u{2}".repeat(255));
    let field = format!("{}FFieldTail", "\u{3}".repeat(255));
    let detail = format!("{}DDetailTail", "\u{4}".repeat(255));
    diagnostic.source_path = PathBuf::from(&source);
    diagnostic.field.clone_from(&field);
    diagnostic.detail.clone_from(&detail);
    let validation = ManifestTextError::Validation(diagnostic.clone());
    let syntax = ManifestTextError::Syntax {
        diagnostic: diagnostic.clone(),
        line: 2,
        column: 9,
    };
    for rendered in renderings(&diagnostic)
        .into_iter()
        .chain(renderings(&validation))
        .chain(renderings(&syntax))
    {
        assert!(rendered.len() <= 5 * 1024, "{}", rendered.len());
        for included in [
            r#"\x01E" [truncated]"#,
            r#"\x02S" [truncated]"#,
            r#"\x03F" [truncated]"#,
            r#"\x04D" [truncated]"#,
        ] {
            assert!(rendered.contains(included));
        }
        for excluded in ["SourceTail", "FieldTail", "DetailTail", "EZ"] {
            assert!(!rendered.contains(excluded));
        }
    }
    for wrapper in [&validation, &syntax] {
        assert!(wrapper.source().is_none());
        let nested = wrapper.diagnostic();
        assert_eq!(
            nested.source_path.as_os_str().as_encoded_bytes(),
            source.as_bytes()
        );
        assert_eq!(nested.field, field);
        assert_eq!(nested.detail, detail);
        assert_eq!(nested.expected, EXPECTED);
    }
}

#[test]
fn complete_manifest_outlives_ast() {
    let document = parsed(
        r##"
runner r#"python"#
entrypoint "./bin/../plugin.py"
pane unless="view" value="headless"
workers "index" "Index"
permissions "ReadFiles" "PluginData" "ReadFiles"
agent-provider "../providers//plugin.json"
build "make" "all"
name "Demo plugin"
version "preview + local"
"##,
    );
    let manifest = validate_manifest(Path::new(SOURCE), &document).unwrap();
    drop(document);
    assert_eq!(
        manifest,
        PluginManifest {
            launch: ManifestLaunch::Configured {
                runner: "python".into(),
                entrypoint: "./bin/../plugin.py".into(),
            },
            pane: PaneDeclaration::Unless {
                key: "view".into(),
                value: "headless".into(),
            },
            workers: vec!["index".into(), "Index".into()],
            permissions: vec![
                PermissionType::ReadFiles,
                PermissionType::PluginData,
                PermissionType::ReadFiles,
            ],
            agent_provider: Some("../providers//plugin.json".into()),
            build: Some(ManifestCommand {
                program: ManifestProgram::Lookup("make".into()),
                args: vec!["all".into()],
            }),
            name: Some("Demo plugin".into()),
            version: Some("preview + local".into()),
        }
    );
}

#[test]
fn defaults_and_bare_lists() {
    let expected = PluginManifest {
        launch: ManifestLaunch::Exec(ManifestCommand {
            program: ManifestProgram::Lookup("demo".into()),
            args: vec![],
        }),
        pane: PaneDeclaration::None,
        workers: vec![],
        permissions: vec![],
        agent_provider: None,
        build: None,
        name: None,
        version: None,
    };
    assert_eq!(valid(EXEC_MANIFEST), expected);
    assert_eq!(
        valid(&format!("{EXEC_MANIFEST}workers\npermissions\n")),
        expected
    );
}

#[test]
fn launch_fields_can_precede_runner() {
    assert_eq!(
        valid("command \"demo\" \"--flag\"\nrunner \"exec\"").launch,
        ManifestLaunch::Exec(ManifestCommand {
            program: ManifestProgram::Lookup("demo".into()),
            args: vec!["--flag".into()],
        }),
    );
    let manifest = valid("entrypoint \"./plugin.py\"\nrunner \"python\"");
    assert_eq!(
        manifest.launch,
        ManifestLaunch::Configured {
            runner: "python".into(),
            entrypoint: "./plugin.py".into(),
        }
    );
    assert_eq!(manifest.build, None);
}

#[test]
fn runner_names_are_case_sensitive() {
    for (spelling, runner) in [(r##"r#"Exec"#"##, "Exec"), (r#""Steel""#, "Steel")] {
        let manifest = valid(&format!("runner {spelling}\nentrypoint \"plugin.py\""));
        assert_eq!(
            manifest.launch,
            ManifestLaunch::Configured {
                runner: runner.into(),
                entrypoint: "plugin.py".into(),
            }
        );
    }
    assert_diagnostic(&invalid("command \"demo\""), "runner", RUNNER, None);
    let empty = r#"runner """#;
    assert_diagnostic(&invalid(empty), "runner", RUNNER, span_of(empty, r#""""#));
    let steel = invalid(r#"runner "steel""#);
    assert!(
        steel
            .to_string()
            .contains("Select a v1 runner in plugin.kdl"),
        "{steel}"
    );
}

#[test]
fn incompatible_launch_fields_report_the_present_declaration() {
    for (runner, incompatible, field, expected, compatible) in [
        (
            "exec",
            r#""entrypoint" "plugin.py""#,
            "entrypoint",
            r#"command "<program>" "<arg>"... for runner "exec""#,
            r#"command "demo""#,
        ),
        (
            "python",
            r#"command "demo""#,
            "command",
            r#"entrypoint "<relative file path>" for a configured runner"#,
            r#"entrypoint "plugin.py""#,
        ),
    ] {
        for prefix in ["", compatible] {
            let input = format!("runner \"{runner}\"\n{prefix}\n{incompatible}");
            assert_diagnostic(
                &invalid(&input),
                field,
                expected,
                span_of(&input, incompatible),
            );
        }
    }
}

#[test]
fn missing_launch_fields_have_runner_specific_forms_and_no_span() {
    assert_diagnostic(
        &invalid(r#"runner "exec""#),
        "command",
        r#"command "<program>" "<arg>"... for runner "exec""#,
        None,
    );
    assert_diagnostic(
        &invalid(r#"runner "python""#),
        "entrypoint",
        r#"entrypoint "<relative file path>" for a configured runner"#,
        None,
    );
}

#[test]
fn diagnoses_decoded_fields_and_retains_zero_offset() {
    let unknown = r#""n\u{61}me-typo" "demo""#;
    let error = invalid(unknown);
    assert_diagnostic(
        &error,
        "name-typo",
        "one of runner, command, entrypoint, pane, workers, permissions, agent-provider, build, name or version",
        span_of(unknown, unknown),
    );
    assert!(error
        .to_string()
        .starts_with(&format!("{SOURCE} at byte 0: name-typo:")));
    let repeated = r#""runn\u{65}r" "exec""#;
    let input = format!("{EXEC_MANIFEST}{repeated}");
    let error = invalid(&input);
    assert_diagnostic(&error, "runner", RUNNER, span_of(&input, repeated));
    assert_eq!(error.detail, "duplicate declaration");
}

#[test]
fn rejects_invalid_arity_properties_types_and_annotations() {
    for (input, field, detail) in [
        ("runner", "runner", "exactly one"),
        (r#"runner "exec" "extra""#, "runner", "exactly one"),
        ("runner true", "runner", "expected a string"),
        (r#"runner name="exec""#, "runner", "unexpected property"),
        (r#"(tag)runner "exec""#, "runner", "node type annotations"),
        (r#"runner (tag)"exec""#, "runner", "value type annotations"),
        ("runner \"python\"\nentrypoint", "entrypoint", "exactly one"),
        ("runner \"exec\"\ncommand", "command", "missing program"),
        ("agent-provider null", "agent-provider", "expected a string"),
        (r#"build "cargo" flag=true"#, "build", "unexpected property"),
        ("build 1", "build", "expected a string"),
        (
            r#"workers worker="index""#,
            "workers",
            "unexpected property",
        ),
        ("permissions false", "permissions", "expected a string"),
        (
            r#"permissions name="RunCommands""#,
            "permissions",
            "unexpected property",
        ),
        ("name", "name", "exactly one"),
        (r#"version "1" "2""#, "version", "exactly one"),
        (
            r#"pane "unless" "key" "value""#,
            "pane",
            "unexpected positional",
        ),
        (r#"pane unless="key""#, "pane", "both unless and value"),
        (r#"pane value="value""#, "pane", "both unless and value"),
        (
            r#"pane unless="key" when="value""#,
            "pane",
            "unknown property",
        ),
        (
            r#"pane unless="key" value=false"#,
            "pane",
            "expected a string",
        ),
        (
            r#"pane unless="key" value=(tag)"value""#,
            "pane",
            "value type annotations",
        ),
    ] {
        let error = invalid(input);
        assert_eq!(error.field, field, "{input}");
        assert!(error.detail.contains(detail), "{input}: {error}");
        assert!(error.span.is_some(), "{input}: {error}");
    }

    let property = r#""unle\u{73}s"="second""#;
    let input = format!("pane unless=\"first\" value=\"off\" {property}");
    let error = invalid(&input);
    assert_diagnostic(&error, "pane", PANE, span_of(&input, property));
    assert_eq!(error.detail, r#"duplicate property "unless""#);
}

#[test]
fn child_rejection_leaves_the_original_subtree_with_the_caller() {
    let mut document = parsed(EXEC_MANIFEST);
    let mut runner = KdlNode::new("runner");
    runner.entries_mut().push(KdlEntry::new("exec"));
    let mut child = KdlDocument::new();
    child.nodes_mut().push(KdlNode::new("unsupported-sentinel"));
    *runner.children_mut() = Some(child);
    document.nodes_mut()[0] = runner;

    let error = validate_manifest(Path::new(SOURCE), &document).unwrap_err();
    assert_diagnostic(&error, "runner", RUNNER, None);
    assert_eq!(error.detail, "child blocks are forbidden");
    let runner = &mut document.nodes_mut()[0];
    assert_eq!(
        runner.children().unwrap().nodes()[0].name().value(),
        "unsupported-sentinel"
    );
    let taken = runner.children_mut().take().unwrap();
    assert_eq!(taken.nodes()[0].name().value(), "unsupported-sentinel");
    assert_eq!(
        validate_manifest(Path::new(SOURCE), &document).unwrap(),
        valid(EXEC_MANIFEST)
    );
}

#[test]
fn rejects_live_empty_child_blocks() {
    let input = r#"runner "exec" {}"#;
    let document = parsed(input);
    assert!(document.nodes()[0].children().unwrap().nodes().is_empty());
    let error = validate_manifest(Path::new(SOURCE), &document).unwrap_err();
    assert_diagnostic(&error, "runner", RUNNER, span_of(input, input));
    assert_eq!(error.detail, "child blocks are forbidden");
}

#[test]
fn uses_only_live_declarations_and_preserves_live_argv() {
    let manifest = valid(
        r##"
          /- runner "steel"
          /- unexpected "disabled"
          runner "exec"
          command "demo" /- "disabled" r#"live /- string"# "" "two words"
        "##,
    );
    assert_eq!(
        manifest.launch,
        ManifestLaunch::Exec(ManifestCommand {
            program: ManifestProgram::Lookup("demo".into()),
            args: vec!["live /- string".into(), "".into(), "two words".into()],
        })
    );
}

#[test]
fn pane_decisions_apply_to_load_configuration() {
    let empty = BTreeMap::new();
    let matching = BTreeMap::from([("view".to_owned(), "headless".to_owned())]);
    let different = BTreeMap::from([("view".to_owned(), "Headless".to_owned())]);
    let missing = BTreeMap::from([("other".to_owned(), "headless".to_owned())]);
    let absent = valid(EXEC_MANIFEST).pane;
    let bare = valid(&format!("{EXEC_MANIFEST}pane")).pane;
    assert_eq!(absent, PaneDeclaration::None);
    assert_eq!(bare, PaneDeclaration::Always);
    for configuration in [&empty, &matching] {
        assert!(!absent.applies(configuration));
        assert!(bare.applies(configuration));
    }
    for properties in [
        r#"unless="view" value="headless""#,
        r#"value="headless" unless="view""#,
    ] {
        let pane = valid(&format!("{EXEC_MANIFEST}pane {properties}")).pane;
        assert_eq!(
            pane,
            PaneDeclaration::Unless {
                key: "view".into(),
                value: "headless".into(),
            }
        );
        assert!(pane.applies(&empty));
        assert!(pane.applies(&missing));
        assert!(pane.applies(&different));
        assert!(!pane.applies(&matching));
    }

    let opaque = valid(&format!(
        r#"{EXEC_MANIFEST}pane unless="" value=""
name ""
version ""
"#
    ));
    assert_eq!(opaque.name.as_deref(), Some(""));
    assert_eq!(opaque.version.as_deref(), Some(""));
    assert_eq!(
        opaque.pane,
        PaneDeclaration::Unless {
            key: "".into(),
            value: "".into()
        }
    );
}

#[test]
fn worker_count_and_utf8_lengths() {
    let spell_count = |count| {
        let names = (0..count)
            .map(|index| format!(" \"worker-{index}\""))
            .collect::<String>();
        format!("{EXEC_MANIFEST}workers{names}")
    };
    assert_eq!(
        valid(&spell_count(16)).workers,
        (0..16)
            .map(|index| format!("worker-{index}"))
            .collect::<Vec<_>>()
    );
    let too_many = spell_count(17);
    assert_diagnostic(
        &invalid(&too_many),
        "workers",
        WORKERS,
        span_of(&too_many, r#""worker-16""#),
    );
    for name in ["x".into(), "x".repeat(128), "é".repeat(64)] {
        let workers = valid(&format!("{EXEC_MANIFEST}workers {name:?}")).workers;
        assert_eq!(workers, [name]);
    }
    for name in [
        String::new(),
        "x".repeat(129),
        format!("{}x", "é".repeat(64)),
    ] {
        let spelling = format!("{name:?}");
        let input = format!("{EXEC_MANIFEST}workers {spelling}");
        assert_diagnostic(
            &invalid(&input),
            "workers",
            WORKERS,
            span_of(&input, &spelling),
        );
    }
}

#[test]
fn duplicate_worker_diagnostics_point_at_the_second_decoded_name() {
    for spelling in [r##"r#"index"#"##, r#""ind\u{65}x""#] {
        let input = format!("{EXEC_MANIFEST}name \"π\"\nworkers \"index\" {spelling}");
        let error = invalid(&input);
        assert_diagnostic(
            &error,
            "workers",
            "workers followed by up to 16 unique string names of 1–128 UTF-8 bytes",
            span_of(&input, spelling),
        );
        assert_eq!(error.detail, r#"duplicate worker name "index""#);
    }
    assert_eq!(
        valid(&format!(
            r#"{EXEC_MANIFEST}workers "index" "Index" "other""#
        ))
        .workers,
        ["index", "Index", "other"],
    );
}

#[test]
fn permission_names_round_trip_exactly() {
    use strum::IntoEnumIterator;

    let names = PermissionType::iter()
        .map(|permission| format!(" \"{permission}\""))
        .collect::<String>();
    assert_eq!(
        valid(&format!("{EXEC_MANIFEST}permissions{names}")).permissions,
        PermissionType::iter().collect::<Vec<_>>(),
    );
    for name in ["DoesNotExist", "runcommands", "run_commands"] {
        let spelling = format!("{name:?}");
        let input = format!("{EXEC_MANIFEST}permissions {spelling}");
        let error = invalid(&input);
        assert_diagnostic(
            &error,
            "permissions",
            PERMISSIONS,
            span_of(&input, &spelling),
        );
        assert!(error.detail.contains(name), "{error}");
    }
}

#[test]
fn preserves_unix_relative_path_spellings_for_all_path_fields() {
    for path in ["./bin//./plugin", "../shared/plugin", r"dir/a\b"] {
        let manifest = valid(&format!(
            "runner \"python\"\nentrypoint {path:?}\nagent-provider {path:?}\nbuild {path:?}"
        ));
        assert_eq!(
            manifest.launch,
            ManifestLaunch::Configured {
                runner: "python".into(),
                entrypoint: path.into()
            },
        );
        assert_eq!(manifest.agent_provider.as_deref(), Some(path));
        let expected = ManifestCommand {
            program: ManifestProgram::RelativePath(path.into()),
            args: vec![],
        };
        assert_eq!(manifest.build, Some(expected.clone()));
        assert_eq!(
            valid(&format!("runner \"exec\"\ncommand {path:?}")).launch,
            ManifestLaunch::Exec(expected),
        );
    }
}

#[test]
fn rejects_absolute_nul_and_directory_path_forms() {
    for path in [
        r#""/bin/plugin""#,
        r#""bin/plugin/""#,
        r#""bin/plugin/.""#,
        r#""bin/plugin/..""#,
        r#""bin/plu\u{0}gin""#,
    ] {
        for (field, prefix, expected) in [
            ("entrypoint", "runner \"python\"\n", CONFIGURED),
            (
                "agent-provider",
                EXEC_MANIFEST,
                r#"agent-provider "<relative file path>""#,
            ),
            ("command", "runner \"exec\"\n", EXEC),
            ("build", EXEC_MANIFEST, BUILD),
        ] {
            let input = format!("{prefix}{field} {path}");
            assert_diagnostic(&invalid(&input), field, expected, span_of(&input, path));
        }
    }
    for path in [r#""""#, r#"".""#, r#""..""#] {
        for (field, prefix, expected) in [
            ("entrypoint", "runner \"python\"\n", CONFIGURED),
            (
                "agent-provider",
                EXEC_MANIFEST,
                r#"agent-provider "<relative file path>""#,
            ),
        ] {
            let input = format!("{prefix}{field} {path}");
            assert_diagnostic(&invalid(&input), field, expected, span_of(&input, path));
        }
    }
}

#[test]
fn validates_programs_and_preserves_argv_for_command_and_build() {
    let argv = r#""tool" "" "two words" "." "..""#;
    let manifest = valid(&format!("runner \"exec\"\ncommand {argv}\nbuild {argv}"));
    let expected = ManifestCommand {
        program: ManifestProgram::Lookup("tool".into()),
        args: vec!["".into(), "two words".into(), ".".into(), "..".into()],
    };
    assert_eq!(manifest.launch, ManifestLaunch::Exec(expected.clone()));
    assert_eq!(manifest.build, Some(expected));

    for (entry, tokens) in [
        (r#""""#, r#""""#),
        (r#"".""#, r#"".""#),
        (r#""..""#, r#""..""#),
        (r#""to\u{0}ol""#, r#""to\u{0}ol""#),
        (r#""arg\u{0}""#, r#""tool" "arg\u{0}""#),
    ] {
        for (field, prefix, expected) in [
            ("command", "runner \"exec\"\n", EXEC),
            ("build", EXEC_MANIFEST, BUILD),
        ] {
            let input = format!("{prefix}{field} {tokens}");
            assert_diagnostic(&invalid(&input), field, expected, span_of(&input, entry));
        }
    }
}

pub(super) fn documentation_example(heading: &str) -> &'static str {
    let docs = include_str!("../../../docs/PLUGIN_RUNNERS.md");
    let heading = format!("\n### {heading}\n");
    let (_, after) = docs.split_once(&heading).unwrap();
    let section = after.split("\n##").next().unwrap();
    let mut fences = section.split("```kdl\n");
    fences.next().unwrap();
    let (fixture, _) = fences.next().unwrap().split_once("\n```").unwrap();
    assert!(
        fences.next().is_none(),
        "duplicate KDL fence under {heading}"
    );
    fixture
}

#[test]
fn validates_the_documented_configured_runner_example() {
    let manifest = valid(documentation_example("Configured runner example"));
    assert_eq!(
        manifest.launch,
        ManifestLaunch::Configured {
            runner: "python".into(),
            entrypoint: "./plugin.py".into(),
        }
    );
    assert_eq!(manifest.build, None);
}

#[test]
fn validates_the_documented_exec_with_build_example() {
    let manifest = valid(documentation_example("Exec with build example"));
    assert_eq!(
        manifest.launch,
        ManifestLaunch::Exec(ManifestCommand {
            program: ManifestProgram::RelativePath("./target/release/my-plugin".into()),
            args: vec!["--mode".into(), "stdio".into()],
        }),
    );
    assert_eq!(
        manifest.build,
        Some(ManifestCommand {
            program: ManifestProgram::Lookup("cargo".into()),
            args: vec![
                "build".into(),
                "--release".into(),
                "--bin".into(),
                "my-plugin".into()
            ],
        }),
    );
}

#[test]
fn launch_shape_uses_only_the_first_runner_and_keeps_the_whole_node() {
    for (field, annotation, runners, expected) in [
        ("entrypoint", true, "", CONFIGURED),
        (
            "entrypoint",
            true,
            "runner \"steel\"\nrunner \"exec\"",
            CONFIGURED,
        ),
        (
            "command",
            false,
            "runner \"python\" {}\nrunner \"python\"",
            EXEC,
        ),
    ] {
        assert_launch_shape(field, annotation, runners, true, expected);
    }
    for (field, runner, expected) in [
        ("entrypoint", "exec", EXEC),
        ("command", "python", CONFIGURED),
        ("command", "exec", EXEC),
        ("entrypoint", "python", CONFIGURED),
    ] {
        for annotation in [true, false] {
            for first in [true, false] {
                assert_launch_shape(
                    field,
                    annotation,
                    &format!("runner \"{runner}\""),
                    first,
                    expected,
                );
            }
        }
    }
}

fn assert_launch_shape(field: &str, annotation: bool, runners: &str, first: bool, expected: &str) {
    let mut document = parsed(runners);
    let mut node = declaration_node(field, "x".into());
    node.name_mut().set_span(26..29);
    let detail = if annotation {
        node.set_ty("tag");
        "node type annotations are forbidden"
    } else {
        node.set_children(KdlDocument::new());
        "child blocks are forbidden"
    };
    let index = if first { 0 } else { document.nodes().len() };
    document.nodes_mut().insert(index, node);
    let error = validate_manifest(Path::new(SOURCE), &document).unwrap_err();
    drop(document);
    assert_diagnostic(
        &error,
        field,
        expected,
        Some(ManifestSpan {
            byte_offset: 25,
            byte_len: 20,
        }),
    );
    assert_eq!(error.detail, detail);
}

#[test]
fn duplicate_launch_precedes_shape_and_shallow_rejection_keeps_children() {
    let mut document = parsed("runner \"exec\"\nentrypoint \"a\"\nentrypoint \"b\" {}");
    let mut children = KdlDocument::new();
    for _ in 0..64 {
        let mut node = KdlNode::new("runner");
        node.set_children(children);
        children = KdlDocument::new();
        children.nodes_mut().push(node);
    }
    document.nodes_mut()[2].set_children(children);
    let error = validate_manifest(Path::new(SOURCE), &document).unwrap_err();
    assert_eq!(error.detail, "duplicate declaration");
    assert_eq!(error.expected, CONFIGURED);
    document.nodes_mut().remove(1);
    let error = validate_manifest(Path::new(SOURCE), &document).unwrap_err();
    assert_eq!(error.detail, "child blocks are forbidden");
    assert_eq!(error.expected, EXEC);
    assert_eq!(document.nodes()[1].children().unwrap().nodes().len(), 1);
}

#[test]
fn incomplete_keycaps_and_unrelated_selectors_stay_escaped() {
    for text in [
        "\u{fe0f}",
        "1\u{fe0f}",
        "x\u{fe0f}\u{20e3}",
        "#\u{fe0f}\n\u{20e3}",
    ] {
        for rendered in renderings(&Excerpt(text.as_bytes())) {
            assert!(rendered.contains(r"\xef\xb8\x8f"));
            assert!(!rendered.contains(['\u{fe0f}', '\n']));
        }
    }
}

#[test]
fn validates_workspace_member_build_example() {
    let manifest = valid(documentation_example("Workspace member example"));
    assert_eq!(
        manifest.build.unwrap().program,
        ManifestProgram::RelativePath("./build.sh".into())
    );
    let ManifestLaunch::Exec(command) = manifest.launch else {
        panic!()
    };
    assert_eq!(
        command.program,
        ManifestProgram::RelativePath("./bin/my-plugin".into())
    );
}

#[test]
fn complete_manifest_inventory() {
    use PaneDeclaration::{Always, None as Headless, Unless};
    use PermissionType::{PluginData, ReadApplicationState, ReadFiles, RunCommands};
    let configured = |runner: &str, entrypoint: &str| ManifestLaunch::Configured {
        runner: runner.into(),
        entrypoint: entrypoint.into(),
    };
    let exec = |program: &str, args: &[&str]| {
        ManifestLaunch::Exec(ManifestCommand {
            program: ManifestProgram::RelativePath(program.into()),
            args: args.iter().map(|s| s.to_string()).collect(),
        })
    };
    let mode = &["--mode", "stdio"];
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs");
    let mut examples = Vec::new();
    for path in std::fs::read_dir(&docs)
        .unwrap()
        .map(|e| e.unwrap().path())
        .chain([docs.join("../assets/skills/yinz-plugins/SKILL.md")])
    {
        if path.extension().is_none_or(|s| s != "md") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for fence in text.split("```").skip(1).step_by(2) {
            if fence
                .lines()
                .any(|l| l.trim_start().starts_with("runner \""))
            {
                let (lang, body) = fence.split_once('\n').unwrap();
                assert_eq!(lang, "kdl", "{path:?}");
                examples.push(body.trim().to_owned());
            }
        }
    }
    let provider = "runner \"exec\"\ncommand \"./runner\"\nagent-provider \"./provider.json\"";
    // docs/PLUGIN_SDK.md, "Adding a section".
    let section = "name \"lab\"\nversion \"0.1.0\"\nrunner \"exec\"\ncommand \"./lab\"\npermissions \"RunCommands\"";
    let hello = "runner \"exec\"\ncommand \"./target/release/hello-yinz\"\npane";
    let mut required = vec![provider, section, hello];
    for heading in [
        "Walkthrough manifest",
        "Configured runner example",
        "Exec with build example",
        "Workspace member example",
    ] {
        required.push(documentation_example(heading));
    }
    examples.sort();
    required.sort();
    assert_eq!(examples, required);
    let clock = include_str!("../../../example-plugins/rust-clock/plugin.kdl");
    let rustdoc = include_str!("../../../yinz-plugin-sdk/src/lib.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("//! "))
        .collect::<Vec<_>>()
        .join("\n");
    let worker = rustdoc
        .split_once("```text\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    for (text, launch, pane, permissions, workers) in [
        (provider, exec("./runner", &[]), Headless, vec![], vec![]),
        (
            hello,
            exec("./target/release/hello-yinz", &[]),
            Always,
            vec![],
            vec![],
        ),
        (
            section,
            exec("./lab", &[]),
            Headless,
            vec![RunCommands],
            vec![],
        ),
        (
            documentation_example("Walkthrough manifest"),
            configured("demo", "a"),
            Always,
            vec![],
            vec![],
        ),
        (
            documentation_example("Configured runner example"),
            configured("python", "./plugin.py"),
            Unless {
                key: "view".into(),
                value: "headless".into(),
            },
            vec![ReadFiles, PluginData],
            vec!["index", "refresh"],
        ),
        (
            documentation_example("Exec with build example"),
            exec("./target/release/my-plugin", mode),
            Always,
            vec![ReadApplicationState],
            vec![],
        ),
        (
            documentation_example("Workspace member example"),
            exec("./bin/my-plugin", mode),
            Always,
            vec![],
            vec![],
        ),
        (
            clock,
            exec("./rust-clock", &[]),
            Always,
            vec![RunCommands],
            vec![],
        ),
        (
            worker,
            exec("./hello-yinz", &[]),
            Headless,
            vec![],
            vec!["echo"],
        ),
    ] {
        let manifest = parse_manifest(Path::new("plugin.kdl"), text).unwrap();
        assert_eq!(manifest.launch, launch);
        assert_eq!(manifest.pane, pane);
        assert_eq!(manifest.permissions, permissions);
        assert_eq!(manifest.workers, workers);
    }
}
