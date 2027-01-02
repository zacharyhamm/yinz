//! A client's frames say which keys Yinz takes from it.
use super::input_ack::{pass, send, viewer, CLIENT, OTHER, SIZE};
use super::*;
use std::sync::Arc;
use yinz_types::{
    app_pane::AppPaneId,
    keys::KeyWithModifier,
    render_negotiation as caps,
    structured_render::{AppKeys, KeySet},
};

const FEATURES: u32 = caps::APP_PANES | caps::APP_KEYS;

fn keys(taken: &str) -> Option<Arc<KeySet>> {
    Some(Arc::new(KeySet {
        moving: [taken.parse::<KeyWithModifier>().unwrap()].into(),
        ..KeySet::default()
    }))
}

fn report(keys: Option<Arc<KeySet>>, handled: u64) -> AppKeysReport {
    AppKeysReport {
        keys,
        rest: AppKeys {
            handled,
            focus: Some(AppPaneId::new(7)),
            ..AppKeys::default()
        },
    }
}

/// What the client's next frame says if it has to hear `report`.
fn say(
    states: &mut HashMap<ClientId, NativeRenderState>,
    report: &AppKeysReport,
) -> Option<AppKeys> {
    states
        .get_mut(&CLIENT)
        .unwrap()
        .set_app_keys(report.clone());
    let frames = send(&mut pass(&[CLIENT], "text"), states);
    assert!(!states[&CLIENT].owes_app_keys(report));
    decode(&frames[&CLIENT]).unwrap().app_keys
}

#[test]
fn a_frame_says_what_is_new_and_repeats_no_keys() {
    let mut states = HashMap::from([(CLIENT, viewer(FEATURES))]);
    // A client without an app hears nothing.
    assert!(!states[&CLIENT].owes_app_keys(&AppKeysReport::default()));
    assert_eq!(say(&mut states, &AppKeysReport::default()), None);

    let mut shown = None;
    for (next, repeated) in [
        (report(keys("Ctrl g"), 0), false),
        (report(keys("Ctrl g"), 1), true),
        (report(keys("Ctrl p"), 1), false),
        (report(None, 2), false),
        (report(keys("Ctrl p"), 2), false),
    ] {
        assert!(states[&CLIENT].owes_app_keys(&next));
        let mut said = say(&mut states, &next).unwrap();
        assert_eq!(said.same_keys, repeated);
        said.follow(shown.take());
        let expected = AppKeys {
            keys: next.keys.as_deref().cloned(),
            ..next.rest.clone()
        };
        assert_eq!(said, expected);
        shown = Some(said);
        assert_eq!(say(&mut states, &next), None);
    }
}

#[test]
fn a_withheld_client_gets_the_last_report_with_its_repaint() {
    let mut states = [CLIENT, OTHER]
        .map(|client| (client, viewer(FEATURES)))
        .into();
    say(&mut states, &report(keys("Ctrl g"), 1));
    for handled in [2, 3] {
        let missed = report(keys("Ctrl g"), handled);
        let state = states.get_mut(&CLIENT).unwrap();
        state.set_app_keys(missed.clone());
        let changed = state.owes_app_keys(&missed);
        let mut output = pass(&[CLIENT, OTHER], "missed");
        assert!(output.withhold_client(CLIENT, state, Some(SIZE), None, changed));
        let frames = send(&mut output, &mut states);
        assert_eq!(decode(&frames[&OTHER]).unwrap().app_keys, None);
        assert!(!frames.contains_key(&CLIENT));
    }
    let said = say(&mut states, &report(keys("Ctrl g"), 3)).unwrap();
    assert_eq!((said.handled, said.same_keys), (3, true));
}

#[test]
fn without_the_feature_the_keys_change_no_byte() {
    let frames = |report: &AppKeysReport| {
        let mut states = HashMap::from([(CLIENT, viewer(caps::APP_PANES))]);
        assert!(!states[&CLIENT].owes_app_keys(report));
        let state = states.get_mut(&CLIENT).unwrap();
        state.set_app_keys(report.clone());
        send(&mut pass(&[CLIENT], "text"), &mut states)
    };
    assert_eq!(
        frames(&report(keys("Ctrl g"), 1)),
        frames(&AppKeysReport::default())
    );
}
