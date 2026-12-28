use super::tests::documentation_example;
use super::*;
use kdl::{KdlError, KdlIdentifier};
use std::ops::Range;

const SOURCE: &str = "./checkout//tools/../tools/plugin.kdl";
const EXEC_PREFIX: &str = "runner \"exec\"\r\ncommand \"demo\" ";
const EXEC_DOCUMENT: &str = "runner \"exec\"\r\ncommand \"demo\"\r\n";
const DOCUMENT_FORM: &str = "a top-level manifest declaration";

fn valid(input: &str) -> PluginManifest {
    parse_manifest(Path::new(SOURCE), input)
        .unwrap_or_else(|error| panic!("invalid manifest {input:?}: {error}"))
}

fn pinned(input: &str) -> KdlDocument {
    input
        .parse()
        .unwrap_or_else(|error| panic!("pinned KDL rejected {input:?}: {error:?}"))
}

fn agrees_with_pinned(input: &str) -> PluginManifest {
    let manifest = valid(input);
    assert_eq!(
        manifest,
        validate_manifest(Path::new(SOURCE), &pinned(input)).unwrap(),
        "{input:?}"
    );
    manifest
}

fn assert_exec(manifest: &PluginManifest, args: &[&str], pane: PaneDeclaration) {
    let ManifestLaunch::Exec(command) = &manifest.launch else {
        panic!("expected an exec launch, got {manifest:?}");
    };
    assert_eq!(command.program, ManifestProgram::Lookup("demo".into()));
    assert_eq!(command.args, args);
    assert_eq!(manifest.pane, pane);
}

fn oracle_exec(input: &str, args: &[&str], pane: PaneDeclaration) {
    assert_exec(&agrees_with_pinned(input), args, pane);
}

fn assert_syntax(
    input: &str,
    field: &str,
    expected: &str,
    span: Range<usize>,
    location: (usize, usize),
    detail: &str,
) {
    let error = parse_manifest(Path::new(SOURCE), input).unwrap_err();
    let ManifestTextError::Syntax {
        diagnostic,
        line,
        column,
    } = error
    else {
        panic!("expected syntax error in {input:?}, got {error}");
    };
    assert_eq!(
        diagnostic.source_path.as_os_str(),
        Path::new(SOURCE).as_os_str()
    );
    assert_eq!(diagnostic.field, field);
    assert_eq!(diagnostic.expected, expected);
    assert_eq!(
        diagnostic.span,
        Some(ManifestSpan {
            byte_offset: span.start,
            byte_len: span.len(),
        })
    );
    assert_eq!((line, column), location);
    assert!(diagnostic.detail.contains(detail), "{diagnostic}");
}

fn pinned_error(input: &str) -> KdlError {
    input.parse::<KdlDocument>().unwrap_err()
}

fn assert_pinned_error(error: &KdlError, span: Range<usize>, label: Option<&str>) {
    assert_eq!(error.span.offset(), span.start, "{error:?}");
    assert_eq!(error.span.len(), span.len(), "{error:?}");
    assert_eq!(error.label, label, "{error:?}");
}

#[test]
fn parses_both_complete_documentation_examples() {
    let configured = agrees_with_pinned(documentation_example("Configured runner example"));
    assert_eq!(
        configured,
        PluginManifest {
            launch: ManifestLaunch::Configured {
                runner: "python".into(),
                entrypoint: "./plugin.py".into(),
            },
            pane: PaneDeclaration::Unless {
                key: "view".into(),
                value: "headless".into(),
            },
            workers: vec!["index".into(), "refresh".into()],
            permissions: vec![PermissionType::ReadFiles, PermissionType::PluginData],
            agent_provider: Some("./provider.json".into()),
            build: None,
            name: Some("Project tools".into()),
            version: Some("1.0".into()),
        }
    );
    let exec = agrees_with_pinned(documentation_example("Exec with build example"));
    assert_eq!(
        exec,
        PluginManifest {
            launch: ManifestLaunch::Exec(ManifestCommand {
                program: ManifestProgram::RelativePath("./target/release/my-plugin".into()),
                args: vec!["--mode".into(), "stdio".into()],
            }),
            pane: PaneDeclaration::Always,
            workers: vec![],
            permissions: vec![PermissionType::ReadApplicationState],
            agent_provider: None,
            build: Some(ManifestCommand {
                program: ManifestProgram::Lookup("cargo".into()),
                args: ["build", "--release", "--bin", "my-plugin"]
                    .map(String::from)
                    .into(),
            }),
            name: Some("My plugin".into()),
            version: Some("1.0".into()),
        }
    );
}

#[test]
fn enforces_the_inclusive_utf8_byte_limit_before_framing() {
    let limit = 65_536;
    let pad = '\u{00a0}';
    let mut manifest = EXEC_DOCUMENT.to_owned();
    manifest.push_str(&pad.to_string().repeat((limit - manifest.len()) / 2));
    manifest.push(' ');
    assert_eq!(manifest.len(), limit);
    assert_exec(&valid(&manifest), &[], PaneDeclaration::None);
    manifest.push(' ');
    let mut trivia = pad.to_string().repeat(limit / 2);
    let Err(ManifestTextError::Validation(diagnostic)) = parse_manifest(Path::new(SOURCE), &trivia)
    else {
        panic!("expected input at the limit to reach validation");
    };
    assert_eq!(diagnostic.field, "runner");
    assert_eq!(diagnostic.span, None);
    trivia.push(' ');
    for (oversized, location) in [(&manifest, (3, 32_754)), (&trivia, (1, 32_769))] {
        assert_eq!(oversized.len(), limit + 1);
        assert_syntax(
            oversized,
            "document",
            DOCUMENT_FORM,
            limit..limit,
            location,
            "65,536 bytes",
        );
    }

    let bisected = format!(" {}{pad}", pad.to_string().repeat(limit / 2 - 1));
    assert_eq!(bisected.len(), limit + 1);
    assert_syntax(
        &bisected,
        "document",
        DOCUMENT_FORM,
        limit - 1..limit - 1,
        (1, 32_769),
        "65,536 bytes",
    );
}

#[test]
fn public_text_diagnostics_preserve_short_printable_unicode() {
    let label = Path::new("./Cafe\u{301}/工房/plugin.kdl");
    let error = parse_manifest(label, r#""nam\u{301}e" "value""#).unwrap_err();
    assert!(error
        .to_string()
        .starts_with("./Cafe\u{301}/工房/plugin.kdl at byte 0: nam\u{301}e:"));
    for debug in [format!("{error:?}"), format!("{error:#?}")] {
        assert!(debug.contains(r#"source_path: "./Café/工房/plugin.kdl""#));
        assert!(debug.contains(r#"field: "naḿe""#));
    }
    let ManifestTextError::Validation(diagnostic) = error else {
        panic!("expected a validation error, got {error:?}");
    };
    assert_eq!(diagnostic.source_path.as_os_str(), label.as_os_str());
    assert_eq!(diagnostic.field, "nam\u{301}e");
    assert_eq!(diagnostic.span.unwrap().byte_offset, 0);

    let label = Path::new("./工房/設定\u{34f}\n\u{202e}/plugin.kdl");
    let error = parse_manifest(label, "runner /-").unwrap_err();
    for rendered in super::tests::renderings(&error) {
        assert!(rendered.contains(r#""./工房/設定\xcd\x8f\n\xe2\x80\xae/plugin.kdl""#));
        assert!(!rendered.contains("設定\n"));
        assert!(!rendered.contains(['\u{202e}', '\u{34f}']));
    }
    let ManifestTextError::Syntax { diagnostic, .. } = error else {
        panic!("expected a syntax error, got {error:?}");
    };
    assert_eq!(diagnostic.source_path.as_os_str(), label.as_os_str());
}

#[cfg(unix)]
#[test]
fn public_text_diagnostics_escape_raw_labels_and_clip_on_original_byte_boundaries() {
    use super::tests::renderings;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let mut raw_label = b"./raw-\xfe\n".to_vec();
    raw_label.resize(255, b's');
    raw_label.extend(b"QSourceTail");
    let label = Path::new(OsStr::from_bytes(&raw_label));
    for (offset, escaped_suffix) in [
        (254, r#"\xc3\xa9" [truncated]"#),
        (255, r#"\xc3" [truncated]"#),
    ] {
        let field = format!("{}éFieldTail", "f".repeat(offset));
        for (suffix, is_syntax) in [(" /-", true), (" \"value\"", false)] {
            let text = format!("\"{field}\"{suffix}");
            let error = parse_manifest(label, &text).unwrap_err();
            let diagnostic = match &error {
                ManifestTextError::Syntax {
                    diagnostic, line, ..
                } => {
                    assert!(is_syntax);
                    assert_eq!(*line, 1);
                    diagnostic
                },
                ManifestTextError::Validation(diagnostic) => {
                    assert!(!is_syntax);
                    diagnostic
                },
            };
            assert_eq!(diagnostic.source_path.as_os_str().as_bytes(), raw_label);
            assert_eq!(diagnostic.field, field);
            assert_eq!(diagnostic.admission_reason(), None);
            for rendered in renderings(&error).into_iter().chain(renderings(diagnostic)) {
                assert!(rendered.len() <= 5 * 1024);
                assert!(rendered.contains(r"\xfe\n"), "{rendered}");
                assert!(rendered.contains("sQ\" [truncated]"), "{rendered}");
                assert!(rendered.contains(escaped_suffix), "{rendered}");
                assert!(!rendered.contains("SourceTail"), "{rendered}");
                assert!(!rendered.contains("FieldTail"), "{rendered}");
                assert!(!rendered.contains('\u{fffd}'), "{rendered}");
                if offset == 255 {
                    assert!(!rendered.contains(r"\xa9"), "{rendered}");
                }
            }
        }
    }
}

fn block_comment(depth: usize) -> String {
    format!("{}pad{}", "/* ".repeat(depth), " */".repeat(depth))
}

#[test]
fn bounds_comments_and_pending_slashdashes_independently() {
    let sixteen = "/-".repeat(16);
    let seventeen = format!("{sixteen}/-");
    let discarded = "r\"off\" ".repeat(16);
    let comment = block_comment(16);
    oracle_exec(
        &format!("{EXEC_PREFIX}{sixteen}{comment}{discarded}r\"kept\""),
        &["kept"],
        PaneDeclaration::None,
    );
    oracle_exec(
        &format!("{EXEC_PREFIX}{sixteen}{discarded}r\"kept\""),
        &["kept"],
        PaneDeclaration::None,
    );
    assert_syntax(
        &format!("{EXEC_PREFIX}{seventeen}{discarded}r\"kept\""),
        "command",
        EXEC,
        62..64,
        (2, 48),
        "more than 16 pending slashdash targets",
    );
    let disabled_nodes = "name \"off\"\r\n".repeat(16);
    oracle_exec(
        &format!("{sixteen}{disabled_nodes}{EXEC_DOCUMENT}"),
        &[],
        PaneDeclaration::None,
    );
    assert_syntax(
        &format!("{seventeen}{disabled_nodes}{EXEC_DOCUMENT}"),
        "document",
        DOCUMENT_FORM,
        32..34,
        (1, 33),
        "more than 16 pending slashdash targets",
    );

    let entry_markers = "/-".repeat(15);
    let entries = "r\"off\" ".repeat(15);
    oracle_exec(
        &format!("/-name {entry_markers}{entries}\r\n{EXEC_DOCUMENT}"),
        &[],
        PaneDeclaration::None,
    );
    assert_syntax(
        &format!("/-name {sixteen}{discarded}\r\n{EXEC_DOCUMENT}"),
        "name",
        r#"name "<string>""#,
        37..39,
        (1, 38),
        "more than 16 pending slashdash targets",
    );

    oracle_exec(
        &format!("{comment}{EXEC_DOCUMENT}"),
        &[],
        PaneDeclaration::None,
    );
    assert_syntax(
        &format!("{}{EXEC_DOCUMENT}", block_comment(17)),
        "document",
        DOCUMENT_FORM,
        48..50,
        (1, 49),
        "more than 16 open block comments",
    );
    assert_syntax(
        &format!("{EXEC_PREFIX}{}", block_comment(17)),
        "command",
        EXEC,
        78..80,
        (2, 64),
        "more than 16 open block comments",
    );
}

#[test]
fn scans_dense_flat_comments_and_reports_incomplete_trivia() {
    let body = "* / ".repeat((65_536 - EXEC_DOCUMENT.len() - 4) / 4);
    let source = format!("/*{body}*/{EXEC_DOCUMENT}");
    assert_exec(&valid(&source), &[], PaneDeclaration::None);

    assert_syntax(
        "/* /* pad */",
        "document",
        DOCUMENT_FORM,
        0..2,
        (1, 1),
        "unterminated block comment",
    );
    assert_syntax(
        &format!("{EXEC_PREFIX}/* /* pad */"),
        "command",
        EXEC,
        30..32,
        (2, 16),
        "unterminated block comment",
    );
    assert_syntax(
        &format!("{EXEC_PREFIX}/-true\\"),
        "command",
        EXEC,
        36..37,
        (2, 22),
        "line escape",
    );
    assert_syntax(
        &format!("{EXEC_PREFIX}/-// tail"),
        "command",
        EXEC,
        32..32,
        (2, 18),
        "target after slashdash",
    );
    assert_syntax(
        &format!("{EXEC_PREFIX}/-\\// tail"),
        "command",
        EXEC,
        40..40,
        (2, 26),
        "target after slashdash",
    );
    let document = format!("{EXEC_DOCUMENT}/-/-\r\n// heading\r\nname \"off\"\r\n");
    assert_syntax(
        &document,
        "document",
        DOCUMENT_FORM,
        document.len()..document.len(),
        (6, 1),
        "target after slashdash",
    );
}

#[test]
fn releases_each_completed_slashdash_target() {
    let mut input = EXEC_PREFIX.to_owned();
    let args: Vec<_> = (1..=17).map(|i| format!("kept-{i}")).collect();
    for arg in &args {
        input.push_str(&format!(" /-r\"off\"r\"{arg}\""));
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    oracle_exec(&input, &args, PaneDeclaration::None);
    oracle_exec(
        &format!("/-// heading\r\n/-name \"off\"\r\nunknown 1\r\n/-runner \"steel\"\r\n{EXEC_DOCUMENT}/-command false"),
        &[], PaneDeclaration::None,
    );
    let leading_semicolon = format!(";{EXEC_DOCUMENT}");
    pinned_error(&leading_semicolon);
    assert_syntax(
        &leading_semicolon,
        "document",
        DOCUMENT_FORM,
        0..0,
        (1, 1),
        "declaration name",
    );
}

#[test]
fn forbids_structural_openers_in_live_and_disabled_syntax() {
    for (tail, offset, detail) in [
        ("{}", 0, "child blocks"),
        ("/-{}", 2, "child blocks"),
        ("(tag)\"off\"", 0, "value type annotations"),
        ("/-(tag)\"off\"", 2, "value type annotations"),
        ("key=(tag)\"off\"", 4, "value type annotations"),
        ("/-key=(tag)\"off\"", 6, "value type annotations"),
    ] {
        let source = format!("{EXEC_PREFIX}{tail}");
        pinned(&source);
        let start = EXEC_PREFIX.len() + offset;
        assert_syntax(
            &source,
            "command",
            EXEC,
            start..start + 1,
            (2, 16 + offset),
            detail,
        );
    }
    let disabled_node = format!("{EXEC_DOCUMENT}/-name {{}}");
    pinned(&disabled_node);
    assert_syntax(
        &disabled_node,
        "name",
        r#"name "<string>""#,
        38..39,
        (3, 8),
        "child blocks",
    );
    for (tail, start, column) in [
        (r#"/*界é*/(tag)"command" "demo""#, 24, 7),
        (
            "/- /*界é*/(tag)r#\"command\"# \"off\"\r\ncommand \"demo\"",
            27,
            10,
        ),
    ] {
        let source = format!("runner \"exec\"\r\n{tail}");
        pinned(&source);
        assert_syntax(
            &source,
            "command",
            EXEC,
            start..start + 1,
            (2, column),
            "node type annotations",
        );
    }
    assert_syntax(
        "(bad tag)pane",
        "document",
        DOCUMENT_FORM,
        0..1,
        (1, 1),
        "node type annotations",
    );
}

#[test]
fn rejects_reserved_bare_declaration_names_before_decoding() {
    for keyword in ["true", "false", "null"] {
        for (marker, start, column) in [("", 31, 1), ("/-", 33, 3)] {
            let source = format!("{EXEC_DOCUMENT}{marker}{keyword} \"off\"\r\n");
            pinned_error(&source);
            assert_syntax(
                &source,
                "document",
                DOCUMENT_FORM,
                start..start,
                (3, column),
                "reserved keyword",
            );
        }
    }
    oracle_exec(
        &format!("{EXEC_DOCUMENT}/-\"true\" \"off\"\r\n/-r#\"null\"# \"off\"\r\n"),
        &[],
        PaneDeclaration::None,
    );
}

#[test]
fn distinguishes_complete_and_pending_targets_at_bare_terminators() {
    for (ending, following_pane) in [
        ("", PaneDeclaration::None),
        ("\r\npane\r\n", PaneDeclaration::Always),
        (";pane\r\n", PaneDeclaration::Always),
        ("// tail", PaneDeclaration::None),
        ("// tail\r\npane\r\n", PaneDeclaration::Always),
    ] {
        oracle_exec(
            &format!("{EXEC_PREFIX}/-r\"off\"{ending}"),
            &[],
            following_pane,
        );
        let pending = format!("{EXEC_PREFIX}/-/-r\"off\"{ending}");
        assert_pinned_error(&pinned_error(&pending), 30..40, Some("slashdash"));
        assert_syntax(
            &pending,
            "command",
            EXEC,
            40..40,
            (2, 26),
            "target after slashdash",
        );
    }
    oracle_exec(
        &format!("{EXEC_PREFIX}/-r\"off\"\\// tail\r\nr\"kept\""),
        &["kept"],
        PaneDeclaration::None,
    );
    oracle_exec(
        &format!("{EXEC_PREFIX}/-/-r\"off\"\\// tail\r\nr\"kept\""),
        &[],
        PaneDeclaration::None,
    );

    for (follower, args) in [("r\"kept\"", ["kept"].as_slice()), ("", [].as_slice())] {
        oracle_exec(
            &format!("{EXEC_PREFIX}/-r\"off\"/*界\r\né*/{follower}\r\npane\r\n"),
            args,
            PaneDeclaration::Always,
        );
    }
}

#[test]
fn matches_all_pinned_newlines_in_trivia_and_diagnostics() {
    for nl in [
        "\r\n", "\r", "\n", "\u{0085}", "\u{000c}", "\u{2028}", "\u{2029}",
    ] {
        let start = format!("runner \"exec\"{nl}command \"demo\"");
        for (tail, args) in [
            (format!(" \"kept\"{nl}pane{nl}"), ["kept"].as_slice()),
            (format!(" /-r\"off\"// tail{nl}pane{nl}"), [].as_slice()),
            (
                format!("{nl}/-// doc{nl}name \"off\"{nl}pane{nl}"),
                [].as_slice(),
            ),
            (format!(" \\{nl}r\"kept\"{nl}pane{nl}"), ["kept"].as_slice()),
            (
                format!(" \\// tail{nl}r\"kept\"{nl}pane{nl}"),
                ["kept"].as_slice(),
            ),
        ] {
            oracle_exec(&format!("{start}{tail}"), args, PaneDeclaration::Always);
        }
        let pending = format!("{start} \"界\" /-/-r\"off\"// tail{nl}pane{nl}");
        let offset = 44 + nl.len();
        let oracle = pinned_error(&pending);
        assert_eq!(oracle.span.offset() + oracle.span.len(), offset);
        assert_eq!(oracle.label, Some("slashdash"));
        assert_syntax(
            &pending,
            "command",
            EXEC,
            offset..offset,
            (2, 30),
            "target after slashdash",
        );

        let bad_quote = format!("{start} \\// tail{nl}r\"界\" \"bad\\q\"");
        let offset = 48 + 2 * nl.len();
        assert_pinned_error(&pinned_error(&bad_quote), offset..offset, None);
        assert_syntax(
            &bad_quote,
            "command",
            EXEC,
            offset..offset,
            (3, 11),
            "invalid identifier",
        );
    }
    let bad_space = "runner\u{000b}\"exec\"\r\ncommand \"demo\"";
    pinned_error(bad_space);
    assert_syntax(bad_space, "runner", RUNNER, 6..6, (1, 7), "node space");
    oracle_exec(
        &format!("{EXEC_PREFIX}// tail\u{000b}pane\r\n"),
        &[],
        PaneDeclaration::None,
    );
}

#[test]
fn matches_all_pinned_horizontal_spaces_and_requires_a_real_continuation() {
    let spaces = ['\t', ' ', '\u{00a0}', '\u{1680}']
        .into_iter()
        .chain('\u{2000}'..='\u{200a}')
        .chain(['\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}']);
    for h in spaces {
        oracle_exec(
            &format!("{h}runner \"exec\"\r\n{h}command \"demo\" \"kept\"\r\n{h}pane\r\n{h}"),
            &["kept"],
            PaneDeclaration::Always,
        );
        oracle_exec(
            &format!("runner{h}\"exec\"\r\ncommand{h}\"demo\"{h}r\"kept\"\r\npane\r\n"),
            &["kept"],
            PaneDeclaration::Always,
        );
        for (markers, args) in [("/-", ["kept"].as_slice()), ("/-/-", [].as_slice())] {
            oracle_exec(
                &format!("{EXEC_PREFIX}{markers}r\"off\" \\{h}/* pad\r\nbody */{h}\r\nr\"kept\"\r\npane\r\n"),
                args, PaneDeclaration::Always,
            );
        }
        let no_external_break =
            format!("{EXEC_PREFIX}/-/-r\"off\" \\{h}/* pad\r\nbody */{h}r\"kept\"\r\npane\r\n");
        let span = 41..57 + 2 * h.len_utf8();
        assert_pinned_error(
            &pinned_error(&no_external_break),
            span.clone(),
            Some("line escape starts here"),
        );
        assert_syntax(
            &no_external_break,
            "command",
            EXEC,
            span,
            (2, 27),
            "line escape",
        );
    }
}

#[test]
fn consumes_slashdash_separation_once() {
    let adjacent = "runner \"exec\"\r\ncommand \"demo\"/-r\"off\"r\"ok\"";
    let nested = format!("{EXEC_PREFIX}/-/-truefalser\"ok\"");
    for input in [adjacent, &nested] {
        oracle_exec(input, &["ok"], PaneDeclaration::None);
        oracle_exec(
            &format!("{input} r\"extra\""),
            &["ok", "extra"],
            PaneDeclaration::None,
        );
        let rejected = format!("{input}r\"extra\"");
        let offset = input.len();
        assert_pinned_error(&pinned_error(&rejected), 15..offset, Some("parsed node"));
        assert_syntax(
            &rejected,
            "command",
            EXEC,
            offset..offset,
            (2, offset - 14),
            "node space",
        );
    }
    assert_eq!(nested.len(), 48);
}

#[test]
fn keeps_raw_followers_after_exact_disabled_scalar_endpoints() {
    for tail in [
        r#"/-1e+2r"ok""#,
        r#"/-1.25e-2r"ok""#,
        r#"/-key=1e+2r"ok""#,
        r#"/-0o17r"ok""#,
        r#"/-key=0o17r"ok""#,
        r#"/-0x7fffffffffffffffr"ok""#,
        r#"/-key=0x7fffffffffffffffr"ok""#,
        r#"/-truer"ok""#,
        r#"/-falser"ok""#,
        r#"/-nullr"ok""#,
        r#"/-key=truer"ok""#,
        r#"/-key=nullr"ok""#,
        r#"/-truekey=truer"ok""#,
        r#"/-trueish=truer"ok""#,
        r#"/-nullkey=nullr"ok""#,
        r#"/-"true"=truer"ok""#,
        "/-true\u{feff}r\"ok\"",
        "/-true\\\r\nr\"ok\"",
        r#"/-r"off"r"ok""#,
        r#"/-key=r"off"r"ok""#,
        r##"/-r#"off"#r"ok""##,
        r##"/-key=r#"off"#r"ok""##,
        r#"/-/-truenullr"ok""#,
        r#"/-/-1+1=1r"ok""#,
        r#"/-/-/-nulltruefalser"ok""#,
        r#"/-/-0x8000000000000000=truer"ok""#,
    ] {
        oracle_exec(
            &format!("{EXEC_PREFIX}{tail}"),
            &["ok"],
            PaneDeclaration::None,
        );
    }

    for (tail, end, detail) in [
        (r#"/-/-1e=truer"ok""#, 36, "invalid float"),
        (r#"/-/-0b2=truer"ok""#, 36, "invalid binary"),
        (r#"/-/-0b=truer"ok""#, 36, "invalid binary"),
    ] {
        let input = format!("{EXEC_PREFIX}{tail}");
        assert_pinned_error(&pinned_error(&input), 34..end, Some(detail));
        assert_syntax(&input, "command", EXEC, 34..end, (2, 20), detail);
    }

    let in_range = format!(r#"{EXEC_PREFIX}/-/-0x7fffffffffffffff=truer"ok""#);
    assert_pinned_error(&pinned_error(&in_range), 30..52, Some("slashdash"));
    assert_syntax(&in_range, "command", EXEC, 52..52, (2, 38), "invalid value");

    let overflow = format!(r#"{EXEC_PREFIX}/-0x8000000000000000r"ok""#);
    assert_pinned_error(&pinned_error(&overflow), 15..33, Some("parsed node"));
    assert_syntax(&overflow, "command", EXEC, 33..33, (2, 19), "invalid value");
    let overflow_property = format!(r#"{EXEC_PREFIX}/-0x8000000000000000=true r"ok""#);
    let oracle = pinned(&overflow_property);
    let entries = oracle.nodes()[1].entries();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[1].name().unwrap().value(), "x8000000000000000");
    assert_eq!(entries[2].value().as_string(), Some("ok"));
    assert_validation(
        &overflow_property,
        "command",
        EXEC,
        33..55,
        "unexpected property \"x8000000000000000\"",
    );
}

#[test]
fn leaves_surplus_raw_closing_hashes_for_the_pending_outer_target() {
    for (raw, remainder) in [
        (r#"r"discarded""#, r#"#=truer"ok""#),
        (r##"r#"discarded"#"##, r#"#=truer"ok""#),
        (r###"r##"di"#scarded"##"###, r#"#=nullr"ok""#),
    ] {
        for key in ["", "foo="] {
            let source = format!("{EXEC_PREFIX}/-/-{key}{raw}{remainder}");
            oracle_exec(&source, &["ok"], PaneDeclaration::None);
        }
    }
}

#[test]
fn commits_only_after_recognizing_a_full_property_key() {
    for key in ["+1", "-1", r#""q""#, r##"r#"q"#"##] {
        oracle_exec(
            &format!(r#"{EXEC_PREFIX}/- {key}=1r"ok""#),
            &["ok"],
            PaneDeclaration::None,
        );
        let live = format!("{EXEC_PREFIX}{key}=1");
        assert_validation(
            &live,
            "command",
            EXEC,
            30..live.len(),
            "unexpected property",
        );
    }
    for key in [
        r#""/* /- (tag) {} // */""#,
        r##"r#"/* /- (tag) {} // */"#"##,
    ] {
        oracle_exec(
            &format!(r##"{EXEC_PREFIX}/- {key}=1r#"kept"#"##),
            &["kept"],
            PaneDeclaration::None,
        );
    }
    oracle_exec(
        &format!(r##"{EXEC_DOCUMENT}pane "unless"="view" r#"value"#="headless""##),
        &[],
        PaneDeclaration::Unless {
            key: "view".into(),
            value: "headless".into(),
        },
    );

    oracle_exec(
        &format!(r#"{EXEC_PREFIX}/-+0b2=truer"ok""#),
        &["ok"],
        PaneDeclaration::None,
    );
    let positional = format!("{EXEC_PREFIX}/-+0b2");
    assert_pinned_error(&pinned_error(&positional), 33..35, Some("invalid binary"));
    assert_syntax(
        &positional,
        "command",
        EXEC,
        33..35,
        (2, 19),
        "invalid binary",
    );
}

#[test]
fn never_skips_trivia_at_the_committed_property_value_cursor() {
    let command = format!("{EXEC_PREFIX}/-key=");
    let raw = r#"r"off"r"kept""#;
    oracle_exec(&format!("{command}{raw}"), &["kept"], PaneDeclaration::None);
    for insertion in [" ", "/* pad */", "// tail\r\n", "\\\r\n"] {
        let input = format!("{command}{insertion}{raw}");
        assert_pinned_error(&pinned_error(&input), 36..36, Some("invalid value"));
        assert_syntax(&input, "command", EXEC, 36..36, (2, 22), "invalid value");
    }
    let input = format!("{command}// tail\r\npane\r\n");
    assert_pinned_error(&pinned_error(&input), 36..36, Some("invalid value"));
    assert_syntax(&input, "command", EXEC, 36..36, (2, 22), "invalid value");

    let pane = "runner \"exec\"\r\n/*界é*/pane unless=";
    let pane_suffix = "\"view\" value=\"headless\"\r\ncommand \"demo\"\r\n";
    let disabled = "runner \"exec\"\r\ncommand \"demo\" /*界é*/ /- foo=";
    let disabled_suffix = "1r\"ok\"\r\n";
    oracle_exec(
        &format!("{pane}{pane_suffix}"),
        &[],
        PaneDeclaration::Unless {
            key: "view".into(),
            value: "headless".into(),
        },
    );
    oracle_exec(
        &format!("{disabled}{disabled_suffix}"),
        &["ok"],
        PaneDeclaration::None,
    );
    for (start, suffix, field, expected, offset, column) in [
        (pane, pane_suffix, "pane", PANE, 36, 19),
        (disabled, disabled_suffix, "command", EXEC, 47, 30),
    ] {
        for insertion in [" ", "/* comment */", "\u{feff}", "// tail\r\n", "\\\r\n"] {
            let source = format!("{start}{insertion}{suffix}");
            assert_pinned_error(
                &pinned_error(&source),
                offset..offset,
                Some("invalid value"),
            );
            assert_syntax(
                &source,
                field,
                expected,
                offset..offset,
                (2, column),
                "invalid value",
            );
        }
    }
}

#[test]
fn honors_escaped_quoted_delimiters_through_the_handoff_to_framing() {
    let live = concat!(
        "runner \"exec\"\r\n",
        r#"pane "unle\u{73}s"="vi\"ew\u{754c}" "val\u{75}e"="tail\\""#,
        "\r\n",
        r#""co\u{6d}mand" "demo" "arg\"/* /- (tag) {} // */\u{e9}" "end\\" r"kept""#,
    );
    oracle_exec(
        live,
        &["arg\"/* /- (tag) {} // */é", "end\\", "kept"],
        PaneDeclaration::Unless {
            key: "vi\"ew界".into(),
            value: "tail\\".into(),
        },
    );
    for tail in [
        r#"/-"end\\"r"kept""#,
        r#"/-"q\"//"r"kept""#,
        r#"/-key="end\\"r"kept""#,
        r#"/-key="q\"//"r"kept""#,
    ] {
        oracle_exec(
            &format!("{EXEC_PREFIX}{tail}"),
            &["kept"],
            PaneDeclaration::None,
        );
    }
    let property = r#"/- "q\"//\u{754c}\\"="drop\"/-\u{e9}\\"r"ok""#;
    oracle_exec(
        &format!("{EXEC_PREFIX}{property}"),
        &["ok"],
        PaneDeclaration::None,
    );
}

#[test]
fn preserves_identifier_error_precedence_and_true_eof_quote_points() {
    assert_syntax(
        &format!(r#"{EXEC_PREFIX}"end\\"#),
        "command",
        EXEC,
        36..36,
        (2, 22),
        "missing closing double quote",
    );
    oracle_exec(
        &format!(r#"{EXEC_PREFIX}"a\\b" r"a\b""#),
        &[r"a\b", r"a\b"],
        PaneDeclaration::None,
    );
    let bad_identifier = r#""bad\q""#;
    let isolated = bad_identifier.parse::<KdlIdentifier>().unwrap_err();
    assert_pinned_error(&isolated, 5..5, None);
    for tail in [bad_identifier, r#""bad\q"=1"#] {
        let source = format!("{EXEC_PREFIX}{tail}");
        assert_pinned_error(&pinned_error(&source), 35..35, None);
        assert_syntax(
            &source,
            "command",
            EXEC,
            35..35,
            (2, 21),
            "invalid identifier: unsupported escape, double a literal backslash",
        );
    }
    let value = format!(r#"{EXEC_PREFIX}valid="bad\q""#);
    assert_pinned_error(&pinned_error(&value), 36..41, Some("invalid value"));
    assert_syntax(&value, "command", EXEC, 36..41, (2, 22), "invalid value");

    for (tail, span, location, detail) in [
        (
            bad_identifier,
            37..37,
            (2, 23),
            "invalid identifier: unsupported escape, double a literal backslash",
        ),
        (
            r#""bad\q"=1"#,
            37..37,
            (2, 23),
            "invalid identifier: unsupported escape, double a literal backslash",
        ),
        (r#"foo="bad\q""#, 36..41, (2, 22), "invalid value"),
    ] {
        let source = format!(r#"{EXEC_PREFIX}/-{tail} r"ok""#);
        pinned_error(&source);
        assert_syntax(&source, "command", EXEC, span, location, detail);
    }

    let name = format!("{EXEC_DOCUMENT}\"pane");
    assert_pinned_error(&pinned_error(&name), 36..36, Some("string"));
    assert_syntax(&name, "document", DOCUMENT_FORM, 36..36, (3, 6), "string");
    oracle_exec(&format!("{name}\""), &[], PaneDeclaration::Always);

    let isolated = "\"okay".parse::<KdlIdentifier>().unwrap_err();
    assert_pinned_error(&isolated, 5..5, Some("string"));
    for (tail, offset, column) in [("\"okay", 35, 21), ("key=\"okay", 39, 25)] {
        let source = format!("{EXEC_PREFIX}{tail}");
        assert_pinned_error(&pinned_error(&source), offset..offset, Some("string"));
        assert_syntax(
            &source,
            "command",
            EXEC,
            offset..offset,
            (2, column),
            if tail.starts_with('"') {
                "missing closing double quote"
            } else {
                "string"
            },
        );
    }
}

#[test]
fn reports_decoded_fields_and_scalar_columns_on_original_multibyte_lines() {
    let source = "runner \"exec\"\r\n\"co\\u{6d}mand\" \"界\" \"bad\\q\"";
    assert_pinned_error(&pinned_error(source), 41..41, None);
    assert_syntax(
        source,
        "command",
        EXEC,
        41..41,
        (2, 25),
        "invalid identifier: unsupported escape, double a literal backslash",
    );

    let prefix = "runner \"exec\"\r\n/*界é*/command \"demo\" ";
    for (marker, offset, column) in [("", 44, 27), ("/-", 46, 29)] {
        for tail in [r#""bad\q""#, r#""bad\q"=1"#] {
            let source = format!("{prefix}{marker}{tail}");
            let isolated = r#""bad\q""#.parse::<KdlIdentifier>().unwrap_err();
            assert_pinned_error(&isolated, 5..5, None);
            if marker.is_empty() {
                assert_pinned_error(&pinned_error(&source), offset..offset, None);
            } else {
                assert_pinned_error(&pinned_error(&source), 39..46, Some("slashdash"));
            }
            assert_syntax(
                &source,
                "command",
                EXEC,
                offset..offset,
                (2, column),
                "invalid identifier: unsupported escape, double a literal backslash",
            );
        }
        let source = format!(r#"{prefix}{marker}foo="bad\q""#);
        let start = offset - 1;
        assert_pinned_error(
            &pinned_error(&source),
            start..start + 5,
            Some("invalid value"),
        );
        assert_syntax(
            &source,
            "command",
            EXEC,
            start..start + 5,
            (2, column - 1),
            "invalid value",
        );
    }
}

fn assert_validation(input: &str, field: &str, expected: &str, span: Range<usize>, detail: &str) {
    let source_path = Path::new(SOURCE);
    let Err(ManifestTextError::Validation(diagnostic)) = parse_manifest(source_path, input) else {
        panic!("expected validation error in {input:?}");
    };
    assert_eq!(
        diagnostic,
        validate_manifest(source_path, &pinned(input)).unwrap_err()
    );
    assert_eq!(diagnostic.source_path.as_os_str(), source_path.as_os_str());
    assert_eq!(diagnostic.field, field);
    assert_eq!(diagnostic.expected, expected);
    assert!(diagnostic.detail.contains(detail), "{diagnostic}");
    assert_eq!(
        diagnostic.span,
        Some(ManifestSpan {
            byte_offset: span.start,
            byte_len: span.len()
        })
    );
}

#[test]
fn preserves_live_ast_spans_through_disabled_tails() {
    let command = format!("{EXEC_PREFIX}other=1 /-r\"off\"// tail\r\n");
    assert_validation(
        &command,
        "command",
        EXEC,
        30..37,
        "unexpected property \"other\"",
    );
    let pane = format!("{EXEC_DOCUMENT}pane unless=\"界\" /-r\"off\"// tail\r\n");
    assert_validation(
        &pane,
        "pane",
        PANE,
        31..48,
        "both unless and value are required",
    );

    let unknown = concat!(
        "runner \"exec\"\r\n",
        r##"/*界é*/pane unless="view" /- "discarded" r#"unknown"#="value""##,
        "\r\ncommand \"demo\"\r\n",
    );
    let incomplete = "runner \"exec\"\r\n/*界é*/pane unless=\"view\" /- \"discarded\" /* trailer */\r\ncommand \"demo\"\r\n";
    for (source, span, spelling, column, detail) in [
        (
            unknown,
            58..78,
            r##"r#"unknown"#="value""##,
            41,
            "unknown property \"unknown\"",
        ),
        (
            incomplete,
            24..42,
            r#"pane unless="view""#,
            7,
            "both unless and value are required",
        ),
    ] {
        assert_validation(source, "pane", PANE, span.clone(), detail);
        assert_eq!(&source[span.clone()], spelling);
        let (line, prefix) = source[..span.start].rsplit_once("\r\n").unwrap();
        assert_eq!(line, "runner \"exec\"");
        assert_eq!(prefix.chars().count() + 1, column);
    }
}

#[test]
fn launch_shape_syntax_stops_at_the_opener() {
    for (runner, field, expected, start, brace) in [
        ("exec", "entrypoint", CONFIGURED, 14, 29),
        ("python", "command", EXEC, 16, 28),
    ] {
        assert_syntax(
            &format!("runner \"{runner}\"\n(tag){field} \"x\""),
            field,
            expected,
            start..start + 1,
            (2, 1),
            "node type annotations are forbidden",
        );
        assert_syntax(
            &format!("runner \"{runner}\"\n{field} \"x\" {{}}"),
            field,
            expected,
            brace..brace + 1,
            (2, brace - start + 1),
            "child blocks are forbidden",
        );
    }
}

#[test]
fn keycaps_in_source_and_decoded_field_keep_their_presentation() {
    for cap in ["1️⃣", "#️⃣", "*️⃣", "0\u{20e3}"] {
        let label = format!("./{cap}/plugin.kdl");
        let source = format!(r#""field{cap}" "x""#);
        let error = parse_manifest(Path::new(&label), &source).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with(&format!("{label} at byte 0: field{cap}:")),
            "{error}"
        );
        for debug in [format!("{error:?}"), format!("{error:#?}")] {
            assert!(debug.contains(&format!("source_path: \"{label}\"")));
            assert!(debug.contains(&format!("field: \"field{cap}\"")));
        }
        let ManifestTextError::Validation(diagnostic) = error else {
            panic!("{error}")
        };
        assert_eq!(
            diagnostic.source_path.as_os_str().as_encoded_bytes(),
            label.as_bytes()
        );
        assert_eq!(diagnostic.field, format!("field{cap}"));
        assert_eq!(
            diagnostic.span,
            Some(ManifestSpan {
                byte_offset: 0,
                byte_len: source.len()
            })
        );
    }
}

#[test]
fn multiline_unknown_field_is_escaped_but_keeps_its_source_span() {
    for node in ["\"a\\nb\" \"x\"", "\"a\nb\" \"x\""] {
        let error = parse_manifest(Path::new(SOURCE), &format!("  {node}\n")).unwrap_err();
        let display = error.to_string();
        assert_eq!(display.lines().count(), 1);
        assert!(display.contains(r#""a\nb": unknown manifest field"#));
        let ManifestTextError::Validation(diagnostic) = error else {
            panic!("{error}")
        };
        assert_eq!(diagnostic.field, "a\nb");
        assert_eq!(
            diagnostic.span,
            Some(ManifestSpan {
                byte_offset: 2,
                byte_len: node.len()
            })
        );
    }
}

pub(super) fn assert_context(error: &anyhow::Error, direct: &str, path: &Path, reason: &str) {
    let label = Excerpt::path(path).to_string();
    for message in [format!("{error:#}"), format!("{error:?}")] {
        for part in [direct, &label] {
            assert_eq!(message.matches(part).count(), 1, "{message}");
        }
        // A temporary directory name may repeat either diagnostic.
        let body = message.replacen(&label, "", 1);
        for part in ["loading test plugin", reason] {
            assert_eq!(body.matches(part).count(), 1, "{message}");
        }
    }
}

pub(super) const CONTEXT_CASES: [&str; 2] = [
    "runner \"exec\"\ncommand (tag)\"x\"",
    "runner \"exec\"\ncommand \".\"",
];

#[test]
fn contextual_parse_errors_keep_one_complete_diagnostic() {
    use yinz_runtime::errors::prelude::Context;
    for input in CONTEXT_CASES {
        let path = Path::new(SOURCE);
        let error = parse_manifest(path, input)
            .context("loading test plugin")
            .unwrap_err();
        let typed = error.downcast_ref::<ManifestTextError>().unwrap();
        let (diagnostic, len, reason, admission) = match typed {
            ManifestTextError::Syntax {
                diagnostic,
                line,
                column,
            } => {
                assert_eq!((*line, *column), (2, 9));
                assert!(typed.to_string().contains("line 2, column 9"));
                (diagnostic, 1, "value type annotations are forbidden", None)
            },
            ManifestTextError::Validation(diagnostic) => (
                diagnostic,
                3,
                "program must be nonempty, contain no NUL and differ from dot and dot-dot",
                Some(ManifestPathAdmissionReason::MalformedSpelling),
            ),
        };
        assert_eq!(diagnostic.source_path.as_os_str(), path.as_os_str());
        assert_eq!(diagnostic.field, "command");
        assert_eq!(diagnostic.expected, EXEC);
        assert_eq!(diagnostic.detail, reason);
        assert_eq!(diagnostic.admission_reason(), admission);
        assert_eq!(
            diagnostic.span,
            Some(ManifestSpan {
                byte_offset: 22,
                byte_len: len
            })
        );
        let direct = typed.to_string();
        assert!(direct.contains(&format!("at byte 22: command: {reason} (expected {EXEC})")));
        assert_context(&error, &direct, path, reason);
    }
}
