use super::*;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{PaneId, PaneTree, PermissionStatus, PermissionType};
use yinz_types::internal_ids::TerminalId;

fn command() -> PluginCommand {
    let pane = |id| PaneTree::Pane(PaneId::Terminal(TerminalId::new(id)));
    PluginCommand::ArrangePanes(PaneTree::Row(vec![(2, pane(1)), (1, pane(2))]))
}

/// What the screen thread does with the command.
enum Screen {
    Arranges,
    Refuses(&'static str),
    DropsIt,
    NeverAnswers,
}

/// Run the command through the dispatcher against that screen.
fn dispatch(screen: Screen) -> Result<serde_json::Value, String> {
    let mut env = crate::test_env::test_env();
    *env.permissions.lock().unwrap() = Some([PermissionType::ChangeApplicationState].into());
    let (to_screen, instructions) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let host = std::thread::spawn(move || {
        let (instruction, _) = instructions
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let ScreenInstruction::ArrangePanes(tree, Some(mut completion)) = instruction else {
            panic!("expected an arrangement with a completion, got {instruction:?}");
        };
        assert_eq!(PluginCommand::ArrangePanes(tree), command());
        match screen {
            Screen::Arranges => completion.confirm(),
            Screen::Refuses(reason) => {
                completion.set_exit_status(1);
                completion.set_error_message(reason.into());
            },
            Screen::DropsIt => {},
            // Kept until the caller has given up.
            Screen::NeverAnswers => return Some(completion),
        }
        None
    });
    let wire = yinz_plugin_protocol::encode_command(command()).unwrap();
    let reply = run_plugin_command(
        &mut env,
        yinz_plugin_protocol::decode_command(wire).unwrap(),
    );
    drop(host.join().unwrap());
    reply
        .map(DecodedResponse::expect_json)
        .map_err(|error| format!("{error:#}"))
}

#[test]
fn arrange_panes_replies_null_or_the_screens_refusal() {
    assert_eq!(dispatch(Screen::Arranges), Ok(serde_json::Value::Null));
    let error = dispatch(Screen::Refuses("the tab has a fullscreen pane")).unwrap_err();
    assert!(error.contains("the tab has a fullscreen pane"), "{error}");
}

#[test]
fn arrange_panes_without_a_confirmation_is_an_error() {
    for screen in [Screen::DropsIt, Screen::NeverAnswers] {
        let error = dispatch(screen).unwrap_err();
        assert!(error.contains("did not confirm"), "{error}");
        assert!(error.contains("may still have been applied"), "{error}");
    }
}

#[test]
fn arrange_panes_needs_the_permission_stack_panes_needs() {
    let mut env = crate::test_env::test_env();
    let needed = PermissionType::ChangeApplicationState;
    let denied = (PermissionStatus::Denied, Some(needed));
    for command in [command(), PluginCommand::StackPanes(vec![])] {
        *env.permissions.lock().unwrap() = None;
        assert_eq!(
            permissions::check_command_permission(&env, &command),
            denied
        );
        *env.permissions.lock().unwrap() = Some([needed].into());
        assert_eq!(
            permissions::check_command_permission(&env, &command),
            (PermissionStatus::Granted, None)
        );
    }
    // A direct host caller gets an error too, never the null of an accepted arrangement.
    *env.permissions.lock().unwrap() = None;
    assert!(run_plugin_command(&mut env, command()).is_err());
}
