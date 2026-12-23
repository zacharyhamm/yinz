use super::{Caller, Provider, COMMAND, LIMIT};
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    json,
    testing::{parent, Harness},
    types::{
        data::{EventType, PipeSource},
        internal_ids::PluginId,
        units::FractionalSeconds,
    },
    v1::Port,
    Actor, Error, Event, Json, PipeMessage, PluginCommand, TypedReply,
};

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}

fn message(name: &str, payload: &str) -> PipeMessage {
    PipeMessage::new(
        PipeSource::Plugin(PluginId::new(2)),
        name,
        &Some(payload.into()),
        &None,
        true,
    )
}

/// Send `payload` to the provider as a call and return its answer.
fn provide(payload: &str) -> Result<Json, Error> {
    let mut test = Harness::start(Provider, parent())?;
    test.respond_with(|_| Ok(Json::Null));
    test.load(actor(), BTreeMap::new(), false)?;
    let mut call = message(COMMAND, payload);
    call.call = Some("7".into());
    test.pipe(actor(), call)?;
    test.verify()?;
    let reply = &test.commands().last().unwrap().call.command["ReplyToCall"];
    assert_eq!(reply["call"], "7");
    Ok(reply["result"].clone())
}

/// A caller that has made one call, with the ID 1.
fn caller() -> Result<Harness<Caller>, Error> {
    let mut test = Harness::start(Caller::default(), parent())?;
    let unit = || TypedReply::Unit(());
    test.expect(
        PluginCommand::Subscribe([EventType::CustomMessage].into()),
        unit(),
    )?;
    test.load(actor(), BTreeMap::new(), false)?;
    test.expect(
        PluginCommand::CallCommand {
            id: "1".into(),
            name: COMMAND.into(),
            payload: Some("21".into()),
        },
        unit(),
    )?;
    test.expect(PluginCommand::Subscribe([EventType::Timer].into()), unit())?;
    test.expect(
        PluginCommand::SetTimeout(FractionalSeconds::new(LIMIT.as_secs_f64())),
        unit(),
    )?;
    test.pipe(actor(), message("double", "21"))?;
    test.verify()?;
    Ok(test)
}

/// What the caller logs for a result.
fn receive(test: &mut Harness<Caller>, id: &str, result: &Json) -> Result<Port, Error> {
    let body = json!({"id":id,"result":result}).to_string();
    let event = Event::CustomMessage("command-result".into(), body);
    Ok(test.update(actor(), event)?.diagnostics)
}

#[test]
fn the_caller_logs_what_the_provider_answers_once() -> Result<(), Error> {
    let doubled = provide("21")?;
    assert_eq!(doubled, json!({"Ok":"42"}));
    let mut test = caller()?;
    assert_eq!(receive(&mut test, "2", &doubled)?, Port::default());
    assert_eq!(
        receive(&mut test, "1", &doubled)?,
        Port::Text("call 1: 42\n".into())
    );
    assert_eq!(receive(&mut test, "1", &doubled)?, Port::default());

    let refused = provide("many")?;
    assert_eq!(refused, json!({"Err":"the payload must be a number"}));
    // The host adds the kind.
    let failed = json!({"Err":{"kind":"failed","message":refused["Err"]}});
    let mut test = caller()?;
    assert_eq!(
        receive(&mut test, "1", &failed)?,
        Port::Text("call 1: \"failed\" \"the payload must be a number\"\n".into())
    );
    test.verify()
}

#[test]
fn the_caller_gives_up_and_ignores_a_later_result() -> Result<(), Error> {
    let mut test = caller()?;
    test.advance(LIMIT)?;
    test.expect(
        PluginCommand::Unsubscribe([EventType::Timer].into()),
        TypedReply::Unit(()),
    )?;
    let timer = Event::Timer(FractionalSeconds::new(LIMIT.as_secs_f64()));
    assert_eq!(
        test.update(actor(), timer)?.diagnostics,
        Port::Text("call 1: no result in time, outcome unknown\n".into())
    );
    assert_eq!(
        receive(&mut test, "1", &json!({"Ok":"42"}))?,
        Port::default()
    );
    test.verify()
}
