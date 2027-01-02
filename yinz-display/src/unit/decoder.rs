use super::*;
use yinz_key_codec::keys::{serialize_kitty, serialize_native_key, serialize_non_kitty};

fn key(name: &str) -> KeyWithModifier {
    name.parse().unwrap()
}

fn keys(names: &[&str]) -> Vec<KeyWithModifier> {
    names.iter().map(|name| key(name)).collect()
}

/// Every key that is typed by these bytes, in one read, byte by byte, and split in two anywhere.
fn typed(bytes: &[u8]) -> Vec<KeyWithModifier> {
    let all = Decoder::default().feed(bytes);
    let mut decoder = Decoder::default();
    let single: Vec<_> = bytes.iter().flat_map(|b| decoder.feed(&[*b])).collect();
    assert_eq!(single, all, "{bytes:?}");
    for (first, second) in (0..bytes.len()).map(|at| bytes.split_at(at)) {
        let mut decoder = Decoder::default();
        let mut split = decoder.feed(first);
        split.extend(decoder.feed(second));
        assert_eq!(split, all, "{first:?} and {second:?}");
    }
    all
}

/// The names of keys do not have a space that is typed.
const SPACE: &str = "Space";

#[test]
fn keys_arrive_as_every_side_of_a_session_sends_them() {
    let mut sent = keys(&[
        "a",
        "A",
        "é",
        "漢",
        "😀",
        "!",
        SPACE,
        "Enter",
        "Tab",
        "Backspace",
        "Up",
        "Home",
        "Delete",
        "PageDown",
        "F1",
        "F3",
        "F4",
        "F5",
        "F12",
        "Ctrl c",
        "Ctrl g",
        "Alt n",
        "Alt Enter",
        "Shift Tab",
        "Ctrl Up",
        "Ctrl Shift Left",
        "Shift F5",
        "Ctrl Delete",
        "Alt Backspace",
    ]);
    for key in &sent {
        // What the pane sends where the kitty protocol is turned off.
        let bytes = serialize_non_kitty(key).unwrap();
        assert_eq!(typed(bytes.as_bytes()), std::slice::from_ref(key));
    }
    sent.extend(keys(&[
        "Esc",
        "Ctrl é",
        "Super a",
        "Ctrl Delete",
        "Ctrl Alt Shift F1",
        "Ctrl Enter",
        "Alt [",
        "Shift Enter",
        "Ctrl ;",
        "F13",
        "F24",
        "Alt é",
        "Menu",
        "Pause",
        "PrintScreen",
        "Ctrl i",
    ]));
    for key in &sent {
        let bytes = serialize_native_key(key).unwrap();
        assert_eq!(typed(bytes.as_bytes()), std::slice::from_ref(key));
        // A session makes this of what an older terminal sent.
        if key.legacy_terminal_can_send() {
            let bytes = serialize_kitty(key).unwrap();
            assert_eq!(typed(bytes.as_bytes()), std::slice::from_ref(key));
        }
    }
    // In the order in which they came, without anything between them.
    let bytes: String = sent.iter().filter_map(serialize_native_key).collect();
    assert_eq!(typed(bytes.as_bytes()), sent);
}

#[test]
fn a_shifted_letter_is_a_capital() {
    assert_eq!(typed(b"\x1b[97;2u"), keys(&["A"]));
    assert_eq!(typed(b"\x1b[116;6u"), keys(&["Ctrl Shift t"]));
}

#[test]
fn control_characters_are_keys_with_ctrl() {
    assert_eq!(
        typed(b"\x00\x07\x1c\x1d\x1e\x1f"),
        keys(&[
            "Ctrl Space",
            "Ctrl g",
            "Ctrl \\",
            "Ctrl ]",
            "Ctrl ^",
            "Ctrl _"
        ])
    );
    // A shell's line editor reads both of these as the end of a line.
    assert_eq!(typed(b"\r\n"), keys(&["Enter", "Enter"]));
}

#[test]
fn cursor_keys_in_the_other_mode_of_a_terminal_are_the_same() {
    assert_eq!(
        typed(b"\x1bOA\x1bOH\x1bOF\x1bOP"),
        keys(&["Up", "Home", "End", "F1"])
    );
    assert_eq!(typed(b"\x1bOx"), keys(&["Alt O", "x"]));
}

#[test]
fn a_paste_types_nothing_whatever_is_in_it() {
    let paste = b"a\x1b[200~rm -rf\r\x1b[A\xff\x1b[200~\x1b[201\x1b[201~b";
    assert_eq!(typed(paste), keys(&["a", "b"]));
    assert_eq!(typed(b"\x1b[200~\x1b[201~\x1b[1;5A"), keys(&["Ctrl Up"]));
}

#[test]
fn what_is_no_key_types_nothing() {
    for other in [
        // Media keys, modifiers, and the end of a press.
        b"\x1b[57428u".as_slice(),
        b"\x1b[57441;2u",
        b"\x1b[57447u",
        b"\x1b[97;1:3u",
        // Answers and reports of a terminal.
        b"\x1b[?1u",
        b"\x1b[?62;4c",
        b"\x1b[<0;12;34M",
        b"\x1b[I\x1b[O",
        b"\x1b[5x",
        b"\x1b[999~",
        // A sequence that breaks off, and bytes that are no text.
        b"\x1b[1;",
        b"\xff\xc3",
    ] {
        let bytes = [other, b"\x1b[65u"].concat();
        assert_eq!(typed(&bytes), keys(&["A"]), "{other:?}");
    }
}

#[test]
fn the_start_of_a_sequence_is_a_key_only_if_nothing_follows() {
    for (start, name) in [("\x1b", "Esc"), ("\x1b[", "Alt ["), ("\x1bO", "Alt O")] {
        let mut decoder = Decoder::default();
        assert_eq!(decoder.feed(start.as_bytes()), []);
        assert!(decoder.may_end());
        assert_eq!(decoder.end(), Some(key(name)));
        assert_eq!((decoder.may_end(), decoder.end()), (false, None));
        assert_eq!(decoder.feed(b"a"), keys(&["a"]));
    }
    // Half of a longer one is never a key.
    for start in ["\x1b[1;5", "\x1b[200~\x1b", "é"] {
        let mut decoder = Decoder::default();
        decoder.feed(&start.as_bytes()[..start.len() - usize::from(start == "é")]);
        assert_eq!((decoder.may_end(), decoder.end()), (false, None));
    }
    assert_eq!(typed(b"\x1b\x1b[A"), keys(&["Esc", "Up"]));
}
