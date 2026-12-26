use super::*;
use yinz_plugin_sdk::{
    json,
    testing::{parent, Harness},
    types::internal_ids::{ClientId, HostId, ProcessId},
    v1::{Load, Operation, Render, Value},
    Actor, PluginIds, TypedReply,
};

fn actor() -> Actor {
    Actor {
        id: 4,
        generation: None,
    }
}

fn loaded(probe_reply: Result<(), String>) -> Result<Harness<Clock>, Error> {
    let mut test = Harness::start(Clock::default(), parent())?;
    test.expect(
        PluginCommand::Subscribe(
            [
                EventType::Key,
                EventType::Timer,
                EventType::RunCommandResult,
            ]
            .into(),
        ),
        TypedReply::Unit(()),
    )?;
    test.expect(
        PluginCommand::GetPluginIds,
        TypedReply::PluginIds(PluginIds {
            plugin_id: PluginId::new(37),
            yinz_pid: ProcessId::new(20),
            initial_cwd: "/".into(),
            client_id: ClientId::new(4),
            hostname: "local".into(),
            host_id: HostId::new("test"),
            max_session_name_bytes: None,
            session_incarnation: None,
        }),
    )?;
    let probe = PluginCommand::RunCommand(
        vec!["/usr/bin/true".into()],
        BTreeMap::new(),
        "/".into(),
        BTreeMap::from([("rust-clock".into(), "startup".into())]),
        Some(128),
        None,
    );
    match probe_reply {
        Ok(()) => test.expect(probe, TypedReply::Unit(()))?,
        Err(message) => test.expect_raw(
            yinz_plugin_sdk::protocol::encode_command(probe).unwrap(),
            Err(message),
        ),
    }
    let load = test.call(
        Some(actor()),
        Operation::Load(Load {
            configuration: json!({}),
            initial_render: false,
        }),
    )?;
    assert!(load.render_requested);
    Ok(test)
}

fn frame(
    test: &mut Harness<Clock>,
    rows: usize,
    columns: usize,
    lines: &[&str],
) -> Result<(), Error> {
    let turn = test.call(Some(actor()), Operation::Render(Render { rows, columns }))?;
    let expected = lines
        .iter()
        .enumerate()
        .map(|(y, line)| {
            serialize_text_with_coordinates(&Text::new(*line), 0, y, Some(columns), Some(1))
        })
        .collect();
    assert_eq!(turn.value, Ok(Value::Frame(expected)));
    Ok(())
}

fn check(test: &mut Harness<Clock>, timer: &str, probe: &str) -> Result<(), Error> {
    frame(
        test,
        4,
        60,
        &[
            "Clock [x] start 1s",
            &format!("Plugin 37 Runner PID {}", std::process::id()),
            timer,
            probe,
        ],
    )
}

fn key(c: char) -> Event {
    Event::Key(KeyWithModifier::new(BareKey::Char(c)))
}

fn result(code: i32) -> Event {
    Event::RunCommandResult(Some(code), vec![], vec![], probe_context())
}

fn start(test: &mut Harness<Clock>) -> Result<(), Error> {
    test.expect(
        PluginCommand::SetTimeout(FractionalSeconds::new(1.0)),
        TypedReply::Unit(()),
    )?;
    assert!(test.update(actor(), key('x'))?.render_requested);
    Ok(())
}

#[test]
fn command_before_timer_and_restart() -> Result<(), Error> {
    let mut test = loaded(Ok(()))?;
    check(&mut test, "Starts 0 Timer idle", "Probe waiting")?;
    assert!(!test.update(actor(), key('y'))?.render_requested);
    assert!(
        !test
            .update(
                actor(),
                Event::RunCommandResult(Some(0), vec![], vec![], BTreeMap::new())
            )?
            .render_requested
    );
    assert!(test.update(actor(), result(0))?.render_requested);
    start(&mut test)?;
    assert!(!test.update(actor(), key('x'))?.render_requested);
    check(&mut test, "Starts 1 Timer running", "Probe ok")?;
    assert!(
        test.update(actor(), Event::Timer(FractionalSeconds::new(1.0)))?
            .render_requested
    );
    check(&mut test, "Starts 1 Timer done", "Probe ok")?;
    start(&mut test)?;
    check(&mut test, "Starts 2 Timer running", "Probe ok")?;
    test.verify()
}

#[test]
fn timer_before_failed_command_and_small_viewport() -> Result<(), Error> {
    let mut test = loaded(Ok(()))?;
    start(&mut test)?;
    assert!(
        test.update(actor(), Event::Timer(FractionalSeconds::new(1.0)))?
            .render_requested
    );
    check(&mut test, "Starts 1 Timer done", "Probe waiting")?;
    assert!(test.update(actor(), result(1))?.render_requested);
    check(&mut test, "Starts 1 Timer done", "Probe failed")?;
    frame(&mut test, 1, 5, &["Clock"])?;
    test.verify()
}

#[test]
fn rejected_probe_keeps_timer_available() -> Result<(), Error> {
    let mut test = loaded(Err("RunCommands permission denied".into()))?;
    check(
        &mut test,
        "Starts 0 Timer idle",
        "Probe unavailable - see log",
    )?;
    start(&mut test)?;
    check(
        &mut test,
        "Starts 1 Timer running",
        "Probe unavailable - see log",
    )?;
    test.verify()
}

#[test]
fn narrow_timer_shows_completion() -> Result<(), Error> {
    let mut test = loaded(Ok(()))?;
    start(&mut test)?;
    let narrow = |test: &mut Harness<Clock>, timer: &str| {
        frame(
            test,
            4,
            15,
            &["Clock [x] start", "Plugin 37 Runne", timer, "Probe waiting"],
        )
    };
    narrow(&mut test, "1 running")?;
    assert!(
        test.update(actor(), Event::Timer(FractionalSeconds::new(1.0)))?
            .render_requested
    );
    narrow(&mut test, "1 done")?;
    test.verify()
}
