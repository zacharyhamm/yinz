//! `yinz open` in a real terminal, which is the standard input of the test's process.
use super::*;
use nix::sys::termios::tcgetattr;
use smithay::reexports::rustix::io::ioctl_fionread;
use std::{fs::File, io::Read, os::unix::process::CommandExt};

/// What a terminal is asked for, and what ends that.
const TAKE: &str = "\x1b[>1u\x1b[?2004h";
const GIVE_BACK: &str = "\x1b[?2004l\x1b[<1u";

/// The modes of the terminal, in a form that threads can share.
fn modes() -> String {
    format!("{:?}", tcgetattr(std::io::stdin()).unwrap())
}

/// Make a new terminal the one of this process, and return its other end.
fn terminal() -> File {
    let pty = nix::pty::openpty(None, None).unwrap();
    nix::unistd::setsid().unwrap();
    rustix::stdio::dup2_stdin(&pty.slave).unwrap();
    rustix::process::ioctl_tiocsctty(std::io::stdin()).unwrap();
    File::from(pty.master)
}

/// Wait until the terminal shows this, and return everything up to there.
fn read_until(mut terminal: &File, end: &str) -> String {
    let mut shown = Vec::new();
    while !shown.ends_with(end.as_bytes()) {
        let mut byte = [0];
        terminal.read_exact(&mut byte).unwrap();
        shown.extend(byte);
    }
    String::from_utf8(shown).unwrap()
}

fn log_has(start: &str) {
    log_lines().wait_until(start, default_timeout(), |lines| {
        let has = lines.iter().any(|line| line.starts_with(start));
        has.then_some(())
    });
}

/// Run this command as `yinz open` does, while `user` does something in the window of its pane.
/// The app is then asked to end, if it still runs.
fn run(
    command: &[String],
    pane: bool,
    user: impl FnOnce(&mut Window) + Send,
) -> anyhow::Result<i32> {
    log_lines().lock().clear();
    let sockets = tempfile::tempdir().unwrap();
    let apps = app_sockets(&sockets);
    let args: Vec<_> = command[1..].iter().map(OsString::from).collect();
    std::thread::scope(|scope| {
        let user = scope.spawn(|| user(&mut Window::new(&apps)));
        let status = crate::run(&Launch {
            command: OsStr::new(&command[0]),
            args: &args,
            sockets: sockets.path(),
            keymaps: KEYMAPS.as_ref(),
            pane: pane.then_some(Pane {
                reference: PANE,
                sockets: &apps,
            }),
            clipboard: None,
        });
        user.join().unwrap();
        status
    })
}

fn test_app(part: &str) -> Vec<String> {
    let mut command = vec!["env".to_owned()];
    command.extend(part_args(part));
    command
}

fn end_app() {
    signal_hook::low_level::raise(signal_hook::consts::SIGTERM).unwrap();
}

/// Show the app, and wait until the window has its picture.
fn show(window: &mut Window) {
    let pane = (64, 48);
    window.show(pane);
    wait_until("the picture", || {
        window.draw();
        window.size() == Some(pane)
    });
}

/// The app gets the keys of its pane. The terminal is as it was before once the app has ended,
/// and nothing that was typed is left there.
#[test]
fn the_terminal_is_the_apps_until_it_ends() {
    alone!();
    let terminal = terminal();
    let mut keyboard = &terminal;
    let before = modes();
    let status = run(&test_app("keys"), true, |window| {
        let shown = read_until(&terminal, TAKE);
        assert_eq!(shown, TAKE, "before anything else");
        show(window);
        log_has("env: has the keyboard");
        keyboard.write_all(b"typed\r\x03\x1a\x1c").unwrap();
        for key in [
            "t",
            "y",
            "p",
            "e",
            "d",
            "Return",
            "Ctrl+c",
            "Ctrl+z",
            "Ctrl+backslash",
        ] {
            log_has(&format!("env: key {key}"));
        }
        end_app();
    });
    assert_eq!(status.unwrap(), CLOSED);
    assert_eq!(modes(), before);
    // No key shows anything.
    let shown = read_until(&terminal, GIVE_BACK);
    assert_eq!(shown, GIVE_BACK);

    // No window shows the app. Nobody gets what is typed.
    let status = run(&test_app("frames"), true, |_| {
        read_until(&terminal, TAKE);
        log_has("env: drew 1 at ");
        keyboard.write_all(b"typed\n").unwrap();
        end_app();
    });
    assert_eq!(status.unwrap(), CLOSED);
    assert_eq!(read_until(&terminal, GIVE_BACK), GIVE_BACK);
    assert_eq!(modes(), before);
    assert_eq!(ioctl_fionread(std::io::stdin()).unwrap(), 0);

    // An app that ends with an error, and one that does not start.
    let fails = ["sh", "-c", "exit 7"].map(str::to_owned);
    assert_eq!(run(&fails, true, |_| {}).unwrap(), 7);
    assert_eq!(
        read_until(&terminal, GIVE_BACK),
        format!("{TAKE}{GIVE_BACK}")
    );
    run(&["/missing/app".to_owned()], true, |_| {}).unwrap_err();
    assert_eq!(modes(), before);
}

/// No window can find the app, so the user still ends it with `Ctrl+c`.
#[test]
fn the_terminal_stays_as_it_is_without_a_pane() {
    alone!();
    let terminal = terminal();
    let mut keyboard = &terminal;
    let before = modes();
    let status = run(&test_app("frames"), false, |_| {
        log_has("env: drew 1 at ");
        assert_eq!(modes(), before);
        keyboard.write_all(b"typed\n").unwrap();
        // The terminal shows it, and nothing else.
        assert_eq!(read_until(&terminal, "typed\r\n"), "typed\r\n");
        keyboard.write_all(b"\x03").unwrap();
    });
    assert_eq!(status.unwrap(), CLOSED);
    assert_eq!(modes(), before);
}

/// Start another program that has the terminal, so that this process is in the background.
fn other_program() -> std::process::Child {
    let front = std::process::Command::new("sleep")
        .arg("600")
        .process_group(0)
        .spawn()
        .unwrap();
    let group = nix::unistd::Pid::from_raw(front.id() as i32);
    nix::unistd::tcsetpgrp(std::io::stdin(), group).unwrap();
    front
}

/// Bring this process to the foreground, as a shell does with `fg`.
fn come_to_the_foreground() {
    // Without this, only a process that has the terminal may say who has it.
    let mut blocked = nix::sys::signal::SigSet::empty();
    blocked.add(nix::sys::signal::SIGTTOU);
    blocked.thread_block().unwrap();
    nix::unistd::tcsetpgrp(std::io::stdin(), nix::unistd::getpgrp()).unwrap();
}

/// A shell started the app with `&`, and the user wants to type in it later.
#[test]
fn the_terminal_is_the_apps_once_it_is_in_the_foreground() {
    alone!();
    let terminal = terminal();
    let mut keyboard = &terminal;
    let before = modes();
    let mut front = other_program();
    let status = run(&test_app("keys"), true, |window| {
        show(window);
        log_has("env: has the keyboard");
        assert_eq!(modes(), before);
        come_to_the_foreground();
        assert_eq!(read_until(&terminal, TAKE), TAKE);
        keyboard.write_all(b"a\x03").unwrap();
        for key in ["a", "Ctrl+c"] {
            log_has(&format!("env: key {key}"));
        }
        end_app();
    });
    assert_eq!(status.unwrap(), CLOSED);
    assert_eq!(read_until(&terminal, GIVE_BACK), GIVE_BACK);
    assert_eq!(modes(), before);
    front.kill().unwrap();
    front.wait().unwrap();
}

/// The app runs in the background, and what is typed is for another program.
#[test]
fn the_terminal_of_another_program_is_left_alone() {
    alone!();
    let terminal = terminal();
    let mut keyboard = &terminal;
    let before = modes();
    let mut front = other_program();
    let status = run(&test_app("keys"), true, |window| {
        show(window);
        log_has("env: has the keyboard");
        assert_eq!(modes(), before);
        keyboard.write_all(b"typed\n").unwrap();
        assert_eq!(read_until(&terminal, "typed\r\n"), "typed\r\n");
        end_app();
    });
    assert_eq!(status.unwrap(), CLOSED);
    assert_eq!(modes(), before);
    assert!(ioctl_fionread(std::io::stdin()).unwrap() > 0, "it stays");
    let logged = log_lines().get();
    let wrong = |line: &String| line.starts_with("env: key") || line.contains("could not");
    assert!(!logged.iter().any(wrong), "{logged:?}");
    front.kill().unwrap();
    front.wait().unwrap();
}
