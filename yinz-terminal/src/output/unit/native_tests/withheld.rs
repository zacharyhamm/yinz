//! Frames composed for a native client but never sent, because its window is full.
use super::super::output_tests::{create_test_kitty_parts, kitty_chunk, store_test_kitty_image};
use super::*;
use crate::ui::damage::CellRect;

const CLIENT: ClientId = ClientId::new(1);
const OTHER: ClientId = ClientId::new(2);
const SIZE: Size = Size { cols: 12, rows: 4 };

fn pass(clients: &[ClientId]) -> Output {
    let mut output = Output::default();
    output.add_clients(
        &clients.iter().copied().collect(),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    for client in clients {
        output.set_native_geometry(*client, tiled_geometry(), Vec::new());
    }
    output
}

fn row(text: &str) -> Vec<CharacterChunk> {
    vec![CharacterChunk::new(
        text.chars().map(TerminalCharacter::new).collect(),
        2,
        1,
    )]
}

fn send(
    output: &mut Output,
    states: &mut HashMap<ClientId, NativeRenderState>,
) -> HashMap<ClientId, Vec<u8>> {
    let sizes = states.keys().map(|client| (*client, SIZE)).collect();
    output.serialize_native(states, &sizes, &HashMap::new())
}

/// Viewers that were sent one whole frame, with the cursor shown at the origin.
fn viewers(clients: &[ClientId]) -> HashMap<ClientId, NativeRenderState> {
    let mut states = clients
        .iter()
        .map(|client| (*client, NativeRenderState::default()))
        .collect();
    let mut output = pass(clients);
    for client in clients {
        output
            .add_character_chunks_to_client(*client, row("first"), None)
            .unwrap();
        output.add_post_vte_instruction_to_client(*client, "\x1b[?25h\x1b[1;1H\x1b[m");
    }
    assert_eq!(send(&mut output, &mut states).len(), clients.len());
    states
}

fn withhold(output: &mut Output, state: &mut NativeRenderState) -> bool {
    output.withhold_client(CLIENT, state, Some(SIZE), None, false)
}

#[test]
fn a_withheld_pass_is_a_change_only_if_the_client_would_see_one() {
    let post = |text: &'static str| {
        move |output: &mut Output| output.add_post_vte_instruction_to_client(CLIENT, text)
    };
    let popup = CellRect {
        x: 1,
        y: 1,
        cols: 3,
        rows: 2,
    };
    type Compose = Box<dyn Fn(&mut Output)>;
    let cases: Vec<(&str, Compose, bool)> = vec![
        ("nothing", Box::new(|_| {}), false),
        (
            "hide and show",
            Box::new(post("\x1b[?25l\x1b[?25h\x1b[1;1H\x1b[m")),
            false,
        ),
        (
            "cells",
            Box::new(|output| {
                output
                    .add_character_chunks_to_client(CLIENT, row("later"), None)
                    .unwrap();
            }),
            true,
        ),
        ("cursor move", Box::new(post("\x1b[2;3H")), true),
        ("cursor shape", Box::new(post("\x1b[4 q")), true),
        ("cursor hide", Box::new(post("\x1b[?25l")), true),
        ("title", Box::new(post("\x1b]0;title\x07")), true),
        ("bell", Box::new(post("\x07")), true),
        ("clear", Box::new(post("\x1b[2J")), true),
        (
            "marked clear",
            Box::new(|output| output.mark_host_display_cleared_for_client(CLIENT)),
            true,
        ),
        (
            "geometry",
            Box::new(|output| {
                output.set_native_geometry(CLIENT, Default::default(), Vec::new());
            }),
            true,
        ),
        (
            "popup",
            Box::new(move |output| output.add_native_popup(CLIENT, popup, false)),
            true,
        ),
    ];
    for (name, compose, stale) in cases {
        let mut states = viewers(&[CLIENT]);
        let state = states.get_mut(&CLIENT).unwrap();
        let mut output = pass(&[CLIENT]);
        compose(&mut output);
        assert_eq!(withhold(&mut output, state), stale, "{name}");
        assert_eq!(state.skipped_frames().is_some(), stale, "{name}");
        let cleared = state
            .skipped_frames()
            .is_some_and(|skipped| skipped.cleared);
        assert_eq!(cleared, name.contains("clear"), "{name}");
        // Nothing of it is left to send.
        assert!(send(&mut output, &mut states).is_empty(), "{name}");
    }
}

#[test]
fn a_withheld_resize_or_change_outside_the_output_is_a_change() {
    let presentation = Presentation {
        terminal: SIZE,
        content: SIZE,
        background: yinz_types::data::PaletteColor::EightBit(0),
    };
    let larger = Size {
        cols: SIZE.cols + 1,
        ..SIZE
    };
    for (size, presentation, changed, cleared) in [
        (larger, None, false, true),
        (SIZE, Some(presentation), false, true),
        (SIZE, None, true, false),
    ] {
        let mut states = viewers(&[CLIENT]);
        let state = states.get_mut(&CLIENT).unwrap();
        let mut output = pass(&[CLIENT]);
        assert!(output.withhold_client(CLIENT, state, Some(size), presentation, changed));
        assert_eq!(state.skipped_frames().unwrap().cleared, cleared);
    }
}

#[test]
fn a_withheld_image_or_its_removal_is_a_change() {
    let parts = create_test_kitty_parts();
    let image = store_test_kitty_image(&parts.0, 30, 40);
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1));
    let compose = |images: usize| {
        let mut output = Output {
            kitty_image_store: parts.0.clone(),
            kitty_host_state: parts.2.clone(),
            ..Default::default()
        };
        output.add_clients(
            &HashSet::from([CLIENT]),
            Rc::new(RefCell::new(LinkHandler::new())),
            None,
        );
        *output.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 10,
            height: 20,
        });
        set_image_pane(&mut output, CLIENT, pane, 12, 4);
        let chunks = (0..images).map(|_| kitty_chunk(image, 1, 2, 1)).collect();
        output.add_kitty_image_chunks_to_client(CLIENT, pane, chunks, None);
        output
    };
    // Before the image was sent, then after.
    for shown in [false, true] {
        let mut states = HashMap::from([(CLIENT, NativeRenderState::default())]);
        send(&mut compose(shown.into()), &mut states);
        let state = states.get_mut(&CLIENT).unwrap();
        assert!(withhold(&mut compose((!shown).into()), state));
        // The next frame is still built on the one the client has.
        let frames = send(&mut compose((!shown).into()), &mut states);
        assert!(!decode(&frames[&CLIENT]).unwrap().graphics().is_empty());
    }
}

/// A skipped frame leaves no trace in the sequence, the links or the other client's frame, and
/// what it cleared or rang is remembered however many more are skipped.
#[test]
fn withheld_passes_keep_the_last_frame_as_the_baseline() {
    let mut states = viewers(&[CLIENT, OTHER]);
    for (step, instruction) in ["\x07", "\x1b[2J", "\x1b[2;2H"].into_iter().enumerate() {
        let mut output = pass(&[CLIENT, OTHER]);
        for client in [CLIENT, OTHER] {
            output
                .add_character_chunks_to_client(client, row("later"), None)
                .unwrap();
        }
        output.add_post_vte_instruction_to_client(CLIENT, instruction);
        assert!(withhold(&mut output, states.get_mut(&CLIENT).unwrap()));
        let frames = send(&mut output, &mut states);
        assert!(!frames.contains_key(&CLIENT));
        let other = decode(&frames[&OTHER]).unwrap();
        assert_eq!(other.header().seq, step as u64 + 2);
    }
    // An empty pass does not make what the client shows current again.
    let mut output = pass(&[CLIENT]);
    let state = states.get_mut(&CLIENT).unwrap();
    assert!(withhold(&mut output, state));
    assert!(state.skipped_frames().unwrap().cleared);

    let mut output = pass(&[CLIENT]);
    output
        .add_character_chunks_to_client(CLIENT, row("whole"), None)
        .unwrap();
    // The held bell comes before what this pass itself says.
    output.add_post_vte_instruction_to_client(CLIENT, "\x1b]0;title\x07");
    let frames = send(&mut output, &mut states);
    let frame = decode(&frames[&CLIENT]).unwrap();
    assert_eq!(frame.header().seq, 2);
    assert_eq!(frame.sideband(), b"\x07\x1b]0;title\x07");
    assert_eq!(states[&CLIENT].skipped_frames(), None);
}
