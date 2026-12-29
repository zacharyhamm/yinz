use super::*;
#[path = "load.rs"]
mod harness;
use yinz_plugin_sdk::{
    testing::Harness, types::data::KeyWithModifier, v1::Value, Actor, StatusStyle,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

fn snapshot(test: &mut Harness<Renderer>, rows: Vec<StatusSegmentView>) -> String {
    test.update(CLIENT, Event::StatusSegments(rows)).unwrap();
    let Value::Frame(frame) = test.render(CLIENT, 5, 80).unwrap().value.unwrap() else {
        panic!("missing status frame");
    };
    frame
}

#[test]
fn status_segment_prompts_and_plain_keys_follow_available_handles() {
    let mut test = harness::load(Renderer::default(), &["Subscribe"]);
    let key = |c| KeyWithModifier::new(BareKey::Char(c));
    let row = |text: &str, handle: Option<&str>| StatusSegmentView {
        text: text.into(),
        style: StatusStyle::Plain,
        handle: handle.map(str::to_owned),
    };
    let empty = snapshot(&mut test, vec![]);
    assert!(empty.contains("No button available"));
    assert!(!empty.contains("p retries"));
    test.update(CLIENT, Event::Key(key('a'))).unwrap();
    let mixed = snapshot(&mut test, vec![row("A", None), row("B", Some("first"))]);
    assert!(mixed.contains("a activates #2 (B)"));
    assert!(!mixed.contains("p retries"));
    test.update(CLIENT, Event::Key(key('p'))).unwrap();
    assert_eq!(test.commands().len(), 1);
    test.update(CLIENT, Event::Key(key('a'))).unwrap();
    let renewed = snapshot(&mut test, vec![row("B", Some("next"))]);
    assert!(renewed.contains("p retries previous"));
    for c in ['s', 'a', 'p'] {
        test.update(CLIENT, Event::Key(key(c).with_ctrl_modifier()))
            .unwrap();
    }
    test.update(CLIENT, Event::Key(key('p'))).unwrap();
    let passive = snapshot(&mut test, vec![row("B=3", None)]);
    assert!(passive.contains("No button available, p retries previous"));
    test.update(CLIENT, Event::Key(key('a'))).unwrap();
    test.update(CLIENT, Event::Key(key('p'))).unwrap();
    // Each synchronous key update has completed. Only the three plain keys with
    // available handles should have issued commands after the load subscription.
    assert_eq!(test.commands().len(), 4);
    for (call, handle) in test.commands()[1..].iter().zip(["first", "first", "next"]) {
        assert_eq!(
            call.decoded,
            Some(PluginCommand::ActivateStatusSegment(handle.into()))
        );
    }
    test.verify().unwrap();
}
