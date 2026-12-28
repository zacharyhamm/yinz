use super::*;

thread_local! {
    static OPENED: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn launch(opener: &str, uri: &str) -> Result<(), String> {
    OPENED.with_borrow_mut(|opened| opened.push((opener.to_owned(), uri.to_owned())));
    Ok(())
}

/// The openers run on this thread since the last call, with their URLs.
pub(crate) fn take_opened() -> Vec<(String, String)> {
    OPENED.take()
}

#[test]
fn only_an_allowed_url_reaches_the_opener() {
    let url = "https://example.com/?a=1&b=$(id)";
    open(url).unwrap();
    for refused in ["javascript:alert(1)", "vscode://x", "https://a b", "-h", ""] {
        assert!(open(refused).is_err(), "{refused:?}");
    }
    assert_eq!(
        take_opened(),
        [(opener().unwrap().to_owned(), url.to_owned())]
    );
}

#[test]
fn the_opener_is_named_for_this_platform() {
    if cfg!(target_os = "linux") {
        assert_eq!(opener(), Some("xdg-open"));
    } else if cfg!(target_os = "macos") {
        assert_eq!(opener(), Some("open"));
    } else if cfg!(windows) {
        assert_eq!(opener(), Some("ShellExecuteW"));
    } else {
        assert_eq!(opener(), None);
    }
}

fn narrow(wide: &[u16]) -> String {
    assert_eq!(wide.last(), Some(&0), "a wide string must end in NUL");
    String::from_utf16(&wide[..wide.len() - 1]).unwrap()
}

#[test]
fn the_windows_opener_passes_the_link_whole_to_the_open_verb() {
    let uri = "https://example.com/a b?q=\"x\"&y=%20|dir";
    let args = shell_execute_args(uri).unwrap();
    assert_eq!(narrow(&args.verb), "open");
    assert_eq!(narrow(&args.file), uri);
    assert_eq!(args.file.iter().filter(|unit| **unit == 0).count(), 1);
}

#[test]
fn the_windows_opener_keeps_characters_outside_the_basic_plane() {
    let uri = "https://example.com/\u{1f600}/\u{4f60}";
    let args = shell_execute_args(uri).unwrap();
    assert_eq!(narrow(&args.file), uri);
    assert!(args.file.len() > uri.chars().count() + 1);
}

#[test]
fn the_windows_opener_refuses_a_link_with_an_embedded_nul() {
    assert!(shell_execute_args("https://example.com/\0calc.exe").is_err());
}

#[cfg(unix)]
#[test]
fn the_link_opener_reports_startup_success_and_failure() {
    let uri = "https://example.com/";
    super::launch::launch("/usr/bin/true", uri).unwrap();
    let absent = tempfile::tempdir().unwrap();
    let path = absent.path().join("no-such-opener");
    let error = super::launch::launch(path.to_str().unwrap(), uri).unwrap_err();
    assert!(error.contains("no-such-opener"), "{error}");
}
