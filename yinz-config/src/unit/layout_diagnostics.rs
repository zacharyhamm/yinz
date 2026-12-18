use super::*;
use yinz_types::data::LayoutDiagnostic;

#[test]
fn source_errors_show_their_location_and_help() {
    assert_eq!(format_source("layout { pane; }").unwrap(), "");
    let text = format_source("layout { pane size=oops; }").unwrap();
    for expected in ["parse_layout_api", "size=oops", HELP] {
        assert!(text.contains(expected), "{text}");
    }
}

#[test]
fn parser_errors_keep_their_file_and_syntax_errors_list_causes() {
    let text = format_error(LayoutParsingError::KdlError {
        kdl_error: Box::new(LayoutDiagnostic {
            error_message: "unknown pane property".into(),
            offset: Some(14),
            len: Some(4),
            help_message: Some("replaced by the layout help link".into()),
        }),
        file_name: "/layouts/broken.kdl".into(),
        source_code: "layout { pane oops; }".into(),
    })
    .unwrap();
    for expected in [
        "/layouts/broken.kdl",
        "unknown pane property",
        "pane oops",
        HELP,
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("replaced by"), "{text}");
    let syntax = format_error(LayoutParsingError::SyntaxError).unwrap();
    assert!(syntax.contains("Missing `;`"), "{syntax}");
}

#[test]
fn source_never_reads_contents_files() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing");
    for pane in [
        format!("pane contents_file={missing:?};"),
        format!("floating_panes {{ pane contents_file={missing:?}; }};"),
    ] {
        // Reading the missing file would be reported as an error.
        assert_eq!(format_source(&format!("layout {{ {pane} }}")).unwrap(), "");
    }
}
