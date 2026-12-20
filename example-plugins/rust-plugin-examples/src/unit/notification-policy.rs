use super::*;
#[path = "load.rs"]
mod harness;
#[test]
fn external_fixture_load() {
    let mut test = harness::load(Policy, &["Subscribe"]);
    use yinz_plugin_sdk::{json, Actor};
    for (source, body, expected) in [
        (NotificationSource::Toast, "ordinary", json!("Pass")),
        (
            NotificationSource::Toast,
            "debug: details",
            json!("Suppress"),
        ),
        (
            NotificationSource::Toast,
            "build finished successfully",
            json!({"Replace":{"title":"Build","body":"Ready to review","delivery":"Both"}}),
        ),
        (
            NotificationSource::Osc9,
            "ordinary",
            json!({"Replace":{"title":null,"body":null,"delivery":"Toast"}}),
        ),
    ] {
        use yinz_plugin_sdk::types::{
            internal_ids::NotificationId, notifications::NotificationData, units::UnixMillis,
        };
        let request = Event::NotificationRequested(NotificationData {
            id: NotificationId::new(7),
            received_at_unix_ms: UnixMillis::new(0),
            source,
            pane_id: None,
            plugin_id: None,
            title: "Original".into(),
            body: body.into(),
            delivery: Delivery::Both,
        });
        test.update(
            Actor {
                id: 1,
                generation: None,
            },
            request,
        )
        .unwrap();
        assert_eq!(
            json!(test.commands().last().unwrap().decoded),
            json!({"ResolveNotification":{"id":7,"decision":expected}})
        );
    }
    test.verify().unwrap();
}
