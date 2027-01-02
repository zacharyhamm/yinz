//! A client's frames say when it enters and leaves Locked mode.
use super::input_ack::{pass, send, viewer, CLIENT, OTHER, SIZE};
use super::*;
use yinz_types::render_negotiation as caps;

fn reports(frames: &HashMap<ClientId, Vec<u8>>) -> HashMap<ClientId, Option<bool>> {
    let locked = |bytes: &Vec<u8>| decode(bytes).unwrap().locked;
    let reports = frames.iter().map(|(id, bytes)| (*id, locked(bytes)));
    reports.collect()
}

#[test]
fn the_first_frame_and_each_one_after_a_change_say_the_mode() {
    let mut states = HashMap::from([(CLIENT, viewer(caps::LOCKED_MODE))]);
    for (locked, said) in [
        (false, Some(false)),
        (false, None),
        (true, Some(true)),
        (true, None),
        (false, Some(false)),
    ] {
        let state = states.get_mut(&CLIENT).unwrap();
        assert_eq!(state.owes_locked(locked), said.is_some());
        state.set_locked(locked);
        let frames = send(&mut pass(&[CLIENT], "text"), &mut states);
        assert_eq!(reports(&frames)[&CLIENT], said);
        assert!(!states[&CLIENT].owes_locked(locked));
    }
}

#[test]
fn a_withheld_client_gets_the_last_mode_with_its_repaint() {
    // The client enters Locked mode while it gets no frames, and stays or leaves again.
    for (modes, said) in [([true, true], Some(true)), ([true, false], None)] {
        let mut states = [CLIENT, OTHER]
            .map(|client| (client, viewer(caps::LOCKED_MODE)))
            .into();
        send(&mut pass(&[CLIENT, OTHER], "first"), &mut states);
        for locked in modes {
            let state = states.get_mut(&CLIENT).unwrap();
            state.set_locked(locked);
            let changed = state.owes_locked(locked);
            let mut output = pass(&[CLIENT, OTHER], "missed");
            assert!(output.withhold_client(CLIENT, state, Some(SIZE), None, changed));
            let frames = send(&mut output, &mut states);
            assert_eq!(reports(&frames), HashMap::from([(OTHER, None)]));
        }
        let repaint = send(&mut pass(&[CLIENT], "missed"), &mut states);
        assert_eq!(reports(&repaint)[&CLIENT], said);
    }
}

#[test]
fn without_the_feature_the_mode_changes_no_byte() {
    let frames = |locked: bool| -> Vec<Vec<u8>> {
        let mut states = HashMap::from([(CLIENT, viewer(0))]);
        ["one", "two", "three"]
            .into_iter()
            .map(|text| {
                let state = states.get_mut(&CLIENT).unwrap();
                assert!(!state.owes_locked(locked));
                state.set_locked(locked);
                let mut frames = send(&mut pass(&[CLIENT], text), &mut states);
                frames.remove(&CLIENT).unwrap()
            })
            .collect()
    };
    assert_eq!(frames(true), frames(false));
}
