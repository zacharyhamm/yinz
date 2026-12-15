use super::Greeting;
use yinz_plugin_sdk::{
    json,
    testing::{parent, Harness},
    v1::{Delivery, Operation, Port},
    Actor, Error,
};

#[test]
fn greeting_handles_blank_names_and_unloads_quietly() -> Result<(), Error> {
    let mut test = Harness::start(Greeting, parent())?;
    let actor = Some(Actor {
        id: 1,
        generation: None,
    });
    let scope = json!({"registration":"greeting-1","opening":2,"view":3,"revision":4});
    for (values, text) in [
        (json!({}), "Hello, friend!"),
        (json!({"name":""}), "Hello, friend!"),
        (json!({"name":"  \t "}), "Hello, friend!"),
        (json!({"name":"Ada"}), "Hello, Ada!"),
    ] {
        test.expect_raw(
            json!({"CommandPalette":{
                "type":"reply", "scope":scope, "result":{"Ok":{
                    "type":"view", "view":{"type":"text","title":"Greeting","text":text}
                }}
            }}),
            Ok(json!(null)),
        );
        let message = json!({
            "type":"execute", "scope":scope, "handle":"submit", "values":values,
            "context":{"clientId":1, "paneId":{"Terminal":8}, "tabId":9}
        });
        test.call(actor.clone(), Operation::Palette(Delivery { message }))?;
    }
    let unload = test.call(actor, Operation::Unload)?;
    assert_eq!(unload.diagnostics, Port::Text(String::new()));
    assert_eq!(test.commands().len(), 4);
    test.verify()
}
