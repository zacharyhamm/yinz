use std::{cell::RefCell, collections::BTreeMap, rc::Rc};
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        data::{EventType, PaneId, PipeSource},
        internal_ids::TerminalId,
    },
    v1::{self, Entry, Group, Operation, Port, Value},
    *,
};

#[derive(Default)]
struct Guest {
    configuration: Option<(Actor, BTreeMap<String, String>)>,
    pipe: Option<(Actor, PipeMessage)>,
    updates: usize,
    waits: Vec<TaskId>,
    completions: Rc<RefCell<Vec<(Actor, CommandResult)>>>,
}

impl Plugin for Guest {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.configuration = Some((host.actor().clone(), configuration));
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        self.pipe = Some((host.actor().clone(), message));
        true
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        self.updates += 1;
        match event {
            Event::CustomMessage(label, _) => {
                let completions = self.completions.clone();
                if let Ok(wait) = host.run_command(run(&label), move |host, result| {
                    completions
                        .borrow_mut()
                        .push((host.actor().clone(), result));
                    host.command(PluginCommand::Write(label.into_bytes()))?;
                    Ok(())
                }) {
                    self.waits.push(wait);
                }
            },
            Event::InputReceived => {
                let _ = host.command(PluginCommand::Write(b"extra".to_vec()));
            },
            _ => {},
        }
        false
    }

    fn unload(&mut self, host: &mut Host<'_>) {
        host.await_unload(self.waits[0]).unwrap();
    }
}

fn actor(attachment: u32) -> Actor {
    Actor {
        id: 1,
        generation: Some(format!("00000000-0000-0000-0000-{attachment:012x}")),
    }
}

fn run(label: &str) -> PluginCommand {
    PluginCommand::RunCommand(
        vec!["inert".into(), label.into()],
        BTreeMap::new(),
        "/".into(),
        BTreeMap::from([("label".into(), label.into())]),
        None,
        None,
    )
}

fn start(label: &str) -> Event {
    Event::CustomMessage(label.into(), String::new())
}

fn context(test: &Harness<Guest>, command_index: usize, label: &str) -> BTreeMap<String, String> {
    let Some(PluginCommand::RunCommand(_, _, _, context, ..)) =
        &test.commands()[command_index].decoded
    else {
        panic!("expected a recorded RunCommand");
    };
    assert_eq!(context["label"], label);
    assert_eq!(context.len(), 2);
    context.clone()
}

fn status(test: &mut Harness<Guest>, finished: bool) {
    let turn = test
        .turn(None, Operation::UnloadStatus, Entry::Enter, Group::Continue)
        .unwrap();
    assert_eq!(turn.value, Ok(Value::Status(v1::Status { finished })));
}

#[test]
fn configured_load_and_cli_pipe() {
    let mut test = Harness::start(Guest::default(), parent()).unwrap();
    let configuration = BTreeMap::from([("topic".into(), "shell tools".into())]);
    let loaded = test.load(actor(1), configuration.clone(), false).unwrap();
    assert!(loaded.loaded && !loaded.render_requested);
    assert_eq!(loaded.value, Ok(Value::Unit));
    assert_eq!(test.plugin().configuration, Some((actor(1), configuration)));

    let message = PipeMessage {
        source: PipeSource::Cli("fixture-pipe".into()),
        name: "preview".into(),
        payload: Some("example payload".into()),
        args: BTreeMap::from([("format".into(), "summary".into())]),
        is_private: true,
        pane_id: Some(PaneId::Terminal(TerminalId::new(7))),
        call: None,
    };
    let piped = test.pipe(actor(2), message.clone()).unwrap();
    assert!(piped.loaded && piped.render_requested);
    assert_eq!(piped.value, Ok(Value::Unit));
    assert_eq!(test.plugin().pipe, Some((actor(2), message)));
    test.verify().unwrap();
}

#[test]
fn correlated_completion_during_grace_and_after_cancel() {
    let mut test = Harness::start(Guest::default(), parent()).unwrap();
    test.load(actor(1), BTreeMap::new(), false).unwrap();
    test.expect(
        PluginCommand::Subscribe([EventType::RunCommandResult].into()),
        TypedReply::Unit(()),
    )
    .unwrap();
    test.expect_run_command(run("grace"), 1).unwrap();
    test.expect_run_command(run("late"), 2).unwrap();

    for (label, attachment) in [("grace", 1), ("late", 2)] {
        let turn = test.update(actor(attachment), start(label)).unwrap();
        assert_eq!(turn.value, Ok(Value::Unit));
        assert!(!turn.render_requested);
    }
    assert_eq!(test.plugin().waits.len(), 2);
    assert_eq!(test.commands().len(), 3);
    assert_eq!(test.commands()[0].call.actor, Some(Some(actor(1))));
    assert_eq!(test.commands()[1].call.actor, Some(Some(actor(1))));
    assert_eq!(test.commands()[2].call.actor, Some(Some(actor(2))));
    let grace_context = context(&test, 1, "grace");
    let late_context = context(&test, 2, "late");
    test.verify().unwrap();

    let unload = test.call(Some(actor(3)), Operation::Unload).unwrap();
    assert_eq!(unload.value, Ok(Value::Unit));
    status(&mut test, false);
    test.expect(
        PluginCommand::Write(b"grace".to_vec()),
        TypedReply::Unit(()),
    )
    .unwrap();
    let grace = Event::RunCommandResult(Some(7), vec![255], vec![0], grace_context.clone());
    let delivered = test
        .turn(
            Some(actor(4)),
            Operation::Update(v1::Event {
                event: protocol::encode_event(&grace).unwrap(),
            }),
            Entry::Enter,
            Group::Continue,
        )
        .unwrap();
    assert_eq!(delivered.value, Ok(Value::Unit));
    assert!(!delivered.render_requested);
    assert_eq!(test.commands().len(), 4);
    assert_eq!(test.commands()[3].call.actor, Some(Some(actor(1))));
    {
        let completions = test.plugin().completions.borrow();
        let [(initiator, result)] = completions.as_slice() else {
            panic!("expected exactly one callback during grace");
        };
        assert_eq!(initiator, &actor(1));
        assert_eq!(result.exit_code, Some(7));
        assert_eq!(result.stdout, [255]);
        assert_eq!(result.stderr, [0]);
        assert_eq!(result.context, grace_context);
    }
    status(&mut test, true);
    test.verify().unwrap();

    test.expect(
        PluginCommand::Unsubscribe([EventType::RunCommandResult].into()),
        TypedReply::Unit(()),
    )
    .unwrap();
    let cancelled = test
        .turn(
            Some(actor(3)),
            Operation::Cancel,
            Entry::Restore,
            Group::Continue,
        )
        .unwrap();
    assert_eq!(cancelled.value, Ok(Value::Unit));
    assert!(!cancelled.render_requested);
    assert_eq!(test.commands().len(), 5);
    // The last retired task supplies the subscription release actor.
    assert_eq!(test.commands()[4].call.actor, Some(Some(actor(2))));
    test.verify().unwrap();

    assert_eq!(test.plugin().updates, 3);
    let late = Event::RunCommandResult(Some(0), vec![], vec![], late_context);
    let rejected = test.update(actor(4), late).unwrap();
    assert_eq!(
        rejected.value,
        Err("invalid operation during cleanup".into())
    );
    assert!(!rejected.render_requested);
    assert_eq!(rejected.output, Port::Text(String::new()));
    assert_eq!(test.plugin().updates, 3);
    assert_eq!(test.plugin().completions.borrow().len(), 1);
    assert_eq!(test.commands().len(), 5);
    test.verify_script().unwrap();
}

#[test]
fn wrong_deferred_arguments_or_serial_break_the_exchange() {
    for (label, serial) in [("wrong", 1), ("actual", 2)] {
        let mut test = Harness::start(Guest::default(), parent()).unwrap();
        test.expect(
            PluginCommand::Subscribe([EventType::RunCommandResult].into()),
            TypedReply::Unit(()),
        )
        .unwrap();
        test.expect_run_command(run(label), serial).unwrap();
        let delivery = test
            .update(actor(1), start("actual"))
            .unwrap_err()
            .to_string();
        assert!(
            delivery.contains("scripted command mismatch at command #2"),
            "{delivery}"
        );
        assert!(delivery.contains("arguments differ"), "{delivery}");
        assert_eq!(test.verify().unwrap_err().to_string(), delivery);
    }
}

#[test]
fn unscripted_call_fails_even_if_the_guest_ignores_the_error() {
    let mut test = Harness::start(Guest::default(), parent()).unwrap();
    let delivery = test
        .update(actor(1), Event::InputReceived)
        .unwrap_err()
        .to_string();
    assert!(delivery.contains("unscripted command #1"), "{delivery}");
    assert_eq!(test.verify().unwrap_err().to_string(), delivery);
}

#[test]
fn unused_reply_fails_verification() {
    let mut test = Harness::start(Guest::default(), parent()).unwrap();
    test.expect_run_command(run("unused"), 1).unwrap();
    assert!(test
        .verify()
        .unwrap_err()
        .to_string()
        .contains("1 unused scripted replies"));
}

#[test]
fn malformed_deferred_expectations_leave_the_script_empty() {
    let mut test = Harness::start(Guest::default(), parent()).unwrap();
    let mut reserved = run("reserved");
    let mut empty = run("empty");
    if let PluginCommand::RunCommand(_, _, _, context, ..) = &mut reserved {
        context.insert("yinz.sdk.request".into(), "injected".into());
    }
    if let PluginCommand::RunCommand(argv, ..) = &mut empty {
        argv.clear();
    }
    for (command, serial, message) in [
        (PluginCommand::Write(vec![]), 1, "expected RunCommand"),
        (reserved, 1, "reserved request context"),
        (run("zero"), 0, "expected a positive task serial"),
        (empty, 1, "empty RunCommand argv"),
    ] {
        assert!(matches!(
            test.expect_run_command(command, serial),
            Err(Error::Local(error)) if error == message
        ));
        test.verify().unwrap();
    }
}
