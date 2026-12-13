//! Compile the public surface with only the SDK's ui feature.
use yinz_plugin_sdk::{
    types::data::{BareKey, KeyWithModifier, Mouse},
    ui::{
        column_to_cursor, dialog_event, finish_frame, form_event, image_row, input_event,
        place_image_sequence, png_transmit_sequence, serialize_nested_list,
        serialize_nested_list_with_coordinates, serialize_ribbon, serialize_ribbon_line,
        serialize_ribbon_line_with_coordinates, serialize_ribbon_with_coordinates, serialize_table,
        serialize_table_with_coordinates, serialize_text, serialize_text_with_coordinates,
        take_columns,
        text::{sanitize, truncate, truncate_with_ellipsis, width, wrap, wrap_input, WrappedLine},
        viewport, viewport_window, Button, ButtonStyle, Checkbox, Combo, Dialog, Field, FieldId,
        Form, FormEvent, InputAction, Label, NestedListItem, RadioGroup, Rect, RenderBuffer,
        Select, Table, Text, TextInput, MAX_IMAGE_ID,
    },
    Capabilities, Error, Event, Host, Plugin,
};

struct Editor(Dialog);

impl Plugin for Editor {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let buffer: RenderBuffer = self.0.render_buffer(Rect::new(0, 0, columns, rows));
        let frame: Result<String, Error> = finish_frame(host, buffer);
        frame.unwrap_or_else(|error| {
            host.log(&error.to_string());
            String::new()
        })
    }
}

fn main() {
    let line = sanitize("abc日");
    let cols = width(&line);
    let _: Vec<WrappedLine> = wrap_input(&line, cols);
    let table = Table::new().add_row(wrap(&line, cols));
    let title = Text::new(truncate(&line, 3));
    let items = [NestedListItem::new(truncate_with_ellipsis(&line, 3, ""))];
    let mut save = Button::new("Save").style(ButtonStyle::Ribbon);
    let id = MAX_IMAGE_ID;
    let _parts: [String; 15] = [
        serialize_text(&title),
        serialize_text_with_coordinates(&title, 0, 0, Some(cols), Some(1)),
        serialize_table(&table),
        serialize_table_with_coordinates(&table, 0, 1, Some(cols), Some(1)),
        serialize_ribbon(&title),
        serialize_ribbon_with_coordinates(&title, 0, 2, None, None),
        serialize_ribbon_line([&title]),
        serialize_ribbon_line_with_coordinates([&title], 0, 3, None, None),
        serialize_nested_list(&items),
        serialize_nested_list_with_coordinates(&items, 0, 4, None, None),
        save.serialize(0, 5, None),
        Label::new("Name").serialize(0, 6, None),
        png_transmit_sequence(id, b"png"),
        place_image_sequence(id, 2, 1),
        image_row(id, 0, 2),
    ];

    let key = Event::Key(KeyWithModifier::new(BareKey::Enter));
    let click = Event::Mouse(Mouse::LeftClick(0, 2));
    let mut input = TextInput::new(take_columns(&line, cols));
    let _ = viewport("> ", &line, 2, cols);
    let _ = viewport_window("> ", &line, 2, cols);
    let _ = column_to_cursor("> ", &line, 2, cols, 2);
    let _: InputAction = input_event(&mut input, &click, "> ", Rect::new(0, 0, cols, 1));
    let name: FieldId = "name".into();
    let mut form = Form::new()
        .field(&name, "Name", input)
        .checkbox("active", "Active", Checkbox::new(true))
        .radio("mode", "Mode", RadioGroup::new(["One", "Two"]))
        .select("color", "Color", Select::new(["Blue", "Red"]))
        .combo("model", "Model", Combo::new(["A", "B"]))
        .button("save", save);
    let _: Option<&Field> = form.field_by_id(&name);
    let _: FormEvent = form_event(&mut form, &key);
    let _: RenderBuffer = form.render_buffer_in_viewport(0, 0, 40, 6);
    let mut editor = Editor(Dialog::new(title, form));
    let _: FormEvent = dialog_event(&mut editor.0, &click);
}
