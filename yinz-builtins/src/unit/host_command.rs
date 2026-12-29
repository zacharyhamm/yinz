use super::*;
use std::collections::BTreeSet;
use strum::IntoEnumIterator;
use yinz_plugin_sdk::{
    json,
    testing::{parent, Harness},
    types::{
        data::{EventType, PaneId},
        internal_ids::{PluginId, TerminalId},
        units::FractionalSeconds,
    },
    v1::{Port, Value},
    Actor, Event, TypedReply,
};

const CALL: &str = "7";
const PANE: PaneId = PaneId::Terminal(TerminalId::new(3));

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}

fn open() -> Harness<HostCommand> {
    let mut test = Harness::start(HostCommand, parent()).unwrap();
    test.expect(
        PluginCommand::SetCommands(vec![CommandInfo {
            name: "yinz.host".into(),
            description: DESCRIPTION.into(),
        }]),
        TypedReply::Unit(()),
    )
    .unwrap();
    let loaded = test.load(actor(), BTreeMap::new(), false).unwrap();
    assert_eq!(loaded.diagnostics, Port::default());
    test.verify().unwrap();
    test
}

fn message(source: PipeSource, payload: Option<&str>, call: Option<&str>) -> PipeMessage {
    let payload = payload.map(str::to_owned);
    let mut message = PipeMessage::new(source, COMMAND, &payload, &None, true);
    message.call = call.map(str::to_owned);
    message.pane_id = Some(PANE);
    message
}

fn from_cli(payload: &str) -> PipeMessage {
    message(PipeSource::Cli("pipe".into()), Some(payload), Some(CALL))
}

/// Deliver a message that the plugin must handle, and return its log.
fn deliver(test: &mut Harness<HostCommand>, message: PipeMessage) -> String {
    let finished = test.pipe(actor(), message).unwrap();
    assert_eq!(finished.value, Ok(Value::Unit));
    test.verify().unwrap();
    let Port::Text(log) = finished.diagnostics else {
        panic!("expected diagnostic text")
    };
    log
}

fn expect_reply(test: &mut Harness<HostCommand>, result: Result<&str, &str>) {
    test.expect(answer(result), TypedReply::Unit(())).unwrap();
}

fn answer(result: Result<&str, &str>) -> PluginCommand {
    PluginCommand::ReplyToCall {
        call: CALL.into(),
        result: result.map(str::to_owned).map_err(str::to_owned),
    }
}

/// Deliver a message that must be refused. Returns the reason, from the reply if the message
/// has a call ID, and the log. Any command other than the reply fails the test.
fn refuse(message: PipeMessage) -> (Option<String>, String) {
    let mut test = open();
    test.respond_with(|command| match command {
        PluginCommand::ReplyToCall { call, result } => {
            assert_eq!(call, CALL);
            assert!(result.is_err(), "{result:?}");
            Ok(Json::Null)
        },
        other => panic!("the host was sent {other:?}"),
    });
    let log = deliver(&mut test, message);
    let reasons: Vec<_> = test.commands()[1..]
        .iter()
        .map(|recorded| match recorded.decoded.clone() {
            Some(PluginCommand::ReplyToCall {
                result: Err(reason),
                ..
            }) => reason,
            other => panic!("the host was sent {other:?}"),
        })
        .collect();
    assert!(reasons.len() <= 1, "{reasons:?}");
    (reasons.into_iter().next(), log)
}

/// The host interrupts a plugin that closes while it loads and can lose its log, so the load
/// turn must end with the reason logged and `CloseSelf` not yet sent.
#[test]
fn host_command_that_cannot_register_logs_the_reason_and_stops_in_a_later_turn() {
    let now = FractionalSeconds::new(0.0);
    let mut test = Harness::start(HostCommand, parent()).unwrap();
    test.expect_refused(
        PluginCommand::SetCommands(vec![CommandInfo {
            name: COMMAND.into(),
            description: DESCRIPTION.into(),
        }]),
        "not shared",
    )
    .unwrap();
    for command in [
        PluginCommand::Subscribe([EventType::Timer].into()),
        PluginCommand::SetTimeout(now),
    ] {
        test.expect(command, TypedReply::Unit(())).unwrap();
    }
    let loaded = test.load(actor(), BTreeMap::new(), false).unwrap();
    test.verify().unwrap();
    let Port::Text(log) = loaded.diagnostics else {
        panic!("expected diagnostic text")
    };
    assert_eq!(
        log,
        "cannot register yinz.host, so this instance stops: not shared\n"
    );

    for command in [
        PluginCommand::CloseSelf,
        PluginCommand::Unsubscribe([EventType::Timer].into()),
    ] {
        test.expect(command, TypedReply::Unit(())).unwrap();
    }
    let woken = test.update(actor(), Event::Timer(now)).unwrap();
    test.verify().unwrap();
    assert_eq!(woken.diagnostics, Port::default());
}

#[test]
fn host_command_returns_the_hosts_reply_unchanged() {
    // Bytes in the compact form must reach the host as they were written.
    let compact = json!({"WriteToPaneId": [{"$yinz-bytes": "aGk="}, {"Terminal": 1}]});
    assert!(decode_command(compact.clone()).is_ok());
    for (command, reply) in [
        (
            json!({"GetPaneInfo": {"Terminal": 1}}),
            json!({"id": 1, "title": "one", "unknown": [1.5, null]}),
        ),
        (json!({"RenameTerminalPane": [1, "build"]}), Json::Null),
        (compact, Json::Null),
    ] {
        let mut test = open();
        test.expect_raw(command.clone(), Ok(reply.clone()));
        expect_reply(&mut test, Ok(&reply.to_string()));
        deliver(&mut test, from_cli(&command.to_string()));
        assert_eq!(test.commands()[1].call.command, command);
    }
}

#[test]
fn host_command_returns_the_hosts_error_as_written() {
    let mut test = open();
    test.expect_raw(json!("SaveSession"), Err("the disk is full".into()));
    expect_reply(&mut test, Err("the disk is full"));
    deliver(&mut test, from_cli("\"SaveSession\""));
}

#[test]
fn host_command_reports_a_reply_that_the_host_refuses() {
    let mut test = open();
    test.expect_raw(json!("SaveSession"), Ok(json!(true)));
    test.expect_refused(answer(Ok("true")), "the reply is too long")
        .unwrap();
    expect_reply(
        &mut test,
        Err("the command ran, but its reply was refused: the reply is too long"),
    );
    let log = deliver(&mut test, from_cli("\"SaveSession\""));
    assert_eq!(
        log,
        "SaveSession from terminal_3\ncannot reply: the reply is too long\n"
    );
}

#[test]
fn host_command_refuses_with_distinct_reasons_and_runs_nothing() {
    let allowed = Some("\"SaveSession\"");
    let cli = || PipeSource::Cli("pipe".into());
    let plugin = || PipeSource::Plugin(PluginId::new(2));
    let mut reasons = BTreeSet::new();
    for (message, expected) in [
        (from_cli("{"), "invalid JSON: "),
        (message(cli(), None, Some(CALL)), "the payload is missing"),
        (
            from_cli("\"NoSuchCommand\""),
            "unknown variant `NoSuchCommand`",
        ),
        (
            from_cli("\"GetYinzVersion\""),
            "does not run GetYinzVersion: it needs no permission",
        ),
        (
            from_cli("\"InterceptKeyPresses\""),
            "does not run InterceptKeyPresses: it would take over the user's input",
        ),
        (
            from_cli(r#"{"SetInputLayer":{"layer":null}}"#),
            "does not run SetInputLayer: it would take over the user's input",
        ),
        (
            from_cli(
                r#"{"PutStatusSegment":{"id":"button","audience":"All","target":"Session","priority":0,"text":"Run","style":"Plain","actionable":true}}"#,
            ),
            "does not run PutStatusSegment: it manages something that the sending plugin owns",
        ),
        (
            from_cli(r#"{"RemoveStatusSegment":"button"}"#),
            "does not run RemoveStatusSegment: it manages something that the sending plugin owns",
        ),
        (
            from_cli(r#"{"RunAction":["ToggleFloatingPanes",{}]}"#),
            "does not run RunAction: its result arrives in a later event. Use `yinz action`",
        ),
        (
            from_cli(r#"{"ExecCmd":["touch","file"]}"#),
            "does not run ExecCmd: it reports success even if nothing runs. Use the shell",
        ),
        (
            message(plugin(), allowed, Some(CALL)),
            "accepts calls only from the CLI",
        ),
    ] {
        let (reason, _) = refuse(message);
        let reason = reason.expect("a call gets a reply");
        assert!(reason.contains(expected), "{expected:?}: {reason}");
        assert!(reasons.insert(reason));
    }

    // Without a call ID there is nobody to answer, so the reason goes to the log.
    for (source, expected) in [
        (plugin(), "accepts calls only from the CLI"),
        (PipeSource::Keybind, "accepts calls only from the CLI"),
        (cli(), "not `yinz pipe`"),
    ] {
        let (reason, log) = refuse(message(source, allowed, None));
        assert_eq!(reason, None);
        assert!(log.contains(expected), "{expected:?}: {log}");
    }
}

#[test]
fn host_command_ignores_a_broadcast_for_other_plugins() {
    let mut broadcast = message(PipeSource::Cli("pipe".into()), Some("{}"), None);
    broadcast.name = "other".into();
    broadcast.is_private = false;
    assert_eq!(refuse(broadcast), (None, String::new()));
}

#[test]
fn host_command_logs_the_command_and_the_pane_but_no_arguments() {
    const SECRET: &str = "marker-4711";
    let rename = json!({"RenameTerminalPane": [1, SECRET]});
    for (pane, expected) in [
        (Some(PANE), "RenameTerminalPane from terminal_3\n"),
        (None, "RenameTerminalPane outside a pane\n"),
    ] {
        let mut test = open();
        test.expect_raw(rename.clone(), Ok(Json::Null));
        expect_reply(&mut test, Ok("null"));
        let mut message = from_cli(&rename.to_string());
        message.pane_id = pane;
        assert_eq!(deliver(&mut test, message), expected);
    }
    for payload in [format!("\"{SECRET}\""), format!("{{\"{SECRET}\"")] {
        let (_, log) = refuse(from_cli(&payload));
        assert_eq!(log, "invalid command from terminal_3\n");
    }
    let plugin = PipeSource::Plugin(PluginId::new(2));
    let (_, log) = refuse(message(plugin, Some(SECRET), Some(CALL)));
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(!log.contains(SECRET), "{log}");
}

/// Every command refused by name, pinned so that a renamed, reclassified or newly refused
/// command is noticed. The two permission rules cover the rest.
#[test]
fn host_command_refuses_exactly_these_commands() {
    use CommandType::*;
    let listed = [
        // Registrations that the plugin would own.
        RegisterDefaultKeybindings,
        RegisterAgentProvider,
        RegisterProjectProvider,
        PublishProjectLocations,
        CommandPalette,
        PutContextMenuEntry,
        RemoveContextMenuEntry,
        PutStatusSegment,
        RemoveStatusSegment,
        SetPaneRegexHighlights,
        ClearPaneHighlights,
        SetQuitNotice,
        SetPaneCloseGuard,
        DataWatch,
        DataUnwatch,
        SubscribePaneOutput,
        HttpRespond,
        HttpAssets,
        HttpPublish,
        HttpSection,
        HttpAgentCard,
        GetHttpSections,
        // Answered by a later event.
        RunCommand,
        WebRequest,
        CancelWebRequest,
        ListClients,
        TestPlugin,
        CancelPluginTest,
        CallCommand,
        AgentControl,
        AgentView,
        Pick,
        ChangeHostFolder,
        RunAction,
        SetContextMenu,
        // Reports success without running.
        ExecCmd,
        // Opened near or in place of the plugin.
        OpenFileNearPlugin,
        OpenFileFloatingNearPlugin,
        OpenFileInPlaceOfPlugin,
        OpenTerminalNearPlugin,
        OpenTerminalFloatingNearPlugin,
        OpenTerminalInPlaceOfPlugin,
        OpenCommandPaneNearPlugin,
        OpenCommandPaneInGitCheckoutNearPlugin,
        OpenCommandPaneFloatingNearPlugin,
        OpenCommandPaneInPlaceOfPlugin,
        SpawnAgent,
        GrantPluginPermissions,
    ];
    for kind in CommandType::iter() {
        let reason = refusal(kind);
        let is_listed = listed.contains(&kind);
        match command_permission(kind) {
            None => {
                assert!(
                    reason.is_some_and(|r| r.contains("no permission")),
                    "{kind}"
                );
                assert!(!is_listed, "a rule already refuses {kind}");
            },
            Some(PermissionType::InterceptInput) => {
                assert!(reason.is_some_and(|r| r.contains("input")), "{kind}");
                assert!(!is_listed, "a rule already refuses {kind}");
            },
            Some(_) => assert_eq!(reason.is_some(), is_listed, "{kind}"),
        }
    }
}
