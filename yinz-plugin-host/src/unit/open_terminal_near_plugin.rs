use super::pane_creation::open_terminal_near_plugin;
use crate::PaneId;
use std::thread;
use std::time::Duration;
use yinz_bus::pty::{ClientTabIndexOrPaneId, PtyInstruction};
use yinz_bus::route::NotificationEnd;
use yinz_plugin_protocol::{LaunchReply, TypedReply};
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_runtime::errors::prelude::*;
use yinz_types::input::command::{RunCommand, TerminalAction};
use yinz_types::internal_ids::TerminalId;

/// Launch with a pty thread that answers through `complete`, and return the reply and the
/// command the pty thread was given.
fn launch(
    default_shell: Option<TerminalAction>,
    complete: impl FnOnce(NotificationEnd) + Send + 'static,
) -> (Result<TypedReply>, RunCommand) {
    let mut env = crate::test_env::test_env();
    env.default_shell = default_shell;
    env.path_to_default_shell = "/bin/login-shell".into();
    env.plugin_cwd = "/workspace".into();
    let (to_pty, pty) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(to_pty));
    let target =
        ClientTabIndexOrPaneId::PaneIdOrClient(PaneId::Plugin(env.plugin_id), env.client_id);
    let host = thread::spawn(move || {
        let (instruction, _) = pty.recv_timeout(Duration::from_secs(30)).unwrap();
        let PtyInstruction::SpawnTerminal(
            Some(TerminalAction::RunCommand(command)),
            _,
            _,
            _,
            route,
            Some(completion),
            _,
        ) = instruction
        else {
            panic!("expected a terminal spawn, got {instruction:?}");
        };
        assert_eq!(route, target);
        complete(completion);
        command
    });
    let reply = open_terminal_near_plugin(&mut env, "/host/project".into());
    (reply, host.join().unwrap())
}

fn terminal(reply: Result<TypedReply>) -> Option<TerminalId> {
    match reply.unwrap() {
        TypedReply::Launch(LaunchReply::NullableTerminal(pane)) => pane,
        other => panic!("expected a terminal reply, got {other:?}"),
    }
}

#[test]
fn open_terminal_near_plugin_reports_a_start_error_after_allocation() {
    let pane = PaneId::Terminal(TerminalId::new(7));
    let (reply, _) = launch(None, move |mut completion| {
        completion.set_affected_pane_id(pane);
    });
    assert_eq!(terminal(reply), Some(TerminalId::new(7)));

    for allocated in [true, false] {
        let (reply, _) = launch(None, move |mut completion| {
            if allocated {
                completion.set_affected_pane_id(pane);
            }
            completion.set_error_message("command failed to start: no such directory".into());
        });
        let error = format!("{:#}", reply.unwrap_err());
        assert_eq!(error, "command failed to start: no such directory");
    }
}

#[test]
fn open_terminal_near_plugin_replies_null_when_the_launch_is_unconfirmed() {
    // An answer that names neither a pane nor an error.
    let (reply, _) = launch(None, drop);
    assert_eq!(terminal(reply), None);
    // The completion is still held when the wait times out.
    let (held, release) = channels::bounded(1);
    let (reply, _) = launch(None, move |mut completion| {
        completion.set_affected_pane_id(PaneId::Terminal(TerminalId::new(7)));
        completion.set_error_message("too late".into());
        held.send(completion).unwrap();
    });
    assert_eq!(terminal(reply), None);
    drop(release);
}

#[test]
fn open_terminal_near_plugin_requires_the_requested_directory() {
    let configured = TerminalAction::RunCommand(RunCommand {
        command: "/bin/custom".into(),
        args: vec!["-l".into()],
        cwd: Some("/elsewhere".into()),
        ..Default::default()
    });
    for (shell, expected, args) in [
        (None, "/bin/login-shell", vec![]),
        (Some(configured), "/bin/custom", vec!["-l"]),
    ] {
        let (_, command) = launch(shell, drop);
        assert_eq!(command.command, std::path::Path::new(expected));
        assert_eq!(command.args, args);
        assert_eq!(command.cwd.as_deref(), Some("/workspace/project".as_ref()));
        if expected == "/bin/login-shell" {
            assert!(command.use_terminal_title);
        }
        assert!(command.require_cwd);
    }
}
