//! Form widgets: labels, text inputs, choices, buttons, and the focus container
//! that ties them together.
//!
//! Forms add input state, focus traversal, and cursor handling to the
//! [`Text`](super::Text) and ribbon renderers.
//!
//! [`Form::render_buffer_in_viewport`] and [`Dialog::render_buffer`] return a
//! [`RenderBuffer`] for the caller to deliver. Use `output` as the render text.
//! A `cursor` of `None` leaves the cursor in place, `Some(None)` hides it, and
//! `Some(Some((x, y)))` places it. Send any cursor update before delivering the
//! render text.
//!
//! ```no_run
//! use yinz_tile::prelude::*;
//! use yinz_tile::ui_components::forms::*;
//!
//! # fn show_cursor(_: Option<(usize, usize)>) {}
//! # fn send_render_text(_: String) {}
//! // The caller's adapter supplies show_cursor and send_render_text.
//! fn deliver_render(buffer: RenderBuffer) {
//!     if let Some(position) = buffer.cursor {
//!         show_cursor(position);
//!     }
//!     send_render_text(buffer.output);
//! }
//!
//! let mut form = Form::new()
//!     .field("name", "Name", TextInput::empty())
//!     .checkbox("frames", "Pane frames", Checkbox::new(true))
//!     .radio("mode", "Mode", RadioGroup::new(["Normal", "Locked"]))
//!     .select("layout", "Layout", Select::new(["default", "compact"]))
//!     .combo("model", "Model", Combo::new(["opus", "sonnet"]))
//!     .button("save", Button::new("Save"));
//!
//! # let key = KeyWithModifier::new(BareKey::Enter);
//! match form.handle_key(key) {
//!     FormEvent::ButtonPressed(id) if id == "save" => { /* read form.text("name") */ },
//!     FormEvent::Ignored => { /* the plugin's own bindings apply */ },
//!     _ => {},
//! }
//!
//! deliver_render(form.render_buffer_in_viewport(0, 0, 40, 8));
//!
//! let mut dialog = Dialog::new(Text::new("Rename"), form)
//!     .help(Text::new("Arrows/Tab: move, Enter: activate, Esc: back"));
//! deliver_render(dialog.render_buffer(Rect::new(0, 0, 40, 10)));
//! ```
//!
//! - [`Form::render_buffer_in_viewport`] keeps the focused widget visible when a form
//!   has fewer rows than fields.
//! - [`FormEvent::Ignored`] means the form did not consume the key, so a plugin
//!   keeps its own bindings.
//! - Arrows traverse inactive controls. Tab and Shift-Tab always move focus.
//!   [`Form::with_traversal_keys`] adds bindings without taking active arrows.
//! - An open [`Select`] or [`Combo`] dropdown *overlays* the rows below it, so a
//!   screen that prints its own chrome after the form should check
//!   [`Form::overlay_rect`].
//! - A [`Combo`] is the field for a value that is free text but is usually one
//!   of the values that already exist: typing filters a list of suggestions,
//!   and nothing is highlighted in it until an arrow key asks for it, so Enter
//!   commits what was typed.
//! - [`Form::handle_mouse`] wants the whole click, not just the press: widgets
//!   act on `Mouse::Release`, and only when it lands back where the
//!   `Mouse::LeftClick` did. A plugin that subscribes to `EventType::Mouse` and
//!   forwards every variant gets that for free.
//! - Enter activates a control. Typing or paste also starts text editing.
//!   Enter or Esc ends text editing and preserves the text. Only buttons submit.
//! - Enter/Space opens a select or activates a radio group. Active arrows change
//!   the dropdown highlight or radio selection. Enter commits a dropdown.
//!   Enter/Space/Esc leaves a radio group and preserves its selection.
//! - Esc closes a combo's suggestions first, then ends editing on the next press.
//!   Esc on an inactive control cancels the form. Ctrl-C always cancels.
//! - Traversal ends interaction and discards uncommitted dropdown highlights.
//!   `FocusMoved` reports interaction changes; `FieldChanged` reports value changes.

mod button;
mod choice;
mod combo;
mod dialog;
mod dropdown;
mod form;
mod fuzzy;
mod label;
mod list;
mod select;
mod text_input;
mod viewport;

pub use button::{Button, ButtonStyle, Rect};
pub use choice::{Checkbox, RadioGroup};
pub use combo::{Combo, ComboAction};
pub use dialog::Dialog;
pub use dropdown::DEFAULT_MAX_VISIBLE_OPTIONS;
pub use form::{Field, FieldId, Form, FormEvent};
pub use fuzzy::{fuzzy_filter, Match};
pub use label::{Label, DEFAULT_LABEL_LEVEL};
pub use list::list_window;
pub use select::{Select, SelectAction};
pub use text_input::{InputAction, TextInput};
pub use viewport::{column_to_cursor, take_columns, viewport, viewport_window};

mod buffer;
pub use buffer::RenderBuffer;
