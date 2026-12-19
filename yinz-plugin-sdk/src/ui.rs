//! Native widgets and event adapters for synchronous render turns.
//!
//! Use the `serialize_*` functions for complete component strings. Ribbons use
//! [Text], lists use collections of [NestedListItem]. For standalone buttons
//! and labels use [Button::serialize] and [Label::serialize]. Return the whole
//! frame from [Plugin::render](crate::Plugin::render). Keep stdout and
//! [Host::output] free of frame bytes.
//!
//! Keep independent forms, layout and image state per [Host::actor] when
//! clients can interact independently. Drop just the retiring attachment's
//! state in [Plugin::retire_client](crate::Plugin::retire_client). Transmit
//! each PNG and its virtual placement once per attachment, including on
//! reconnect. Position and emit [image_row] placeholders on every frame.
//!
//! This example uses one draft. Enable `test-support` to run its Harness
//! assertions without a session. In a standalone plugin, enable the feature
//! on the SDK dev-dependency and copy the rendered example as written.
//! The SDK's own doctest uses a hidden guard so it can also compile with
//! `ui` alone.
//!
//! ```
//! use std::collections::BTreeMap;
//! use yinz_plugin_sdk::{
//!     types::data::EventType,
//!     ui::{Form, TextInput, finish_frame, form_event},
//!     Capabilities, Event, Host, Plugin, PluginCommand,
//! };
//!
//! struct Editor(Form);
//!
//! fn subscribe() -> PluginCommand {
//!     PluginCommand::Subscribe([EventType::Key, EventType::Mouse].into())
//! }
//!
//! impl Plugin for Editor {
//!     const CAPABILITIES: Capabilities = Capabilities { render: true, ..Capabilities::NONE };
//!
//!     fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
//!         if let Err(error) = host.command(subscribe()) {
//!             host.log(&error.to_string());
//!         }
//!     }
//!
//!     fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
//!         form_event(&mut self.0, &event).should_render()
//!     }
//!
//!     fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
//!         let buffer = self.0.render_buffer_in_viewport(0, 0, columns, rows);
//!         finish_frame(host, buffer).unwrap_or_else(|error| {
//!             host.log(&error.to_string());
//!             String::new() // Clear the frame on a recoverable rejection.
//!         })
//!     }
//! }
//!
//! let plugin = Editor(Form::new().field("name", "Name", TextInput::empty()));
//! # #[cfg(feature = "test-support")]
//! # {
//! use yinz_plugin_sdk::{
//!     testing::{Harness, parent}, types::data::{BareKey, KeyWithModifier},
//!     Actor, TypedReply, v1,
//! };
//! let mut test = Harness::start(plugin, parent())?;
//! let actor = Actor { id: 1, generation: None };
//! test.expect(subscribe(), TypedReply::Unit(()))?;
//! assert!(test.load(actor.clone(), BTreeMap::new(), false)?.loaded);
//! let enter = Event::Key(KeyWithModifier::new(BareKey::Enter));
//! assert!(test.update(actor.clone(), enter)?.render_requested);
//! test.expect(PluginCommand::ShowCursor(Some((6, 0))), TypedReply::Unit(()))?;
//! let turn = test.render(actor, 2, 30)?;
//! assert!(matches!(turn.value, Ok(v1::Value::Frame(s)) if !s.is_empty()));
//! test.verify()?;
//! # }
//! # Ok::<(), yinz_plugin_sdk::Error>(())
//! ```

use crate::{types::data::Mouse, Error, Event, Host, PluginCommand, TypedReply};

pub use yinz_tile::ui_components::{
    forms::{
        column_to_cursor, fuzzy_filter, list_window, take_columns, viewport, viewport_window,
        Button, ButtonStyle, Checkbox, Combo, Dialog, Field, FieldId, Form, FormEvent, InputAction,
        Label, Match, RadioGroup, Rect, RenderBuffer, Select, TextInput,
    },
    image_row, place_image_sequence, png_transmit_sequence, serialize_nested_list,
    serialize_nested_list_with_coordinates, serialize_ribbon, serialize_ribbon_line,
    serialize_ribbon_line_with_coordinates, serialize_ribbon_with_coordinates, serialize_table,
    serialize_table_with_coordinates, serialize_text, serialize_text_with_coordinates,
    NestedListItem, Table, Text, MAX_IMAGE_ID,
};

/// Column measurement and clipping work on display-ready grapheme clusters.
/// For raw text, sanitize first. Use `wrap_input` for lossless editable rows.
pub mod text {
    pub use yinz_tile::text::{
        sanitize, truncate, truncate_with_ellipsis, width, wrap, wrap_input, WrappedLine,
    };
}

/// Parse once and wrap on resize, or render in one step. Convert each visible
/// line with `style_text(&line.text, &line.styles, false)` before serialization.
#[cfg(feature = "markdown")]
pub mod markdown {
    pub use yinz_tile_markdown::{
        parse, render, style_text, wrap, MdBlock, MdLine, MdStyle, Options,
    };
}

fn has_open_dropdown(form: &Form) -> bool {
    form.fields().iter().any(|field| {
        field.select().is_some_and(Select::is_open) || field.combo().is_some_and(Combo::is_open)
    })
}

/// Forward keyboard and mouse events to the most recently rendered form.
/// When at least two rows fit, an open Select or Combo has room for a choice
/// below its field. In a shorter viewport the field itself takes priority.
/// Deliver the whole mouse gesture including holds, hover and release.
/// Hover keeps dropdown rows in place. Forward the host's hover before
/// each vertical wheel event to scroll an open Select or Combo under the
/// pointer without committing a value. Each event moves at most one page.
/// Redraw after refreshing a list or replacing its widget. Until the changed
/// list is drawn, Enter on a highlighted choice returns [FormEvent::FocusMoved]
/// to request a redraw. Confirm with Enter after redraw or cancel with Esc.
/// Navigation and Enter on unchanged options can share a batch. A click on the
/// old list cannot commit a value from the new list. Restoring a clone
/// with rows from a different draw also disables option clicks until redraw.
/// Pressing a suggestion keeps an active Combo in edit mode until release
/// commits the choice.
/// A pressed checkbox, radio option, Select row or Combo arrow keeps its
/// row until release, focus loss or resize.
/// Combo clicks use the visible arrow and text window. Moving an editor's
/// caret starts a new undo group for typing.
/// A press that only dismisses a dropdown returns [FormEvent::FocusMoved].
/// Use [FormEvent::should_render] to request a redraw from the update hook.
pub fn form_event(form: &mut Form, event: &Event) -> FormEvent {
    match event {
        Event::Key(key) => form.handle_key_in_viewport(key.clone()),
        Event::Mouse(mouse) => {
            // Tile can dismiss the list before reporting a miss on the underlying form.
            let was_open = matches!(mouse, Mouse::LeftClick(..)) && has_open_dropdown(form);
            let action = form.handle_mouse_in_viewport(*mouse);
            if was_open && action == FormEvent::Ignored && !has_open_dropdown(form) {
                FormEvent::FocusMoved
            } else {
                action
            }
        },
        _ => FormEvent::Ignored,
    }
}

/// Like [form_event], using the hit rectangles from [Dialog::render_buffer].
pub fn dialog_event(dialog: &mut Dialog, event: &Event) -> FormEvent {
    form_event(dialog.form_mut(), event)
}

/// Route keys to a standalone editor. For left presses, supply the prompt
/// and one-row rectangle used to draw its [viewport]. Moving the caret
/// starts a new undo group for subsequent typing. Other events and
/// presses outside that row return [InputAction::NoAction].
pub fn input_event(input: &mut TextInput, event: &Event, prompt: &str, row: Rect) -> InputAction {
    match event {
        Event::Key(key) => input.handle_key(key.clone()),
        Event::Mouse(Mouse::LeftClick(line, column))
            if row.rows == 1 && usize::try_from(*line) == Ok(row.y) =>
        {
            let Some(local) = column.checked_sub(row.x).filter(|&x| x < row.columns) else {
                return InputAction::NoAction;
            };
            let current = input.get_cursor_position();
            let cursor = column_to_cursor(prompt, input.get_text(), current, row.columns, local);
            if cursor != current {
                // Native movement ends insert coalescing. The position setter alone does not.
                input.move_to_start();
                input.set_cursor_position(cursor);
            }
            InputAction::Continue
        },
        _ => InputAction::NoAction,
    }
}

/// Apply the final buffer's cursor request under the current render actor.
/// `None` leaves it alone, `Some(None)` hides it and `Some(Some((x, y)))`
/// places it. The callback completes before returning the frame, including
/// an empty frame that clears the display. Delivery is not atomic. Handle
/// errors in the render hook without retrying the command.
pub fn finish_frame(host: &mut Host<'_>, buffer: RenderBuffer) -> Result<String, Error> {
    if let Some(position) = buffer.cursor {
        host.call(PluginCommand::ShowCursor(position), |reply| match reply {
            TypedReply::Unit(()) => Some(()),
            _ => None,
        })?;
    }
    Ok(buffer.output)
}

#[cfg(test)]
#[path = "unit/ui.rs"]
mod tests;
