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
    } else {
        assert_eq!(opener(), None);
    }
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
