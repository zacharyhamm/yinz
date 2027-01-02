use super::*;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    process::Stdio,
};

fn shared(fd: impl Into<OwnedFd>) -> SharedFd {
    Arc::new(fd.into())
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]).stderr(Stdio::inherit());
    command
}

fn stdout(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn strings(values: &[&str]) -> Vec<CString> {
    values.iter().map(|v| CString::new(*v).unwrap()).collect()
}

#[test]
fn new_session_makes_the_child_its_leader() {
    let mut child = shell("read line")
        .stdin(Stdio::piped())
        .child_setup([Step::NewSession])
        .spawn()
        .unwrap();
    let pid = rustix::process::Pid::from_child(&child);
    assert_eq!(rustix::process::getsid(Some(pid)).unwrap(), pid);
    drop(child.stdin.take());
    child.wait().unwrap();
}

#[test]
fn placed_and_inherited_descriptors_reach_the_program() {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let mut command = shell("echo placed >&9");
    command.child_setup([Step::Place(shared(theirs), 9)]);
    assert!(command.status().unwrap().success());
    // The command owned the other end, so this read sees EOF.
    drop(command);
    let mut text = String::new();
    ours.read_to_string(&mut text).unwrap();
    assert_eq!(text, "placed\n");

    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"from the start").unwrap();
    let file = shared(file);
    // dash only redirects single-digit descriptors, so name this one through /dev/fd.
    let script = format!("cat <&{0} 2>/dev/null || cat /dev/fd/{0}", file.as_raw_fd());
    let mut command = Command::new("bash");
    command.args(["-c", &script]);
    command.child_setup([Step::Rewind(file.clone()), Step::Inherit(file)]);
    assert_eq!(stdout(&mut command), "from the start");
}

#[test]
fn placing_a_descriptor_on_itself_clears_close_on_exec() {
    let file = tempfile::tempfile().unwrap();
    // A second step sees the descriptor already in place.
    let number = file.as_raw_fd();
    let mut command = Command::new("bash");
    command.args(["-c", &format!("true <&{number}")]);
    command.child_setup([Step::Place(shared(file), number)]);
    assert!(command.status().unwrap().success());
}

/// `exec` runs the steps in this process. Here a file owns the number, and would write elsewhere.
#[test]
fn placing_a_descriptor_needs_a_fork() {
    let other = shared(tempfile::tempfile().unwrap());
    let owned = tempfile::tempfile().unwrap();
    for step in [
        Step::Place(other.clone(), owned.as_raw_fd()),
        Step::Stdio(other.clone()),
    ] {
        let error = Command::new("/nonexistent/program")
            .child_setup([step])
            .exec();
        assert_eq!(error.raw_os_error(), Some(libc::ENOTSUP), "{error}");
    }
    (&owned).write_all(b"mine").unwrap();
    assert_eq!(owned.metadata().unwrap().len(), 4);
    assert_eq!(rustix::fs::fstat(&other).unwrap().st_size, 0);
}

#[test]
fn close_on_exec_hides_descriptors_but_keeps_spawn_errors() {
    let file = tempfile::tempfile().unwrap();
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).unwrap();
    let mut command = Command::new("bash");
    command
        .args(["-c", &format!("true <&{}", file.as_raw_fd())])
        .stderr(Stdio::null())
        .child_setup([Step::CloseOnExecFrom(3)]);
    assert!(!command.status().unwrap().success());

    let error = Command::new("/nonexistent/program")
        .child_setup([Step::CloseOnExecFrom(3)])
        .spawn()
        .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
}

#[test]
fn directory_steps_follow_the_descriptor() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (root.path().join("old"), root.path().join("new"));
    std::fs::create_dir(&old).unwrap();
    let directory = Arc::new(File::open(&old).unwrap());
    std::fs::rename(&old, &new).unwrap();
    std::fs::create_dir(&old).unwrap();

    let path = stdout(
        Command::new("/bin/pwd")
            .arg("-P")
            .child_setup([Step::Directory(shared(directory.try_clone().unwrap()))]),
    );
    assert_eq!(
        std::path::Path::new(path.trim_end()),
        new.canonicalize().unwrap()
    );

    let verify = |path: &std::path::Path| {
        shell("true")
            .current_dir(path)
            .child_setup([Step::VerifyDirectory(directory.clone())])
            .status()
    };
    assert!(verify(&new).unwrap().success());
    assert_eq!(verify(&old).unwrap_err().raw_os_error(), Some(libc::ESTALE));
}

#[test]
fn signal_steps_survive_exec() {
    use std::os::unix::process::ExitStatusExt;
    let run = |steps: Vec<Step>| {
        shell("kill -TERM $$; exit 7")
            .child_setup(steps)
            .status()
            .unwrap()
    };
    let ignored = run(vec![Step::IgnoreSignals(vec![libc::SIGTERM])]);
    assert_eq!(ignored.code(), Some(7));
    let reset = run(vec![
        Step::IgnoreSignals(vec![libc::SIGTERM]),
        Step::ResetSignals(vec![libc::SIGTERM]),
    ]);
    assert_eq!(reset.signal(), Some(libc::SIGTERM));
}

#[test]
fn programs_search_like_execvp() {
    let root = tempfile::tempdir().unwrap();
    let denied = root.path().join("denied");
    std::fs::write(&denied, "").unwrap();
    let denied = denied.to_str().unwrap();
    let missing = "/nonexistent/program";
    let run = |program: Program| {
        Command::new("unused")
            .stdout(Stdio::piped())
            .child_setup([Step::Exec(program)])
            .output()
    };
    let arguments = || strings(&["sh", "-c", "echo \"$0 $# $VALUE\"", "name", "one"]);

    let found = run(
        Program::search(strings(&[missing, denied, "/bin/sh"]), arguments())
            .environment(strings(&["VALUE=exact"])),
    )
    .unwrap();
    assert_eq!(String::from_utf8_lossy(&found.stdout), "name 1 exact\n");

    let errno = |program| run(program).unwrap_err().raw_os_error();
    for (paths, expected) in [
        (vec![missing, missing], libc::ENOENT),
        (vec![denied, missing], libc::EACCES),
        (vec![missing, denied], libc::EACCES),
    ] {
        assert_eq!(
            errno(Program::search(strings(&paths), arguments())),
            Some(expected)
        );
    }
    let path = CString::new(denied).unwrap();
    assert_eq!(errno(Program::at(path, arguments())), Some(libc::EACCES));
}

#[test]
fn a_program_ends_after_its_time_even_if_its_parent_masked_the_alarm() {
    use nix::sys::signal::{SigSet, Signal};
    use std::os::unix::process::ExitStatusExt;
    let time = Duration::from_millis(50);
    // The mask is this thread's own.
    SigSet::from(Signal::SIGALRM).thread_block().unwrap();
    let started = std::time::Instant::now();
    let status = shell("read line")
        .stdin(Stdio::piped())
        .child_setup([
            Step::IgnoreSignals(vec![libc::SIGALRM]),
            Step::EndAfter(time),
        ])
        .spawn()
        .and_then(|mut child| {
            // `wait` would close the pipe and let the program end by itself.
            let _input = child.stdin.take();
            child.wait()
        })
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGALRM));
    assert!(started.elapsed() >= time);
}

#[test]
fn limits_reach_the_program_and_never_rise() {
    use crate::limit::Resource;
    let limit = |soft, hard| {
        Step::Limit(Limit {
            resource: Resource::RLIMIT_NOFILE,
            soft,
            hard,
        })
    };
    let limits = |steps: Vec<Step>| stdout(shell("ulimit -Sn; ulimit -Hn").child_setup(steps));
    assert_eq!(limits(vec![limit(20, 30)]), "20\n30\n");
    assert_eq!(limits(vec![limit(20, 30), limit(40, 50)]), "30\n30\n");
}
