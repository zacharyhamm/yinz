use super::*;

fn install(dir: &Path, entry: &str) {
    let path = dir.join(entry);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"").unwrap();
}

fn configured(vars: &[(&str, &str)]) -> EnvironmentVariables {
    EnvironmentVariables::from_data(
        vars.iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    )
}

#[test]
fn prefers_kitty_then_ghostty_then_the_portable_entry() {
    let system = tempfile::tempdir().unwrap();
    let choose = || pane_term_in(|_| None, &[system.path()]);
    assert_eq!(choose(), "xterm-256color");
    install(system.path(), "x/xterm-ghostty");
    assert_eq!(choose(), "xterm-ghostty");
    install(system.path(), "x/xterm-kitty");
    assert_eq!(choose(), "xterm-kitty");
}

#[test]
fn searches_hex_directories_and_every_terminfo_location() {
    let root = tempfile::tempdir().unwrap();
    install(root.path(), "78/xterm-ghostty");
    install(root.path(), ".terminfo/x/xterm-ghostty");
    let dir = root.path().as_os_str().to_owned();
    let mut listed = OsString::from(":/nonexistent:");
    listed.push(&dir);
    for (variable, value) in [
        ("TERMINFO", dir.clone()),
        ("TERMINFO_DIRS", listed),
        ("HOME", dir),
    ] {
        let chosen = pane_term_in(|name| (name == variable).then(|| value.clone()), &[]);
        assert_eq!(chosen, "xterm-ghostty", "{variable}");
    }
}

#[test]
fn configured_values_win_and_an_empty_term_is_replaced() {
    for (vars, term, colorterm) in [
        (&[][..], "chosen", "truecolor"),
        (&[("TERM", "")][..], "chosen", "truecolor"),
        (&[("TERM", "vt100")][..], "vt100", "truecolor"),
        (&[("COLORTERM", "")][..], "chosen", ""),
    ] {
        let env = with_pane_term_from(&configured(vars), |_| "chosen");
        assert_eq!(env.inner()["TERM"], term, "{vars:?}");
        assert_eq!(env.inner()["COLORTERM"], colorterm, "{vars:?}");
    }
}

#[test]
fn lookup_uses_the_configured_environment() {
    let root = tempfile::tempdir().unwrap();
    install(root.path(), "x/xterm-kitty");
    let env = with_pane_term_from(
        &configured(&[("TERMINFO", root.path().to_str().unwrap())]),
        |lookup| pane_term_in(lookup, &[]),
    );
    assert_eq!(env.inner()["TERM"], "xterm-kitty");
}

#[test]
fn only_a_preferred_term_without_an_entry_is_replaced() {
    let system = tempfile::tempdir().unwrap();
    install(system.path(), "x/xterm-ghostty");
    for (term, expected) in [
        ("xterm-kitty", Some("xterm-256color")),
        ("xterm-ghostty", None),
        ("xterm-custom", None),
        ("xterm-256color", None),
    ] {
        assert_eq!(
            replacement_for_missing_entry_in(term, |_| None, &[system.path()]),
            expected,
            "{term}"
        );
    }
}
