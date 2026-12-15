use super::*;
use std::{fs, os::unix::net::UnixStream};
use yinz_test_support::{default_timeout, write_warm_script};

fn command() -> ManifestCommand {
    ManifestCommand {
        program: ManifestProgram::RelativePath("./make".into()),
        args: vec!["a b".into(), "$HOME".into()],
    }
}

#[test]
fn manifest_build_argv_flood_signal_and_spawn_failure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let build = || {
        run(
            &root,
            &command(),
            "source",
            None,
            || false,
            default_timeout(),
        )
    };
    assert!(format!("{:#}", build().unwrap_err()).contains("No such file"));
    write_warm_script(
        &root.join("make"),
        r#"
set -eu
[ "$#" = 2 ] && [ "$1" = 'a b' ] && [ "$2" = '$HOME' ] || exit 4
! read -r input
pwd -P > cwd
dd if=/dev/zero bs=65536 count=8
dd if=/dev/zero bs=65536 count=8 >&2
kill -TERM $$
"#,
    );
    assert!(build().unwrap_err().to_string().contains("signal"));
    assert_eq!(
        fs::read_to_string(root.join("cwd")).unwrap().trim(),
        root.to_str().unwrap()
    );
    let mut output = Output::default();
    let mut bytes = &[b'\n', b'\r', 255, 0, 27].repeat(LIMIT)[..];
    while output.drain(&mut bytes).unwrap() {}
    assert_eq!(output.bytes.len(), LIMIT);
    let mut lines = vec![];
    output.lines("marker", "stderr", |line| lines.push(line));
    assert!(lines.len() <= 65);
    assert!(lines
        .iter()
        .all(|l| l.starts_with("marker build stderr: ") && !l.contains(char::is_control)));
    assert!(lines.last().unwrap().contains("[truncated]"));
}

#[test]
fn manifest_build_inheritable_resource_closes_before_compiler_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write_warm_script(
        &root.join("make"),
        "echo ready > started\nwhile [ ! -f release ]; do :; done",
    );
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader.set_read_timeout(Some(default_timeout())).unwrap();
    // Deliberately reproduce an inheritable descriptor during a handoff.
    assert_eq!(
        unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    let job = yinz_bus::global_async_runtime::get_tokio_runtime().spawn_blocking({
        let root = root.clone();
        move || run(&root, &command(), "source", None, || false, TIMEOUT)
    });
    let deadline = Instant::now() + default_timeout();
    while !root.join("started").exists() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(writer);
    let eof = reader.read(&mut [0]);
    fs::write(root.join("release"), "").unwrap();
    yinz_bus::global_async_runtime::get_tokio_runtime()
        .block_on(job)
        .unwrap()
        .unwrap();
    assert_eq!(eof.unwrap(), 0);
}

#[test]
fn manifest_build_reaps_leader_and_kills_pipe_holders() {
    for exit in ["wait", "exit 0"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write_warm_script(
            &root.join("make"),
            &format!(
                r#"
echo $$ > pid
(while :; do :; done) &
echo $! > descendant
{exit}"#
            ),
        );
        let result = run(
            &root,
            &command(),
            "source",
            None,
            || false,
            Duration::from_secs(2),
        );
        if exit == "wait" {
            assert!(result.unwrap_err().to_string().contains("timed out"));
        } else {
            result.unwrap();
        }
        let pid = |file| {
            fs::read_to_string(root.join(file))
                .unwrap()
                .trim()
                .parse::<i32>()
                .unwrap()
        };
        let leader = pid("pid");
        assert_eq!(
            unsafe { libc::waitpid(leader, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        let child = pid("descendant");
        let deadline = Instant::now() + default_timeout();
        while unsafe { libc::kill(child, 0) } == 0 {
            #[cfg(target_os = "linux")]
            if fs::read_to_string(format!("/proc/{child}/stat")).is_ok_and(|s| s.contains(") Z ")) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
}

#[test]
fn manifest_build_path_lookup_never_falls_back_to_shell() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut cmd = command();
    cmd.program = ManifestProgram::Lookup("compile".into());
    let build = || {
        run(
            &root,
            &cmd,
            "source",
            Some(OsStr::new("missing:.:other")),
            || false,
            default_timeout(),
        )
    };
    let program = root.join("compile");
    write_warm_script(&program, "echo done > output");
    build().unwrap();
    assert!(root.join("output").exists());
    fs::write(&program, "echo shell > unexpected").unwrap();
    let err = build().unwrap_err();
    assert_eq!(
        err.root_cause()
            .downcast_ref::<io::Error>()
            .unwrap()
            .raw_os_error(),
        Some(libc::ENOEXEC)
    );
    assert!(!root.join("unexpected").exists());
}
