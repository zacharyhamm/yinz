use super::shell_or_default;
use std::path::Path;

#[test]
fn a_missing_shell_defaults_to_sh_and_named_shells_are_resolved_at_spawn() {
    assert_eq!(shell_or_default(None), Path::new("/bin/sh"));
    for name in ["custom-shell", "/remote/bin/login-shell"] {
        assert_eq!(shell_or_default(Some(name.to_owned())), Path::new(name));
    }
}
