//! Handled input acknowledged in a client's own frames.
use super::*;
use std::time::{Duration, Instant};
use yinz_types::render_negotiation as caps;

pub(super) const CLIENT: ClientId = ClientId::new(1);
pub(super) const OTHER: ClientId = ClientId::new(2);
pub(super) const SIZE: Size = Size { cols: 12, rows: 4 };

pub(super) fn viewer(features: u32) -> NativeRenderState {
    let mut offer = caps::Offer::reader(None);
    offer.features |= features;
    NativeRenderState::negotiated(offer.select(None).unwrap(), None, None)
}

pub(super) fn pass(clients: &[ClientId], text: &str) -> Output {
    let mut output = Output::default();
    output.add_clients(
        &clients.iter().copied().collect(),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    for client in clients {
        output.set_native_geometry(*client, tiled_geometry(), Vec::new());
        let cells = text.chars().map(TerminalCharacter::new).collect();
        let row = CharacterChunk::new(cells, 2, 1);
        output
            .add_character_chunks_to_client(*client, vec![row], None)
            .unwrap();
    }
    output
}

pub(super) fn send(
    output: &mut Output,
    states: &mut HashMap<ClientId, NativeRenderState>,
) -> HashMap<ClientId, Vec<u8>> {
    let sizes = states.keys().map(|client| (*client, SIZE)).collect();
    output.serialize_native(states, &sizes, &HashMap::new())
}

fn acks(frames: &HashMap<ClientId, Vec<u8>>) -> HashMap<ClientId, Option<u64>> {
    let ack = |bytes: &Vec<u8>| decode(bytes).unwrap().input_ack;
    frames.iter().map(|(id, bytes)| (*id, ack(bytes))).collect()
}

#[test]
fn newer_input_restarts_the_delay_and_a_due_count_is_sent_once() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut states = HashMap::from([(CLIENT, viewer(caps::INPUT_ACKS))]);
    let state = states.get_mut(&CLIENT).unwrap();
    assert_eq!(state.input_ack_deadline(), None);
    state.note_handled_input(1, at(0));
    assert_eq!(state.input_ack_deadline(), Some(at(250)));
    assert!(!state.expire_input_ack(at(249)));
    state.note_handled_input(2, at(249));
    assert!(!state.expire_input_ack(at(250)));
    // A frame before the count is due does not carry it.
    let early = send(&mut pass(&[CLIENT], "early"), &mut states);
    assert_eq!(acks(&early)[&CLIENT], None);

    let state = states.get_mut(&CLIENT).unwrap();
    assert!(state.expire_input_ack(at(499)));
    // It is due until a frame carries it, and has nothing left to wait for.
    assert!(state.owes_input_ack() && !state.expire_input_ack(at(9999)));
    assert_eq!(state.input_ack_deadline(), None);
    let due = send(&mut pass(&[CLIENT], "due"), &mut states);
    assert_eq!(acks(&due)[&CLIENT], Some(2));
    assert!(!states[&CLIENT].owes_input_ack());
    let later = send(&mut pass(&[CLIENT], "later"), &mut states);
    assert_eq!(acks(&later)[&CLIENT], None);
}

#[test]
fn a_withheld_client_gets_the_newest_due_count_with_its_repaint() {
    let start = Instant::now();
    let mut states = [CLIENT, OTHER]
        .map(|client| (client, viewer(caps::INPUT_ACKS)))
        .into();
    send(&mut pass(&[CLIENT, OTHER], "first"), &mut states);
    for count in [3, 5] {
        let state = states.get_mut(&CLIENT).unwrap();
        state.note_handled_input(count, start);
        assert!(state.expire_input_ack(start + INPUT_ACK_DELAY));
        let mut output = pass(&[CLIENT, OTHER], "missed");
        assert!(output.withhold_client(CLIENT, state, Some(SIZE), None, false));
        assert_eq!(
            acks(&send(&mut output, &mut states)),
            HashMap::from([(OTHER, None)])
        );
    }
    let repaint = send(&mut pass(&[CLIENT], "missed"), &mut states);
    assert_eq!(acks(&repaint)[&CLIENT], Some(5));
}

#[test]
fn an_acknowledgement_leaves_the_other_viewers_without_a_frame() {
    let start = Instant::now();
    let mut states = [CLIENT, OTHER]
        .map(|client| (client, viewer(caps::INPUT_ACKS)))
        .into();
    send(&mut pass(&[CLIENT, OTHER], "first"), &mut states);
    let state = states.get_mut(&CLIENT).unwrap();
    state.note_handled_input(1, start);
    state.expire_input_ack(start + INPUT_ACK_DELAY);
    let mut output = pass(&[CLIENT, OTHER], "");
    output.keep_only_clients(&[CLIENT]);
    let frames = send(&mut output, &mut states);
    assert_eq!(acks(&frames), HashMap::from([(CLIENT, Some(1))]));
}

#[test]
fn without_the_feature_handled_input_changes_no_byte() {
    let frames = |input: bool| -> Vec<Vec<u8>> {
        let start = Instant::now();
        let mut states = HashMap::from([(CLIENT, viewer(0))]);
        ["one", "two", "three"]
            .into_iter()
            .map(|text| {
                let state = states.get_mut(&CLIENT).unwrap();
                if input {
                    state.note_handled_input(1, start);
                    assert_eq!(state.input_ack_deadline(), None);
                    assert!(!state.expire_input_ack(start + INPUT_ACK_DELAY * 2));
                }
                let mut frames = send(&mut pass(&[CLIENT], text), &mut states);
                frames.remove(&CLIENT).unwrap()
            })
            .collect()
    };
    assert_eq!(frames(true), frames(false));
}
