use super::*;
#[path = "load.rs"]
mod harness;
use yinz_plugin_sdk::{Actor, PluginCommand};

#[test]
fn status_segment_counter() {
    let mut test = harness::load(Counter::default(), &["Subscribe", "PutStatusSegment"]);
    for _ in 0..3 {
        test.update(
            Actor {
                id: 2,
                generation: None,
            },
            Event::StatusSegmentActivated("button".into()),
        )
        .unwrap();
    }
    let commands = test.commands();
    assert_eq!(commands[1].decoded, commands[3].decoded);
    assert_eq!(
        commands[5].decoded,
        Some(PluginCommand::RemoveStatusSegment("button".into()))
    );
    let Some(PluginCommand::PutStatusSegment(row)) = &commands[6].decoded else {
        panic!()
    };
    assert_eq!(row.audience, StatusAudience::Actor);
    assert_eq!(row.text, "Clicks=3");
    test.verify().unwrap();
}
