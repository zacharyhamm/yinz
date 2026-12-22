//! The sequences a plugin prints to have the host draw UI. `ESC P y <component>;<params> ESC \`
//! draws a component. `CSI = <face>;<joined> m` marks the text after it as a button's face, on
//! which native windows draw edges.

/// The final byte that marks a DCS sequence as a UI component. This is the fork's marker:
/// upstream Zellij uses `z`, so ported upstream serializers and parsers must use this instead.
pub const UI_COMPONENT_DCS_FINAL: char = 'y';

/// `ESC P` followed by [`UI_COMPONENT_DCS_FINAL`]: what every serialized UI component starts with.
pub const UI_COMPONENT_DCS_PREFIX: &str = "\u{1b}Py";

const _: () = assert!(
    UI_COMPONENT_DCS_PREFIX.len() == 3
        && UI_COMPONENT_DCS_PREFIX.as_bytes()[2] == UI_COMPONENT_DCS_FINAL as u8,
    "the prefix must end with the final byte"
);

/// The final `m` parameters of the button mark, after the private marker `=`.
pub const BUTTON_MARK_END: u16 = 0;
pub const BUTTON_MARK_RAISED: u16 = 1;
pub const BUTTON_MARK_PRESSED: u16 = 2;

/// Marks painted text as a button's face. The mark outlasts the style resets in the text, and has
/// no width or colors of its own. `joined` text continues the button in the row above.
pub fn mark_button(face: &str, pressed: bool, joined: bool) -> String {
    let kind = if pressed {
        BUTTON_MARK_PRESSED
    } else {
        BUTTON_MARK_RAISED
    };
    let joined = u8::from(joined);
    format!("\u{1b}[={kind};{joined}m{face}\u{1b}[={BUTTON_MARK_END}m")
}
