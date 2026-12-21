use super::*;
use crate::PathInputs;
use std::fs;
use yinz_test_support::install_terminfo;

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
    let choose = || pane_term_in(&[system.path().to_owned()]);
    assert_eq!(choose(), "xterm-256color");
    install_terminfo(system.path(), "xterm-ghostty");
    assert_eq!(choose(), "xterm-ghostty");
    install_terminfo(system.path(), "xterm-kitty");
    assert_eq!(choose(), "xterm-kitty");
}

#[test]
fn rejects_empty_truncated_and_wrong_layout_entries() {
    let system = tempfile::tempdir().unwrap();
    let choose = || pane_term_in(&[system.path().to_owned()]);
    let entry = install_terminfo(system.path(), "xterm-kitty");
    let compiled = fs::read(&entry).unwrap();
    let wrong = system
        .path()
        .join(if ENTRY_DIR == "x" { "78" } else { "x" });
    fs::create_dir(&wrong).unwrap();
    fs::rename(&entry, wrong.join("xterm-kitty")).unwrap();
    assert_eq!(choose(), FALLBACK);
    fs::write(&entry, b"").unwrap();
    assert_eq!(choose(), FALLBACK);
    fs::write(&entry, &compiled[..12]).unwrap();
    install_terminfo(system.path(), "xterm-ghostty");
    assert_eq!(choose(), "xterm-ghostty");
}

#[test]
fn configured_values_win_and_an_empty_term_is_replaced() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
    for (vars, term, colorterm) in [
        (&[][..], FALLBACK, "truecolor"),
        (&[("TERM", "")][..], FALLBACK, "truecolor"),
        (&[("TERM", "vt100")][..], "vt100", "truecolor"),
        (&[("COLORTERM", "")][..], FALLBACK, ""),
    ] {
        let env = with_pane_term_from(&paths, &configured(vars), Vec::new);
        assert_eq!(env.inner()["TERM"], term, "{vars:?}");
        assert_eq!(env.inner()["COLORTERM"], colorterm, "{vars:?}");
    }
}

#[test]
fn lookup_uses_only_captured_paths_and_configured_overrides() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    install_terminfo(dir, "xterm-kitty");
    install_terminfo(&dir.join(".terminfo"), "xterm-kitty");
    let isolated = PathInputs::for_root(dir);
    let choose = |inputs: &PathInputs, vars: &[(&str, &str)]| {
        let paths = RuntimePaths::resolve(inputs).unwrap();
        let env = with_pane_term_from(&paths, &configured(vars), Vec::new);
        env.inner()["TERM"].clone()
    };
    assert_eq!(choose(&isolated, &[]), FALLBACK);
    for name in ["HOME", "TERMINFO", "TERMINFO_DIRS"] {
        let mut inputs = isolated.clone();
        match name {
            "HOME" => inputs.home_dir = Some(dir.to_owned()),
            "TERMINFO" => inputs.terminfo = Some(dir.into()),
            _ => {
                inputs.terminfo_dirs = Some(
                    std::env::join_paths([Path::new(""), Path::new("/nonexistent"), dir]).unwrap(),
                )
            },
        }
        assert_eq!(choose(&inputs, &[]), "xterm-kitty", "{name}");
        assert_eq!(choose(&inputs, &[(name, "")]), FALLBACK, "{name}");
        assert_eq!(
            choose(&isolated, &[(name, dir.to_str().unwrap())]),
            "xterm-kitty",
            "{name}"
        );
    }
}

#[test]
fn only_a_preferred_term_without_an_entry_is_replaced() {
    let system = tempfile::tempdir().unwrap();
    install_terminfo(&system.path().join(".terminfo"), "xterm-ghostty");
    for (term, expected) in [
        ("xterm-kitty", Some("xterm-256color")),
        ("xterm-ghostty", None),
        ("xterm-custom", None),
        ("xterm-256color", None),
    ] {
        assert_eq!(
            replacement_for_missing_mounted_entry(term, system.path(), &[]),
            expected,
            "{term}"
        );
    }
}
