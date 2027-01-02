//! `yinz open` as a user runs it. The display itself is tested in `yinz-display`.
#![forbid(unsafe_code)]

use std::process::{Command, Output};
use tempfile::TempDir;

/// `yinz` with files of its own in `directory`, outside a pane.
fn command(directory: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
        "YINZ_SOCKET_DIR",
    ] {
        command.env(key, directory.path());
    }
    command
        .env_remove("XKB_CONFIG_ROOT")
        // The app would share the clipboard of whoever runs the tests.
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("YINZ_PANE_REF");
    command
}

/// Run `yinz open` with files of its own. `env` is added to what the app inherits.
fn yinz_open(app: &[&str], env: &[(&str, &str)]) -> (Output, TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let output = command(&directory)
        .envs(env.iter().copied())
        .arg("open")
        .args(app)
        .output()
        .unwrap();
    (output, directory)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(all(target_os = "linux", feature = "native-terminal"))]
mod linux {
    use super::*;
    use std::path::{Path, PathBuf};

    /// The directory with this user's log, where the display also puts its socket.
    fn user_directory(directory: &TempDir) -> PathBuf {
        directory
            .path()
            .join(format!("yinz-{}", nix::unistd::getuid()))
    }

    fn log(directory: &TempDir) -> String {
        std::fs::read_to_string(user_directory(directory).join("yinz-log/yinz.log")).unwrap()
    }

    #[test]
    fn yinz_open_prints_only_the_name_and_exits_with_the_apps_status() {
        let script = r#"test -S "$WAYLAND_DISPLAY" && echo "has a display"; echo oops >&2; exit 7"#;
        let (output, directory) = yinz_open(&["/bin/sh", "-c", script], &[]);
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(text(&output.stdout), "sh\n");
        assert_eq!(text(&output.stderr), "");
        let log = log(&directory);
        assert!(log.contains("sh: has a display"), "{log}");
        assert!(log.contains("sh: oops"), "{log}");
        let left: Vec<_> = user_directory(&directory)
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["yinz-log"]);
    }

    #[test]
    fn yinz_open_reports_an_app_that_cannot_start() {
        let (output, directory) = yinz_open(&["missing-app"], &[]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stdout), "");
        let error = text(&output.stderr);
        assert!(
            error.starts_with("Error: could not start missing-app"),
            "{error}"
        );
        assert!(log(&directory).contains("yinz open failed: could not start missing-app"));
    }

    #[test]
    fn yinz_open_names_the_missing_keymaps() {
        let root = [("XKB_CONFIG_ROOT", "/missing/xkb")];
        let (output, _directory) = yinz_open(&["true"], &root);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stdout), "", "the app must not start");
        let error = text(&output.stderr);
        assert!(error.contains("/missing/xkb is missing"), "{error}");
    }

    #[test]
    fn yinz_open_asks_the_app_to_close_when_the_pane_closes() {
        // The app signals its parent, which is `yinz open`, when it is ready to be asked.
        for signal in ["HUP", "INT", "QUIT", "TERM"] {
            let script = format!("trap 'exit 5' TERM; kill -{signal} $PPID; sleep 1000 & wait");
            let (output, _directory) = yinz_open(&["sh", "-c", &script], &[]);
            assert_eq!(output.status.code(), Some(5), "{signal}: {output:?}");
        }
    }

    /// Lists the sockets of apps, whose directory is `$0`.
    const LIST: &str = r#"ls -ld "$0"/*; exit 7"#;

    /// Run the shell script `app` in the pane `reference`. It gets the directory of the sockets
    /// of apps as `$0` and the pane as `$1`. `prepare` gets the directory in which a session's
    /// socket would be. Returns what the app saw, and the log.
    fn sockets_of(reference: &str, app: &str, prepare: impl FnOnce(&Path)) -> (String, String) {
        let directory = tempfile::tempdir().unwrap();
        let sessions = directory
            .path()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
        std::fs::create_dir(&sessions).unwrap();
        prepare(&sessions);
        let apps = sessions.join(".apps");
        let output = command(&directory)
            .env("YINZ_PANE_REF", reference)
            .args(["open", "sh", "-c", app])
            .arg(&apps)
            .arg(reference)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(text(&output.stderr), "");
        assert!(!apps.join(reference).exists(), "the socket stayed");
        let log = log(&directory);
        let seen: Vec<_> = log.lines().filter(|line| line.contains("sh: ")).collect();
        (seen.join("\n"), log)
    }

    #[test]
    fn yinz_open_listens_for_the_windows_of_its_pane() {
        // The app starts before its socket exists. It waits up to 30 seconds and then lists.
        let wait =
            r#"n=0; until [ -S "$0/$1" ] || [ $n -ge 600 ]; do n=$((n+1)); sleep 0.05; done"#;
        let (sockets, log) = sockets_of("0123456789ab", &format!("{wait}; {LIST}"), |_| {});
        assert!(sockets.contains("sh: s"), "{sockets}");
        assert!(sockets.contains(".apps/0123456789ab"), "{sockets}");
        assert!(!log.contains("no window can show"), "{log}");
    }

    #[test]
    fn yinz_open_runs_the_app_where_no_window_can_find_it() {
        let nothing: fn(&Path) = |_| {};
        let blocked: fn(&Path) =
            |sessions| std::fs::write(sessions.join(".apps"), "not a directory").unwrap();
        for (reference, prepare) in [("../escape", nothing), ("0123456789ab", blocked)] {
            let (sockets, log) = sockets_of(reference, LIST, prepare);
            assert!(!sockets.contains("sh: s"), "{sockets}");
            assert!(log.contains("no window can show"), "{reference}: {log}");
        }
        let (_, directory) = yinz_open(&["true"], &[]);
        assert!(log(&directory).contains("does not run in a detachable Yinz pane"));
    }

    #[test]
    fn yinz_open_kills_an_app_that_does_not_close() {
        let script = "trap '' HUP INT TERM; kill -HUP $PPID; while :; do sleep 1000; done";
        let (output, directory) = yinz_open(&["sh", "-c", script], &[]);
        assert_eq!(output.status.code(), Some(137), "{output:?}");
        assert!(log(&directory).contains("sh did not close in time"));
    }
}

#[cfg(not(all(target_os = "linux", feature = "native-terminal")))]
#[test]
fn yinz_open_says_what_it_needs() {
    let (output, _directory) = yinz_open(&["true"], &[]);
    assert_eq!(output.status.code(), Some(1));
    let (error, needed) = (
        text(&output.stderr),
        if cfg!(target_os = "linux") {
            "native-terminal"
        } else {
            "Linux"
        },
    );
    assert!(error.contains(needed), "{error}");
}
