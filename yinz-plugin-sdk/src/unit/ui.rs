use super::*;
use crate::{
    json,
    lifecycle::{actor, load},
    testing::{parent, Harness},
    types::data::{BareKey, EventType, KeyWithModifier},
    v1::{self, Finished, Operation, Port, Value},
    Actor, Capabilities, Plugin,
};
use std::collections::BTreeMap;
use yinz_tile::ui_components as tile;

const RENDER: Capabilities = Capabilities {
    render: true,
    ..Capabilities::NONE
};

fn key(key: BareKey) -> Event {
    Event::Key(KeyWithModifier::new(key))
}

fn check_turn(done: &Finished, value: Value, redraw: bool, diagnostic: &str) {
    assert_eq!(done.value, Ok(value));
    assert_eq!(done.render_requested, redraw);
    assert_eq!(done.output, Port::Text(String::new()));
    assert_eq!(done.diagnostics, Port::Text(diagnostic.into()));
}

fn render(test: &mut Harness<impl Plugin>, client: Actor, rows: usize, columns: usize) -> Finished {
    test.call(
        Some(client),
        Operation::Render(v1::Render { rows, columns }),
    )
    .unwrap()
}

fn retire(test: &mut Harness<impl Plugin>, client: Actor) {
    let count = test.commands().len();
    let done = test
        .call(None, Operation::RetireClient(v1::Retire { client }))
        .unwrap();
    check_turn(&done, Value::Unit, false, "");
    assert_eq!(test.commands().len(), count);
}

// Pure components leave the cursor alone.
struct Components<F>(F);
impl<F: Fn(usize, usize) -> String> Plugin for Components<F> {
    const CAPABILITIES: Capabilities = RENDER;
    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        finish_frame(
            host,
            RenderBuffer {
                output: (self.0)(rows, columns),
                ..RenderBuffer::default()
            },
        )
        .unwrap()
    }
}

fn components(draw: impl Fn(usize, usize) -> String, expected: &str) {
    let mut test = Harness::start(Components(draw), parent()).unwrap();
    let done = render(&mut test, actor(1), 6, 14);
    check_turn(&done, Value::Frame(expected.into()), false, "");
    assert!(test.commands().is_empty());
    test.verify().unwrap();
}

#[test]
fn sdk_ui_widgets_table_and_styled_text_match_steel_and_tile() {
    let table = tile::Table::new()
        .add_row(vec!["a", "b"])
        .add_row(vec!["c", "d"]);
    let expected = include!("../../../yinz-tile/src/ui_components/unit/table_frame.in");
    assert_eq!(
        tile::serialize_table_with_coordinates(&table, 1, 2, Some(10), Some(4)),
        expected
    );
    components(
        |_, _| {
            let table = Table::new().add_row(vec!["a", "b"]).add_row(vec!["c", "d"]);
            serialize_table_with_coordinates(&table, 1, 2, Some(10), Some(4))
        },
        expected,
    );

    let direct = tile::Text::new("日ab")
        .selected()
        .opaque()
        .disabled()
        .color_indices(0, vec![0])
        .color_indices(1, vec![1]);
    let expected = tile::serialize_text_with_coordinates(&direct, 2, 3, Some(12), Some(1));
    components(
        |_, _| {
            let text = Text::new("日ab")
                .selected()
                .opaque()
                .disabled()
                .color_indices(0, vec![0])
                .color_indices(1, vec![1]);
            serialize_text_with_coordinates(&text, 2, 3, Some(12), Some(1))
        },
        &expected,
    );
}

#[test]
fn sdk_ui_list_helpers_rank_highlight_and_window() {
    let names = ["zebra.txt", "alpha.rs", "日本語.txt"].map(str::to_owned);
    let found: Vec<Match> = fuzzy_filter(&names, "本t");
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].index, &found[0].indices[..]), (2, &[1, 4][..]));
    assert_eq!(fuzzy_filter(&names, "").len(), names.len());
    assert_eq!(list_window(100, 5, Some(50)), (48, Some(50), 53));
    assert_eq!(list_window(2, 5, None), (0, None, 2));
}

#[test]
fn sdk_ui_widgets_compose_strings() {
    let direct = tile::Text::new("a");
    let expected = [
        tile::serialize_text(&direct),
        tile::serialize_table(&tile::Table::new().add_row(vec!["a"])),
        tile::serialize_ribbon(&direct),
        tile::serialize_ribbon_line_with_coordinates([&direct, &direct], 0, 1, None, None),
        tile::serialize_nested_list_with_coordinates(
            [tile::NestedListItem::new("b").indent(1)],
            0,
            2,
            None,
            None,
        ),
        tile::forms::Button::new("Go").serialize(0, 3, None),
        tile::forms::Label::new("Label").serialize(0, 4, None),
    ]
    .concat();
    components(
        |_, _| {
            let a = Text::new("a");
            [
                serialize_text(&a),
                serialize_table(&Table::new().add_row(vec!["a"])),
                serialize_ribbon(&a),
                serialize_ribbon_line_with_coordinates([&a, &a], 0, 1, None, None),
                serialize_nested_list_with_coordinates(
                    [NestedListItem::new("b").indent(1)],
                    0,
                    2,
                    None,
                    None,
                ),
                Button::new("Go").serialize(0, 3, None),
                Label::new("Label").serialize(0, 4, None),
            ]
            .concat()
        },
        &expected,
    );
}

#[test]
fn sdk_ui_widgets_images_follow_attachments() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    struct Images(Vec<Actor>);
    impl Plugin for Images {
        const CAPABILITIES: Capabilities = RENDER;
        fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
            let mut frame = String::new();
            if !self.0.contains(host.actor()) {
                self.0.push(host.actor().clone());
                frame += &png_transmit_sequence(7, PNG);
                frame += &place_image_sequence(7, columns, rows);
            }
            for row in 0..rows {
                frame += &format!("\x1b[{};1H{}", row + 1, image_row(7, row, columns));
            }
            frame
        }
        fn retire_client(&mut self, client: Actor) {
            self.0.retain(|a| a != &client);
        }
    }

    let rows = format!(
        "\x1b[1;1H{}\x1b[2;1H{}",
        tile::image_row(7, 0, 3),
        tile::image_row(7, 1, 3)
    );
    let full = tile::png_transmit_sequence(7, PNG) + &tile::place_image_sequence(7, 3, 2) + &rows;
    let mut test = Harness::start(Images(vec![]), parent()).unwrap();
    for (client, expected) in [(1, &full), (1, &rows), (2, &full)] {
        check_turn(
            &render(&mut test, actor(client), 2, 3),
            Value::Frame(expected.clone()),
            false,
            "",
        );
    }
    retire(&mut test, actor(1));
    assert_eq!(test.plugin().0, [actor(2)]);
    check_turn(
        &render(&mut test, actor(2), 2, 3),
        Value::Frame(rows),
        false,
        "",
    );
    check_turn(
        &render(&mut test, actor(3), 2, 3),
        Value::Frame(full),
        false,
        "",
    );
    assert!(test.commands().is_empty());
    test.verify().unwrap();
}

#[cfg(feature = "markdown")]
#[test]
fn sdk_markdown_styled_unicode_lines() {
    use yinz_tile_markdown as md;
    let source = "**日** and more words\n\nNext";
    let direct = md::render(source, 14, md::Options::compact());
    assert!(direct[0].styles[0].bold);
    let expected: String = direct
        .iter()
        .enumerate()
        .map(|(y, line)| {
            let text = md::style_text(&line.text, &line.styles, false);
            tile::serialize_text_with_coordinates(&text, 0, y, Some(14), Some(1))
        })
        .collect();
    components(
        |rows, columns| {
            let blocks = markdown::parse(source);
            let lines = markdown::wrap(&blocks, columns, markdown::Options::compact());
            assert_eq!(
                lines,
                markdown::render(source, columns, markdown::Options::compact())
            );
            lines
                .iter()
                .take(rows)
                .enumerate()
                .map(|(y, line)| {
                    let text = markdown::style_text(&line.text, &line.styles, false);
                    serialize_text_with_coordinates(&text, 0, y, Some(columns), Some(1))
                })
                .collect()
        },
        &expected,
    );
}

// Intentionally share a draft between attachments. Cursor authority still
// belongs to the current render, even if another attachment edited it.
struct Editor {
    form: Form,
    saved_mode: Option<Field>,
    origin: (usize, usize),
    action: FormEvent,
    hovered: bool,
    saves: usize,
    error: Option<Error>,
}

fn subscription() -> PluginCommand {
    PluginCommand::Subscribe([EventType::Key, EventType::Mouse].into())
}

impl Plugin for Editor {
    const CAPABILITIES: Capabilities = RENDER;

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        assert!(matches!(
            host.command(subscription()),
            Ok(TypedReply::Unit(()))
        ));
    }

    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        if let Event::CustomMessage(name, _) = &event
            && name == "restore-mode"
        {
            let saved = self.saved_mode.take().unwrap();
            if let Some(select) = saved.select() {
                *self.form.select_by_id_mut("mode").unwrap() = select.clone();
            } else {
                *self.form.combo_by_id_mut("mode").unwrap() = saved.combo().unwrap().clone();
            }
            return true;
        }
        if let Event::CustomMessage(name, payload) = &event
            && matches!(
                name.as_str(),
                "refresh-mode" | "replace-mode" | "refresh-and-save"
            )
        {
            let options: Vec<_> = payload.lines().map(String::from).collect();
            if let Some(select) = self.form.select_by_id_mut("mode") {
                if name == "replace-mode" {
                    *select = Select::new(options);
                    select.open();
                } else {
                    select.set_options(options);
                }
            } else {
                let combo = self.form.combo_by_id_mut("mode").unwrap();
                if name == "replace-mode" {
                    *combo = Combo::new(options);
                    combo.open();
                } else {
                    combo.set_suggestions(options);
                }
            }
            if name == "refresh-and-save" {
                self.saved_mode = self.form.field_by_id("mode").cloned();
            }
            return true;
        }
        self.action = form_event(&mut self.form, &event);
        self.hovered = self
            .form
            .button_by_id_mut("save")
            .is_some_and(|b| b.is_hovered());
        if self.action == FormEvent::ButtonPressed("save".into()) {
            self.saves += 1;
        }
        self.action.should_render()
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let (x, y) = self.origin;
        let buffer = self.form.render_buffer_in_viewport(
            x,
            y,
            columns.saturating_sub(x),
            rows.saturating_sub(y),
        );
        self.error = None;
        finish_frame(host, buffer).unwrap_or_else(|error| {
            host.log(&error.to_string());
            self.error = Some(error);
            "cursor unavailable".into()
        })
    }
}

fn editor(form: Form, origin: (usize, usize)) -> Harness<Editor> {
    let plugin = Editor {
        form,
        saved_mode: None,
        origin,
        action: FormEvent::Ignored,
        hovered: false,
        saves: 0,
        error: None,
    };
    let mut test = Harness::start(plugin, parent()).unwrap();
    test.expect(subscription(), TypedReply::Unit(())).unwrap();
    let loaded = test.call(Some(actor(1)), load(false)).unwrap();
    check_turn(&loaded, Value::Unit, false, "");
    assert!(loaded.loaded);
    test.verify().unwrap();
    test
}

fn update(test: &mut Harness<Editor>, event: Event, expected: FormEvent) {
    let count = test.commands().len();
    let done = test.update(actor(1), event).unwrap();
    check_turn(&done, Value::Unit, expected != FormEvent::Ignored, "");
    assert_eq!(test.commands().len(), count);
    assert_eq!(test.plugin().action, expected);
}

fn cursor_turn(
    test: &mut Harness<Editor>,
    client: Actor,
    size: (usize, usize),
    position: Option<(usize, usize)>,
) -> Finished {
    let count = test.commands().len();
    let done = render(test, client.clone(), size.0, size.1);
    assert_eq!(test.commands().len(), count + 1);
    let record = &test.commands()[count];
    assert_eq!(record.generation, parent().plugin.generation);
    assert_eq!(record.call.actor, Some(Some(client)));
    assert_eq!(record.decoded, Some(PluginCommand::ShowCursor(position)));
    assert_eq!(record.call.command, json!({"ShowCursor": position}));
    assert_eq!(done.exchange_id, record.call.exchange_id + 1);
    done
}

fn frame(
    test: &mut Harness<Editor>,
    client: Actor,
    size: (usize, usize),
    position: Option<(usize, usize)>,
    expected: &str,
) {
    test.expect(PluginCommand::ShowCursor(position), TypedReply::Unit(()))
        .unwrap();
    let done = cursor_turn(test, client, size, position);
    check_turn(&done, Value::Frame(expected.into()), false, "");
    assert!(test.plugin().error.is_none());
    test.verify().unwrap();
}

fn name() -> Form {
    Form::new().field("name", "Name", TextInput::new("日".into()))
}

const EDITING: &str = "\x1bPytext;2/3/20/;x6$$0,1,2,3,4,5$78,97,109,101,58,32,230,151,165\x1b\\";

#[test]
fn sdk_ui_cursor_form_bytes_and_render_actor() {
    let mut test = editor(name(), (2, 3));
    let mut direct =
        tile::forms::Form::new().field("name", "Name", tile::forms::TextInput::new("日".into()));
    let inactive = direct.render_buffer_in_viewport(2, 3, 20, 1);
    assert_eq!(test.plugin().form.focused_id(), Some("name"));
    assert!(!test.plugin().form.is_editing());
    frame(&mut test, actor(2), (4, 22), None, &inactive.output);

    update(&mut test, key(BareKey::Enter), FormEvent::FocusMoved);
    assert!(test.plugin().form.is_editing());
    direct.handle_key(KeyWithModifier::new(BareKey::Enter));
    let editing = direct.render_buffer_in_viewport(2, 3, 20, 1);
    assert_eq!(editing.output, EDITING);
    assert_eq!(editing.cursor, Some(Some((10, 3))));
    frame(&mut test, actor(2), (4, 22), Some((10, 3)), EDITING);

    update(&mut test, key(BareKey::Esc), FormEvent::FocusMoved);
    frame(&mut test, actor(2), (4, 22), None, &inactive.output);
    update(&mut test, key(BareKey::Enter), FormEvent::FocusMoved);
    retire(&mut test, actor(1));
    frame(&mut test, actor(2), (4, 22), Some((10, 3)), EDITING);
    frame(&mut test, actor(2), (0, 0), None, "");
}

#[test]
fn sdk_ui_cursor_default_buffer_preserves_cursor() {
    components(|_, _| String::new(), "");
}

#[test]
fn sdk_ui_cursor_rejection_and_malformed_success_are_not_retried() {
    let mut test = editor(name(), (2, 3));
    update(&mut test, key(BareKey::Enter), FormEvent::FocusMoved);
    for reply in [Err("denied".to_owned()), Ok(json!(false))] {
        let rejected = reply.is_err();
        test.expect_raw(json!({"ShowCursor":[10,3]}), reply);
        let done = cursor_turn(&mut test, actor(2), (4, 22), Some((10, 3)));
        let error = test.plugin().error.as_ref().unwrap();
        if rejected {
            assert!(matches!(error, Error::Host(reason) if reason == "denied"));
        } else {
            assert!(matches!(error, Error::Reply(reason) if reason.starts_with("expected Unit:")));
        }
        check_turn(
            &done,
            Value::Frame("cursor unavailable".into()),
            false,
            &format!("{error}\n"),
        );
        test.verify().unwrap();
        frame(&mut test, actor(2), (4, 22), Some((10, 3)), EDITING);
    }
}

#[test]
fn sdk_ui_input_draft_traversal_selection_and_cancel() {
    use FormEvent::*;
    let form = name()
        .radio("mode", "Mode", RadioGroup::new(["One", "Two"]))
        .button("save", Button::new("Save"));
    let mut test = editor(form, (0, 0));
    update(&mut test, key(BareKey::Enter), FocusMoved);
    update(
        &mut test,
        key(BareKey::Char('a')),
        FieldChanged("name".into()),
    );
    assert_eq!(test.plugin().form.text("name"), "日a");
    assert!(test.plugin().form.is_editing());
    let draft = tile::Text::new("Name: 日a")
        .color_range(2, 0..6)
        .color_range(0, 6..)
        .selected();
    let expected = tile::serialize_text_with_coordinates(&draft, 0, 0, Some(20), None);
    frame(&mut test, actor(1), (1, 20), Some((9, 0)), &expected);
    update(
        &mut test,
        Event::Key(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
        FieldChanged("name".into()),
    );
    assert_eq!(test.plugin().form.text("name"), "");
    update(
        &mut test,
        key(BareKey::Char('b')),
        FieldChanged("name".into()),
    );
    update(&mut test, key(BareKey::Tab), FocusMoved);
    assert!(!test.plugin().form.is_editing());
    assert_eq!(test.plugin().form.focused_id(), Some("mode"));
    update(&mut test, key(BareKey::Enter), FocusMoved);
    update(&mut test, key(BareKey::Right), FieldChanged("mode".into()));
    update(&mut test, Event::InputReceived, Ignored);
    let form = &test.plugin().form;
    assert_eq!(form.focused_id(), Some("mode"));
    assert!(form.is_radio_active());
    assert_eq!(form.radio_by_id("mode").unwrap().selected_index(), Some(1));
    assert_eq!(form.text("name"), "b");
    update(
        &mut test,
        Event::Key(KeyWithModifier::new(BareKey::Tab).with_shift_modifier()),
        FocusMoved,
    );
    assert_eq!(test.plugin().form.focused_id(), Some("name"));
    assert!(!test.plugin().form.is_radio_active());
    update(&mut test, key(BareKey::Esc), Cancel);
    assert_eq!(test.plugin().form.text("mode"), "Two");
    assert_eq!(test.plugin().form.text("name"), "b");
    test.verify().unwrap();
}

#[test]
fn sdk_ui_input_checkbox_release_and_resize() {
    use FormEvent::*;
    let mut test = editor(
        name().checkbox("active", "Active", Checkbox::new(false)),
        (0, 0),
    );
    let mut direct = tile::forms::Form::new()
        .field("name", "Name", tile::forms::TextInput::new("日".into()))
        .checkbox("active", "Active", tile::forms::Checkbox::new(false));
    let mut draw = |test: &mut Harness<Editor>, focus: &str, checked| {
        direct
            .checkbox_by_id_mut("active")
            .unwrap()
            .set_checked(checked);
        assert!(direct.focus_on(focus));
        let expected = direct.render_buffer_in_viewport(0, 0, 40, 2);
        frame(test, actor(1), (2, 40), None, &expected.output);
    };
    draw(&mut test, "name", false);
    for miss in [Mouse::LeftClick(-1, 2), Mouse::LeftClick(1, 40)] {
        update(&mut test, Event::Mouse(miss), Ignored);
        assert_eq!(test.plugin().form.focused_id(), Some("name"));
    }
    let press = Event::Mouse(Mouse::LeftClick(1, 9));
    let release = Event::Mouse(Mouse::Release(1, 9));
    update(&mut test, press.clone(), FocusMoved);
    assert_eq!(test.plugin().form.focused_id(), Some("active"));
    assert!(!test.plugin().form.checked("active"));
    draw(&mut test, "active", false);
    update(&mut test, release.clone(), FieldChanged("active".into()));
    assert!(test.plugin().form.checked("active"));
    draw(&mut test, "active", true);
    update(&mut test, release.clone(), Ignored);
    update(&mut test, press.clone(), FocusMoved);
    frame(&mut test, actor(1), (0, 0), None, "");
    update(&mut test, release, Ignored);
    update(&mut test, press, Ignored);
    assert!(test.plugin().form.checked("active"));
    test.verify().unwrap();
}

fn save_editor() -> Harness<Editor> {
    editor(
        name().button("save", Button::new("Save").hover_label("SAVE")),
        (0, 0),
    )
}

// Serialize the expected components without driving a second Form through
// the same sequence of gestures.
fn save_frame(test: &mut Harness<Editor>, focused: bool, hovered: bool) -> String {
    let mut label = tile::Text::new("Name: 日").color_range(2, 0..6);
    let mut button = tile::Text::new(if hovered { "SAVE" } else { "Save" });
    if focused {
        button = button.selected();
    } else {
        label = label.selected().dim_range(6..);
    }
    let expected = tile::serialize_text_with_coordinates(&label, 0, 0, Some(40), None)
        + &tile::serialize_ribbon_with_coordinates(&button, 0, 1, None, None);
    frame(test, actor(1), (2, 40), None, &expected);
    expected
}

#[test]
fn sdk_ui_input_hold_off_and_back() {
    use FormEvent::*;
    let mut test = save_editor();
    save_frame(&mut test, false, false);
    update(&mut test, Event::Mouse(Mouse::Hover(1, 2)), FocusMoved);
    assert!(test.plugin().hovered);
    save_frame(&mut test, false, true);
    let mut drag = |mouse, hovered| {
        update(&mut test, Event::Mouse(mouse), FocusMoved);
        assert_eq!(test.plugin().form.focused_id(), Some("save"));
        assert_eq!(test.plugin().hovered, hovered);
        assert_eq!(test.plugin().saves, 0);
        save_frame(&mut test, true, hovered)
    };
    let pressed = drag(Mouse::LeftClick(1, 2), true);
    let off = drag(Mouse::Hold(1, 30), false);
    let back = drag(Mouse::Hold(1, 2), true);
    assert_ne!(pressed, off);
    assert_eq!(pressed, back);
    let release = Event::Mouse(Mouse::Release(1, 2));
    update(&mut test, release.clone(), ButtonPressed("save".into()));
    assert_eq!(test.plugin().saves, 1);
    save_frame(&mut test, true, true);
    update(&mut test, release, Ignored);
    assert_eq!(test.plugin().saves, 1);
    test.verify().unwrap();
}

#[test]
fn sdk_ui_input_buttonless_hover_cancels_press() {
    use FormEvent::*;
    let mut test = save_editor();
    save_frame(&mut test, false, false);
    update(&mut test, Event::Mouse(Mouse::LeftClick(1, 2)), FocusMoved);
    save_frame(&mut test, true, false);
    update(
        &mut test,
        Event::Mouse(Mouse::Hover(0, u16::MAX.into())),
        Ignored,
    );
    update(&mut test, Event::Mouse(Mouse::Release(1, 2)), Ignored);
    assert_eq!(test.plugin().saves, 0);
    test.verify().unwrap();
}

fn dropdown_frame(
    test: &mut Harness<Editor>,
    prompt: Text,
    visible: &[&str],
    highlighted: Option<usize>,
    cursor: Option<(usize, usize)>,
) {
    let prompt = prompt.color_range(2, 0..6).selected();
    let mut expected = serialize_text_with_coordinates(&prompt, 0, 0, Some(40), None);
    for (i, option) in visible.iter().enumerate() {
        let mut row = Text::new(format!("{option:<40}"));
        if Some(i) == highlighted {
            row = row.selected();
        }
        expected += &serialize_text_with_coordinates(&row, 0, i + 1, Some(40), None);
    }
    frame(test, actor(1), (4, 40), cursor, &expected);
}

#[test]
fn sdk_ui_input_clipped_dropdown_keeps_hovered_row_for_click_and_enter() {
    use FormEvent::*;
    let options = ["One", "Two", "Three", "Four", "Five"];
    let draw = |test: &mut Harness<Editor>, highlighted| {
        dropdown_frame(
            test,
            Text::new("Mode: "),
            &options[..3],
            Some(highlighted),
            Some((6, 0)),
        );
    };
    for click in [true, false] {
        let form = Form::new().select("mode", "Mode", Select::new(options));
        let mut test = editor(form, (0, 0));
        update(&mut test, key(BareKey::Enter), FocusMoved);
        draw(&mut test, 0);
        update(&mut test, Event::Mouse(Mouse::Hover(3, 2)), FocusMoved);
        draw(&mut test, 2);
        let commit = if click {
            update(&mut test, Event::Mouse(Mouse::LeftClick(3, 2)), FocusMoved);
            draw(&mut test, 2);
            Event::Mouse(Mouse::Release(3, 2))
        } else {
            key(BareKey::Enter)
        };
        update(&mut test, commit, FieldChanged("mode".into()));
        assert_eq!(test.plugin().form.text("mode"), "Three");
        test.verify().unwrap();
    }
}

fn mode_dropdown<const N: usize>(
    combo: bool,
    options: [&str; N],
) -> (Form, Text, Option<usize>, &'static str) {
    if combo {
        (
            Form::new().combo("mode", "Mode", Combo::new(options)),
            Text::new("Mode:  ▾").color_range(0, 6..),
            None,
            "",
        )
    } else {
        (
            Form::new().select("mode", "Mode", Select::new(options)),
            Text::new("Mode: "),
            Some(0),
            "One",
        )
    }
}

#[test]
fn sdk_ui_input_wheel_browses_clipped_dropdowns_before_click_or_escape() {
    use FormEvent::*;
    let options = ["One", "Two", "Three", "Four", "Five"];
    for combo in [false, true] {
        let (form, prompt, initial, value) = mode_dropdown(combo, options);
        for cancel in [false, true] {
            let mut test = editor(form.clone(), (0, 0));
            update(&mut test, key(BareKey::Enter), FocusMoved);
            let cursor = Some((6, 0));
            dropdown_frame(&mut test, prompt.clone(), &options[..3], initial, cursor);

            // The host sends a position and a line count before each batch redraw.
            for action in [FocusMoved, Ignored] {
                update(&mut test, Event::Mouse(Mouse::Hover(3, 2)), action.clone());
                update(&mut test, Event::Mouse(Mouse::ScrollDown(3)), action);
                assert_eq!(test.plugin().form.text("mode"), value);
                dropdown_frame(&mut test, prompt.clone(), &options[2..], Some(2), cursor);
            }
            if cancel {
                update(&mut test, key(BareKey::Esc), FocusMoved);
                assert_eq!(test.plugin().form.text("mode"), value);
                assert_eq!(test.plugin().form.is_editing(), combo);
                let (closed, caret) = if combo {
                    (prompt.clone(), cursor)
                } else {
                    (Text::new("Mode: One ▾"), None)
                };
                dropdown_frame(&mut test, closed, &[], None, caret);
            } else {
                update(&mut test, Event::Mouse(Mouse::LeftClick(3, 2)), FocusMoved);
                dropdown_frame(&mut test, prompt.clone(), &options[2..], Some(2), cursor);
                update(
                    &mut test,
                    Event::Mouse(Mouse::Release(3, 2)),
                    FieldChanged("mode".into()),
                );
                assert_eq!(test.plugin().form.text("mode"), "Five");
                let mut closed = Text::new("Mode: Five ▾");
                if combo {
                    closed = closed.dim_range(6..);
                }
                dropdown_frame(&mut test, closed, &[], None, None);
            }
            assert!(test.plugin().form.overlay_rect().is_none());
        }
    }
}

fn stale_dropdown_click(
    combo: bool,
    message: &str,
    refresh_first: bool,
    redraw: bool,
) -> Harness<Editor> {
    use FormEvent::*;
    let options = ["One", "Two"];
    let (form, prompt, initial, value) = mode_dropdown(combo, options);
    let mut test = editor(form, (0, 0));
    update(&mut test, key(BareKey::Enter), FocusMoved);
    let cursor = Some((6, 0));
    dropdown_frame(&mut test, prompt.clone(), &options, initial, cursor);
    let press = Event::Mouse(Mouse::LeftClick(2, 2));
    if !refresh_first {
        update(&mut test, press.clone(), FocusMoved);
    }
    let refresh = Event::CustomMessage(message.into(), "One\nOther\nTwo".into());
    check_turn(
        &test.update(actor(1), refresh).unwrap(),
        Value::Unit,
        true,
        "",
    );
    if refresh_first {
        update(&mut test, press, Ignored);
    }
    let draw = |test: &mut Harness<Editor>| {
        dropdown_frame(
            test,
            prompt.clone(),
            &["One", "Other", "Two"],
            initial,
            cursor,
        );
    };
    if redraw {
        draw(&mut test);
    }
    update(&mut test, Event::Mouse(Mouse::Release(2, 2)), Ignored);
    assert_eq!(test.plugin().form.text("mode"), value);
    assert_eq!(test.plugin().form.is_editing(), combo);
    draw(&mut test);
    test
}

#[test]
fn sdk_ui_input_dropdown_refresh_requires_a_visible_choice_before_enter() {
    use FormEvent::*;
    for combo in [false, true] {
        let options = ["One", "Two"];
        let (form, prompt, initial, value) = mode_dropdown(combo, options);
        let cursor = Some((6, 0));
        for refreshed in [
            vec!["One", "Other", "Two"],
            vec!["One", "Other"],
            vec!["One"],
        ] {
            for before_draw in [Some(BareKey::Enter), Some(BareKey::Esc), None] {
                let mut test = editor(form.clone(), (0, 0));
                update(&mut test, key(BareKey::Enter), FocusMoved);
                dropdown_frame(&mut test, prompt.clone(), &options, initial, cursor);
                if combo {
                    update(&mut test, key(BareKey::Down), FocusMoved);
                    dropdown_frame(&mut test, prompt.clone(), &options, Some(0), cursor);
                }
                update(&mut test, key(BareKey::Down), FocusMoved);
                dropdown_frame(&mut test, prompt.clone(), &options, Some(1), cursor);
                let refresh = Event::CustomMessage("refresh-mode".into(), refreshed.join("\n"));
                check_turn(
                    &test.update(actor(1), refresh).unwrap(),
                    Value::Unit,
                    true,
                    "",
                );
                if let Some(bare) = before_draw {
                    // Both updates can arrive before the host draws the new list.
                    update(&mut test, key(bare), FocusMoved);
                    assert_eq!(test.plugin().form.text("mode"), value);
                    assert_eq!(test.plugin().form.is_editing(), combo);
                    if bare == BareKey::Esc {
                        assert!(!has_open_dropdown(&test.plugin().form));
                        test.verify().unwrap();
                        continue;
                    }
                }
                // Removing the final row clamps the highlight to the remaining One.
                let index = if refreshed.len() == 1 { 0 } else { 1 };
                dropdown_frame(&mut test, prompt.clone(), &refreshed, Some(index), cursor);
                let action = if refreshed[index] == value {
                    FocusMoved
                } else {
                    FieldChanged("mode".into())
                };
                update(&mut test, key(BareKey::Enter), action);
                assert_eq!(test.plugin().form.text("mode"), refreshed[index]);
                assert!(!has_open_dropdown(&test.plugin().form));
                assert!(!test.plugin().form.is_editing());
                test.verify().unwrap();
            }
        }
    }
}

#[test]
fn sdk_ui_input_combo_reopened_before_redraw_checks_the_visible_suggestions() {
    use FormEvent::*;
    let options = ["One", "Two"];
    let (form, prompt, _, _) = mode_dropdown(true, options);
    let cursor = Some((6, 0));
    let refreshed = ["Other", "Two"];
    for (dismiss, message, choices) in [
        (
            Event::CustomMessage("refresh-mode".into(), String::new()),
            "refresh-mode",
            refreshed,
        ),
        (key(BareKey::Esc), "replace-mode", refreshed),
        (key(BareKey::Esc), "refresh-mode", options),
    ] {
        let mut test = editor(form.clone(), (0, 0));
        update(&mut test, key(BareKey::Enter), FocusMoved);
        dropdown_frame(&mut test, prompt.clone(), &options, None, cursor);

        // The host can deliver the whole batch before drawing any requested frame.
        check_turn(
            &test.update(actor(1), dismiss).unwrap(),
            Value::Unit,
            true,
            "",
        );
        assert!(!has_open_dropdown(&test.plugin().form));
        assert!(test.plugin().form.is_editing());
        let refresh = Event::CustomMessage(message.into(), choices.join("\n"));
        check_turn(
            &test.update(actor(1), refresh).unwrap(),
            Value::Unit,
            true,
            "",
        );
        update(&mut test, key(BareKey::Down), FocusMoved);
        if choices != options {
            update(&mut test, key(BareKey::Enter), FocusMoved);
            assert_eq!(test.plugin().form.text("mode"), "");
            assert!(has_open_dropdown(&test.plugin().form));
            assert!(test.plugin().form.is_editing());
            dropdown_frame(&mut test, prompt.clone(), &choices, Some(0), cursor);
        }
        update(&mut test, key(BareKey::Enter), FieldChanged("mode".into()));
        assert_eq!(test.plugin().form.text("mode"), choices[0]);
        assert!(!has_open_dropdown(&test.plugin().form));
        assert!(!test.plugin().form.is_editing());
        let closed = Text::new(format!("Mode: {} ▾", choices[0])).dim_range(6..);
        dropdown_frame(&mut test, closed, &[], None, None);
    }
}

fn preopened_mode(combo: bool) -> Form {
    let options = ["One", "Two"];
    if combo {
        let mut widget = Combo::new(options);
        widget.open();
        widget.handle_key(KeyWithModifier::new(BareKey::Up));
        Form::new().combo("mode", "Mode", widget)
    } else {
        let mut widget = Select::new(options);
        widget.open();
        Form::new().select("mode", "Mode", widget)
    }
}

#[test]
fn sdk_ui_input_preopened_dropdown_waits_for_visible_refresh_after_resize() {
    use FormEvent::*;
    for (combo, show_choices_first) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let (prompt, index, refreshed) = if combo {
            (
                Text::new("Mode:  ▾").dim_range(6..),
                1,
                ["One", "Other", "Two"],
            )
        } else {
            (Text::new("Mode: "), 0, ["Other", "One", "Two"])
        };
        let form = preopened_mode(combo);
        let value = form.text("mode").to_owned();
        // Opening the widget directly does not put the Combo into edit mode.
        let cursor = (!combo).then_some((6, 0));
        let mut test = editor(form, (0, 0));
        if show_choices_first {
            dropdown_frame(
                &mut test,
                prompt.clone(),
                &["One", "Two"],
                Some(index),
                cursor,
            );
        }
        let row = serialize_text_with_coordinates(
            &prompt.clone().color_range(2, 0..6).selected(),
            0,
            0,
            Some(40),
            None,
        );
        frame(&mut test, actor(1), (1, 40), cursor, &row);
        assert!(test.plugin().form.overlay_rect().is_none());
        let refresh = Event::CustomMessage("refresh-mode".into(), refreshed.join("\n"));
        check_turn(
            &test.update(actor(1), refresh).unwrap(),
            Value::Unit,
            true,
            "",
        );
        // Enter is the first event forwarded to the form, before the batch redraw.
        update(&mut test, key(BareKey::Enter), FocusMoved);
        assert_eq!(test.plugin().form.text("mode"), value);
        assert!(has_open_dropdown(&test.plugin().form));
        frame(&mut test, actor(1), (1, 40), cursor, &row);
        update(&mut test, key(BareKey::Enter), FocusMoved);
        assert_eq!(test.plugin().form.text("mode"), value);
        dropdown_frame(&mut test, prompt, &refreshed, Some(index), cursor);
        update(&mut test, key(BareKey::Enter), FieldChanged("mode".into()));
        assert_eq!(test.plugin().form.text("mode"), "Other");
        assert!(!has_open_dropdown(&test.plugin().form));
        test.verify().unwrap();
    }
}

#[test]
fn sdk_ui_input_preopened_dialog_can_cancel_a_refresh_while_clipped() {
    use FormEvent::*;
    for (combo, show_choices_first) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut dialog = Dialog::new(Text::new("Edit"), preopened_mode(combo));
        let value = dialog.form().text("mode").to_owned();
        if show_choices_first {
            dialog.render_buffer(Rect::new(0, 0, 40, 5));
            assert!(dialog.form().overlay_rect().is_some());
        }
        dialog.render_buffer(Rect::new(0, 0, 40, 2));
        assert!(dialog.form().overlay_rect().is_none());
        let choices = vec!["Two".into(), "One".into()];
        if combo {
            dialog
                .form_mut()
                .combo_by_id_mut("mode")
                .unwrap()
                .set_suggestions(choices);
        } else {
            dialog
                .form_mut()
                .select_by_id_mut("mode")
                .unwrap()
                .set_options(choices);
        }
        assert_eq!(dialog_event(&mut dialog, &key(BareKey::Enter)), FocusMoved);
        assert!(has_open_dropdown(dialog.form()));
        assert_eq!(dialog_event(&mut dialog, &key(BareKey::Esc)), FocusMoved);
        assert!(!has_open_dropdown(dialog.form()));
        assert_eq!(dialog.form().text("mode"), value);
    }
}

#[test]
fn sdk_ui_input_dropdown_unchanged_options_allow_batched_navigation_and_enter() {
    use FormEvent::*;
    for combo in [false, true] {
        let options = ["One", "Two"];
        let (form, prompt, initial, _) = mode_dropdown(combo, options);
        for draw in [false, true] {
            let mut test = editor(form.clone(), (0, 0));
            update(&mut test, key(BareKey::Enter), FocusMoved);
            if draw {
                dropdown_frame(&mut test, prompt.clone(), &options, initial, Some((6, 0)));
            }
            if combo {
                update(&mut test, key(BareKey::Down), FocusMoved);
            }
            update(&mut test, key(BareKey::Down), FocusMoved);
            let refresh = Event::CustomMessage("refresh-mode".into(), options.join("\n"));
            check_turn(
                &test.update(actor(1), refresh).unwrap(),
                Value::Unit,
                true,
                "",
            );
            update(&mut test, key(BareKey::Enter), FieldChanged("mode".into()));
            assert_eq!(test.plugin().form.text("mode"), "Two");
            test.verify().unwrap();
        }
    }
}

#[test]
fn sdk_ui_input_dropdown_refresh_rejects_stale_clicks() {
    use FormEvent::*;
    for message in ["replace-mode", "refresh-mode"] {
        for combo in [false, true] {
            for refresh_first in [false, true] {
                for redraw in [true, false] {
                    let mut test = stale_dropdown_click(combo, message, refresh_first, redraw);
                    // The refreshed list stays open. A new gesture can choose Other.
                    update(&mut test, Event::Mouse(Mouse::LeftClick(2, 2)), FocusMoved);
                    let release = Event::Mouse(Mouse::Release(2, 2));
                    update(&mut test, release.clone(), FieldChanged("mode".into()));
                    assert_eq!(test.plugin().form.text("mode"), "Other");
                    assert!(!test.plugin().form.is_editing());
                    update(&mut test, release, Ignored);
                    test.verify().unwrap();
                }
            }
        }
    }
}

#[test]
fn sdk_ui_input_dropdown_refresh_restoring_a_pre_draw_clone_rejects_stale_hits() {
    use FormEvent::*;
    for combo in [false, true] {
        let (form, _, _, _) = mode_dropdown(combo, ["One", "Two"]);
        let mut test = editor(form, (0, 0));
        update(&mut test, key(BareKey::Enter), FocusMoved);
        let typed = if combo {
            FieldChanged("mode".into())
        } else {
            FocusMoved
        };
        update(&mut test, key(BareKey::Char('T')), typed);

        let draw = |test: &mut Harness<Editor>| {
            let prompt = if combo {
                Text::new("Mode: T ▾").color_range(0, 6..)
            } else {
                Text::new("Mode: T")
            };
            let mut row = Text::new(format!("{:<40}", "Two")).color_indices(3, vec![0]);
            if !combo {
                row = row.selected();
            }
            let expected = serialize_text_with_coordinates(
                &prompt.color_range(2, 0..6).selected(),
                0,
                0,
                Some(40),
                None,
            ) + &serialize_text_with_coordinates(&row, 0, 1, Some(40), None);
            frame(test, actor(1), (4, 40), Some((7, 0)), &expected);
        };
        draw(&mut test);
        // Two moves from index 1 to 2 without changing a single displayed byte.
        let refresh = Event::CustomMessage("refresh-and-save".into(), "One\nBlue\nTwo".into());
        check_turn(
            &test.update(actor(1), refresh).unwrap(),
            Value::Unit,
            true,
            "",
        );
        draw(&mut test);
        let restore = Event::CustomMessage("restore-mode".into(), String::new());
        check_turn(
            &test.update(actor(1), restore).unwrap(),
            Value::Unit,
            true,
            "",
        );
        let press = Event::Mouse(Mouse::LeftClick(1, 2));
        let release = Event::Mouse(Mouse::Release(1, 2));
        update(&mut test, press.clone(), Ignored);
        update(&mut test, release.clone(), Ignored);
        assert_eq!(
            test.plugin().form.text("mode"),
            if combo { "T" } else { "One" }
        );
        assert_eq!(test.plugin().form.is_editing(), combo);
        draw(&mut test);
        update(&mut test, press, FocusMoved);
        draw(&mut test);
        update(&mut test, release.clone(), FieldChanged("mode".into()));
        assert_eq!(test.plugin().form.text("mode"), "Two");
        update(&mut test, release, Ignored);
        test.verify().unwrap();
    }
}

#[test]
fn sdk_ui_input_combo_keeps_editing_after_stale_release() {
    use FormEvent::*;
    for refresh_first in [false, true] {
        for redraw in [false, true] {
            let mut test = stale_dropdown_click(true, "refresh-mode", refresh_first, redraw);
            // A rejected gesture should leave the same editor as keyboard-only input.
            let mut direct = Form::new().combo("mode", "Mode", Combo::new(["One", "Other", "Two"]));
            direct.handle_key(KeyWithModifier::new(BareKey::Enter));
            let changed = FieldChanged("mode".into());
            for (bare, action, draft, open, caret) in [
                (BareKey::Char('O'), changed.clone(), "O", true, Some(7)),
                (BareKey::Char('t'), changed, "Ot", true, Some(8)),
                (BareKey::Left, FocusMoved, "Ot", true, Some(7)),
                (BareKey::Esc, FocusMoved, "Ot", false, Some(7)),
                (BareKey::Esc, FocusMoved, "Ot", false, None),
            ] {
                direct.handle_key(KeyWithModifier::new(bare));
                update(&mut test, key(bare), action);
                let form = &test.plugin().form;
                assert_eq!(form.text("mode"), draft);
                assert_eq!(form.combo_by_id("mode").unwrap().is_open(), open);
                assert_eq!(form.is_editing(), caret.is_some());
                let expected = direct.render_buffer_in_viewport(0, 0, 40, 4);
                frame(
                    &mut test,
                    actor(1),
                    (4, 40),
                    caret.map(|x| (x, 0)),
                    &expected.output,
                );
            }
            update(&mut test, key(BareKey::Esc), Cancel);
            test.verify().unwrap();
        }
    }
}

#[test]
fn sdk_ui_input_combo_clicks_the_drawn_arrow_only() {
    use FormEvent::*;
    let mut form = Form::new().combo("base", "Base", Combo::new(["main"]).with_text("main"));
    let label = Text::new("Base: main ▾")
        .color_range(2, 0..6)
        .dim_range(6..)
        .selected();
    assert_eq!(
        form.render_buffer_in_viewport(0, 0, 40, 5).output,
        serialize_text_with_coordinates(&label, 0, 0, Some(40), None)
    );
    for (column, action, open) in [
        (11, FocusMoved, true),
        (11, FocusMoved, false),
        (39, Ignored, false),
    ] {
        let press = Event::Mouse(Mouse::LeftClick(0, column));
        assert_eq!(form_event(&mut form, &press), FocusMoved);
        assert_eq!(
            form.render_buffer_in_viewport(0, 0, 40, 5).cursor,
            Some(Some((10, 0)))
        );
        let release = Event::Mouse(Mouse::Release(0, column));
        assert_eq!(form_event(&mut form, &release), action);
        assert_eq!(form.combo_by_id("base").unwrap().is_open(), open);
        assert_eq!(
            form.render_buffer_in_viewport(0, 0, 40, 5)
                .output
                .contains("ytext;0/1/"),
            open
        );
    }
}

#[test]
fn sdk_ui_input_combo_click_maps_the_scrolled_text_window() {
    let combo = Combo::new(["main"]).with_text("abcdefghij");
    let mut form = Form::new().combo("base", "Base", combo);
    let label = Text::new("Base: ghij ▾")
        .color_range(2, 0..6)
        .dim_range(6..)
        .selected();
    assert_eq!(
        form.render_buffer_in_viewport(2, 1, 13, 5).output,
        serialize_text_with_coordinates(&label, 2, 1, Some(13), None)
    );
    let press = Event::Mouse(Mouse::LeftClick(1, 8));
    assert_eq!(form_event(&mut form, &press), FormEvent::FocusMoved);
    assert_eq!(
        form.field_by_id("base")
            .unwrap()
            .input()
            .unwrap()
            .get_cursor_position(),
        6
    );
    assert_eq!(
        form.render_buffer_in_viewport(2, 1, 13, 5).cursor,
        Some(Some((12, 1)))
    );
    let release = Event::Mouse(Mouse::Release(1, 8));
    assert_eq!(form_event(&mut form, &release), FormEvent::Ignored);
    assert_eq!(
        form_event(&mut form, &key(BareKey::Char('X'))),
        FormEvent::FieldChanged("base".into())
    );
    assert_eq!(form.text("base"), "abcdefXghij");
}

#[test]
fn sdk_ui_input_combo_suggestion_changes_use_the_last_drawn_window() {
    use FormEvent::*;
    let value = "abcdefghij";
    for (combo, replacement, label, caret, draft) in [
        (
            Combo::empty(),
            vec![value.into()],
            "Base: efghij",
            4,
            "abcdXefghij",
        ),
        (
            Combo::new([value]),
            vec![],
            "Base: ghij ▾",
            6,
            "abcdefXghij",
        ),
    ] {
        let mut form = Form::new().combo("base", "Base", combo.with_text(value));
        let row = Text::new(label)
            .color_range(2, 0..6)
            .dim_range(6..)
            .selected();
        assert_eq!(
            form.render_buffer_in_viewport(0, 0, 13, 5).output,
            serialize_text_with_coordinates(&row, 0, 0, Some(13), None)
        );

        // Suggestions and the click arrive in one batch, before the next render.
        form.combo_by_id_mut("base")
            .unwrap()
            .set_suggestions(replacement);
        let press = Event::Mouse(Mouse::LeftClick(0, 6));
        let release = Event::Mouse(Mouse::Release(0, 6));
        assert_eq!(form_event(&mut form, &press), FocusMoved);
        assert_eq!(form_event(&mut form, &release), Ignored);
        let input = form.field_by_id("base").unwrap().input().unwrap();
        assert_eq!(input.get_cursor_position(), caret, "{label}");
        assert_eq!(
            form.render_buffer_in_viewport(0, 0, 13, 5).cursor,
            Some(Some((6 + caret, 0)))
        );
        assert_eq!(
            form_event(&mut form, &key(BareKey::Char('X'))),
            FieldChanged("base".into())
        );
        assert_eq!(form.text("base"), draft);
    }
}

#[test]
fn sdk_ui_input_scrolled_checkbox_survives_only_matching_releases() {
    use FormEvent::*;
    for (redraw, rows, release_row, toggle) in [
        (false, 2, 0, true),
        (true, 2, 0, true),
        (true, 2, 1, false),
        (true, 1, 0, false),
    ] {
        let mut form = name()
            .checkbox("active", "Active", Checkbox::new(false))
            .button("save", Button::new("Save"));
        let mut test = editor(form.clone(), (0, 0));
        for _ in 0..2 {
            update(&mut test, key(BareKey::Tab), FocusMoved);
        }
        assert!(form.focus_on("save"));
        let initial = form.render_buffer_in_viewport(0, 0, 40, 2);
        frame(&mut test, actor(1), (2, 40), None, &initial.output);
        update(&mut test, Event::Mouse(Mouse::LeftClick(0, 9)), FocusMoved);
        assert_eq!(test.plugin().form.focused_id(), Some("active"));
        assert!(!test.plugin().form.checked("active"));
        if redraw {
            // The visible slice starts with Active even after focus leaves Save.
            let mut visible = Form::new()
                .checkbox("active", "Active", Checkbox::new(false))
                .button("save", Button::new("Save"));
            let pressed = visible.render_buffer_in_viewport(0, 0, 40, rows);
            frame(&mut test, actor(1), (rows, 40), None, &pressed.output);
        }
        let release = Event::Mouse(Mouse::Release(release_row, 9));
        let expected = if toggle {
            FieldChanged("active".into())
        } else {
            Ignored
        };
        update(&mut test, release.clone(), expected);
        update(&mut test, release, Ignored);
        assert_eq!(test.plugin().form.checked("active"), toggle);
        test.verify().unwrap();
    }
}

#[test]
fn sdk_ui_input_scrolled_choice_press_keeps_the_visible_row() {
    use FormEvent::*;
    let options = ["One", "Two"];
    for (form, column, action) in [
        (
            name().radio("mode", "Mode", RadioGroup::new(options)),
            15,
            FieldChanged("mode".into()),
        ),
        (
            name().select("mode", "Mode", Select::new(options)),
            8,
            FocusMoved,
        ),
        (
            name().combo("mode", "Mode", Combo::new(options)),
            7,
            FocusMoved,
        ),
    ] {
        for (redraw, rows, release_row, activate) in [
            (false, 2, 0, true),
            (true, 2, 0, true),
            (true, 2, 1, false),
            (true, 1, 0, false),
        ] {
            let mut form = form.clone().button("save", Button::new("Save"));
            for _ in 0..2 {
                assert_eq!(form_event(&mut form, &key(BareKey::Tab)), FocusMoved);
            }
            assert_eq!(form.focused_id(), Some("save"));
            form.render_buffer_in_viewport(0, 0, 40, 2);
            let press = Event::Mouse(Mouse::LeftClick(0, column));
            assert_eq!(form_event(&mut form, &press), FocusMoved);
            assert_eq!(form.focused_id(), Some("mode"));
            if redraw {
                let frame = form.render_buffer_in_viewport(0, 0, 40, rows);
                if form.radio_by_id("mode").is_some() {
                    assert!(frame.output.contains("ytext;14/0/"));
                }
            }
            let release = Event::Mouse(Mouse::Release(release_row, column));
            let expected = if activate { action.clone() } else { Ignored };
            assert_eq!(form_event(&mut form, &release), expected);
            assert_eq!(form_event(&mut form, &release), Ignored);
            if let Some(select) = form.select_by_id("mode") {
                assert_eq!(select.is_open(), activate);
            } else if let Some(combo) = form.combo_by_id("mode") {
                assert_eq!(combo.is_open(), activate);
            } else {
                assert_eq!(form.text("mode"), if activate { "Two" } else { "One" });
            }
            if activate && form.radio_by_id("mode").is_none() {
                let open = form.render_buffer_in_viewport(0, 0, 40, rows);
                assert_eq!(open.cursor, Some(Some((6, 0))));
                assert_eq!(form.overlay_rect(), Some(Rect::new(0, 1, 40, 1)));
            }
        }
    }
}

#[test]
fn sdk_ui_input_scrolled_dropdown_draws_choices_through_wheel_click_and_escape() {
    use FormEvent::*;
    let options = ["One", "Two"];
    for combo in [false, true] {
        let (_, prompt, initial, value) = mode_dropdown(combo, options);
        let (form, column) = if combo {
            (name().combo("mode", "Mode", Combo::new(options)), 7)
        } else {
            (name().select("mode", "Mode", Select::new(options)), 8)
        };
        let mut form = form.button("save", Button::new("Save"));
        let mut test = editor(form.clone(), (0, 0));
        for _ in 0..2 {
            update(&mut test, key(BareKey::Tab), FocusMoved);
        }
        assert!(form.focus_on("save"));
        let start = form.render_buffer_in_viewport(0, 0, 40, 2);
        frame(&mut test, actor(1), (2, 40), None, &start.output);
        update(
            &mut test,
            Event::Mouse(Mouse::LeftClick(0, column)),
            FocusMoved,
        );
        let save = Button::new("Save").serialize(0, 1, Some(40));
        let field = |row: Text| {
            serialize_text_with_coordinates(
                &row.color_range(2, 0..6).selected(),
                0,
                0,
                Some(40),
                None,
            ) + &save
        };
        let pressed = if combo {
            prompt.clone()
        } else {
            Text::new("Mode: One ▾")
        };
        frame(
            &mut test,
            actor(1),
            (2, 40),
            combo.then_some((6, 0)),
            &field(pressed),
        );
        update(
            &mut test,
            Event::Mouse(Mouse::Release(0, column)),
            FocusMoved,
        );

        let draw = |test: &mut Harness<Editor>, label: &str, highlighted: bool| {
            let mut choice = Text::new(format!("{label:<40}"));
            if highlighted {
                choice = choice.selected();
            }
            let expected = field(prompt.clone())
                + &serialize_text_with_coordinates(&choice, 0, 1, Some(40), None);
            frame(test, actor(1), (2, 40), Some((6, 0)), &expected);
            assert_eq!(
                test.plugin().form.overlay_rect(),
                Some(Rect::new(0, 1, 40, 1))
            );
            assert_eq!(test.plugin().form.text("mode"), value);
        };
        draw(&mut test, "One", initial.is_some());
        // This position also crosses the Save button underneath the list.
        update(&mut test, Event::Mouse(Mouse::Hover(1, 2)), FocusMoved);
        update(&mut test, Event::Mouse(Mouse::ScrollDown(3)), FocusMoved);
        draw(&mut test, "Two", true);
        update(&mut test, key(BareKey::Esc), FocusMoved);
        assert_eq!(test.plugin().form.text("mode"), value);
        assert!(!has_open_dropdown(&test.plugin().form));
        assert_eq!(test.plugin().form.is_editing(), combo);

        // Reopen with the keyboard from the bottom row, then click the revealed option.
        if combo {
            update(&mut test, key(BareKey::Esc), FocusMoved);
        }
        assert!(form.focus_on("mode"));
        let closed = form.render_buffer_in_viewport(0, 0, 40, 2);
        frame(&mut test, actor(1), (2, 40), None, &closed.output);
        update(&mut test, key(BareKey::Enter), FocusMoved);
        draw(&mut test, "One", initial.is_some());
        if combo {
            update(&mut test, key(BareKey::Down), FocusMoved);
            draw(&mut test, "One", true);
        }
        update(&mut test, key(BareKey::Down), FocusMoved);
        draw(&mut test, "Two", true);
        update(&mut test, Event::Mouse(Mouse::LeftClick(1, 2)), FocusMoved);
        draw(&mut test, "Two", true);
        update(
            &mut test,
            Event::Mouse(Mouse::Release(1, 2)),
            FieldChanged("mode".into()),
        );
        assert_eq!(test.plugin().form.text("mode"), "Two");
        assert_eq!(test.plugin().saves, 0);
        assert!(test.plugin().form.overlay_rect().is_none());
        if combo {
            form.combo_by_id_mut("mode").unwrap().set_text("Two");
        } else {
            assert!(form.select_by_id_mut("mode").unwrap().select_index(1));
        }
        let committed = form.render_buffer_in_viewport(0, 0, 40, 2);
        frame(&mut test, actor(1), (2, 40), None, &committed.output);
    }
}

#[test]
fn sdk_ui_input_embedded_caret_click_splits_undo_only_on_movement() {
    use FormEvent::*;
    let ctrl = |c| Event::Key(KeyWithModifier::new(BareKey::Char(c)).with_ctrl_modifier());
    let text = Form::new().field("name", "Name", TextInput::empty());
    let combo = Form::new().combo("name", "Name", Combo::new(["other"]));
    let mut dialog = Dialog::new(Text::new("Edit"), text.clone());
    let mut forms = [text, combo];
    let area = Rect::new(0, 0, 40, 12);
    let changed = FieldChanged("name".into());
    for (event, action, draft, caret) in [
        (key(BareKey::Char('a')), changed.clone(), "a", 1),
        (Event::Mouse(Mouse::LeftClick(1, 7)), Ignored, "a", 1),
        (Event::Mouse(Mouse::LeftClick(0, 7)), FocusMoved, "a", 1),
        (Event::Mouse(Mouse::Release(0, 7)), Ignored, "a", 1),
        (key(BareKey::Char('b')), changed.clone(), "ab", 2),
        (Event::Mouse(Mouse::LeftClick(0, 7)), FocusMoved, "ab", 1),
        (Event::Mouse(Mouse::Release(0, 7)), Ignored, "ab", 1),
        (key(BareKey::Char('x')), changed.clone(), "axb", 2),
        (ctrl('z'), changed.clone(), "ab", 1),
        (ctrl('y'), changed.clone(), "axb", 2),
        (ctrl('z'), changed.clone(), "ab", 1),
        (ctrl('z'), changed, "", 0),
    ] {
        for form in &mut forms {
            assert_eq!(form_event(form, &event), action);
            assert_eq!(form.text("name"), draft);
            assert_eq!(
                form.render_buffer_in_viewport(0, 0, 40, 2).cursor,
                Some(Some((6 + caret, 0)))
            );
        }
        // The centered dialog puts its form at (2, 6).
        let event = match event {
            Event::Mouse(Mouse::LeftClick(y, x)) => Event::Mouse(Mouse::LeftClick(y + 6, x + 2)),
            Event::Mouse(Mouse::Release(y, x)) => Event::Mouse(Mouse::Release(y + 6, x + 2)),
            other => other,
        };
        assert_eq!(dialog_event(&mut dialog, &event), action);
        assert_eq!(dialog.form().text("name"), draft);
        assert_eq!(
            dialog.render_buffer(area).cursor,
            Some(Some((8 + caret, 6)))
        );
    }
}

#[test]
fn sdk_ui_input_dismiss_select_redraws_and_hides_filter_cursor() {
    use FormEvent::*;
    let mut form = Form::new().select("mode", "Mode", Select::new(["One", "Two"]));
    let mut test = editor(form.clone(), (0, 0));
    let closed = form.render_buffer_in_viewport(0, 0, 40, 8);
    frame(&mut test, actor(1), (8, 40), None, &closed.output);

    update(&mut test, key(BareKey::Enter), FocusMoved);
    form.select_by_id_mut("mode").unwrap().open();
    let open = form.render_buffer_in_viewport(0, 0, 40, 8);
    assert_ne!(open.output, closed.output);
    frame(&mut test, actor(1), (8, 40), Some((6, 0)), &open.output);
    update(&mut test, Event::Mouse(Mouse::LeftClick(-1, 5)), Ignored);
    assert!(test.plugin().form.overlay_rect().is_some());

    let blank = Event::Mouse(Mouse::LeftClick(6, 5));
    update(&mut test, blank.clone(), FocusMoved);
    assert!(!test.plugin().form.select_by_id("mode").unwrap().is_open());
    frame(&mut test, actor(1), (8, 40), None, &closed.output);
    update(&mut test, Event::Mouse(Mouse::Release(6, 5)), Ignored);
    update(&mut test, blank, Ignored);
    test.verify().unwrap();
}

#[test]
fn sdk_ui_input_dialog_dismisses_select_on_blank_press() {
    use FormEvent::*;
    let form = Form::new().select("mode", "Mode", Select::new(["One", "Two"]));
    let mut dialog = Dialog::new(Text::new("Edit"), form);
    let area = Rect::new(0, 0, 40, 12);
    let closed = dialog.render_buffer(area);
    assert_eq!(closed.cursor, Some(None));
    assert_eq!(dialog_event(&mut dialog, &key(BareKey::Enter)), FocusMoved);
    assert_eq!(dialog.render_buffer(area).cursor, Some(Some((8, 6))));
    let blank = Event::Mouse(Mouse::LeftClick(11, 1));
    assert_eq!(dialog_event(&mut dialog, &blank), FocusMoved);
    assert_eq!(dialog.render_buffer(area), closed);
    assert_eq!(dialog_event(&mut dialog, &blank), Ignored);
}

#[test]
fn sdk_ui_input_dismisses_combo_even_without_overlay_rows() {
    let mut form = Form::new().combo("mode", "Mode", Combo::new(["One", "Two"]));
    assert_eq!(
        form_event(&mut form, &key(BareKey::Enter)),
        FormEvent::FocusMoved
    );
    form.render_buffer_in_viewport(2, 0, 20, 1);
    assert!(form.combo_by_id("mode").unwrap().is_open());
    assert!(form.overlay_rect().is_none());
    let blank = Event::Mouse(Mouse::LeftClick(0, 0));
    assert_eq!(form_event(&mut form, &blank), FormEvent::FocusMoved);
    assert!(!form.combo_by_id("mode").unwrap().is_open());
    assert!(form.is_editing());
}

#[test]
fn sdk_ui_input_dialog() {
    use FormEvent::*;
    let mut dialog = Dialog::new(
        Text::new("Edit"),
        name().button("save", Button::new("Save")),
    );
    let mut direct = tile::forms::Dialog::new(
        tile::Text::new("Edit"),
        tile::forms::Form::new()
            .field("name", "Name", tile::forms::TextInput::new("日".into()))
            .button("save", tile::forms::Button::new("Save")),
    );
    let area = Rect::new(0, 0, 40, 4);
    let expected = direct.render_buffer(area);
    let actual = dialog.render_buffer(area);
    assert_eq!(actual.output, expected.output);
    assert_eq!(actual.cursor, Some(None));
    assert_eq!(dialog_event(&mut dialog, &key(BareKey::Enter)), FocusMoved);
    assert_eq!(dialog.render_buffer(area).cursor, Some(Some((10, 2))));
    assert_eq!(dialog_event(&mut dialog, &Event::InputReceived), Ignored);
    assert_eq!(
        dialog_event(&mut dialog, &Event::Mouse(Mouse::LeftClick(3, 4))),
        FocusMoved
    );
    assert_eq!(dialog.render_buffer(area).cursor, Some(None));
    assert_eq!(
        dialog_event(&mut dialog, &Event::Mouse(Mouse::Release(3, 4))),
        ButtonPressed("save".into())
    );
}

#[test]
fn sdk_ui_input_standalone_click_splits_undo_only_when_caret_moves() {
    use InputAction::*;
    let mut input = TextInput::empty();
    let row = Rect::new(0, 0, 40, 1);
    let undo = Event::Key(KeyWithModifier::new(BareKey::Char('z')).with_ctrl_modifier());
    for (event, action) in [
        (key(BareKey::Char('a')), Continue),
        (Event::Mouse(Mouse::LeftClick(1, 0)), NoAction),
        (Event::Mouse(Mouse::LeftClick(0, 1)), Continue),
        (key(BareKey::Char('b')), Continue),
        (Event::Mouse(Mouse::LeftClick(0, 1)), Continue),
        (key(BareKey::Char('x')), Continue),
    ] {
        assert_eq!(input_event(&mut input, &event, "", row), action);
    }
    assert_eq!(input.get_text(), "axb");
    assert_eq!(input_event(&mut input, &undo, "", row), Continue);
    assert_eq!(input.get_text(), "ab");
    assert_eq!(input.get_cursor_position(), 1);
    assert_eq!(input_event(&mut input, &undo, "", row), Continue);
    assert_eq!(input.get_text(), "");
}

#[test]
fn sdk_ui_input_standalone_actions_and_scrolled_wide_click() {
    use InputAction::*;
    let mut input = TextInput::new("abc日".into());
    let row = Rect::new(7, 3, 6, 1);
    for (bare, action) in [
        (BareKey::Char('x'), Continue),
        (BareKey::Tab, Complete),
        (BareKey::Enter, Submit),
        (BareKey::Esc, Cancel),
        (BareKey::F(1), NoAction),
    ] {
        assert_eq!(input_event(&mut input, &key(bare), "> ", row), action);
    }
    assert_eq!(input.get_text(), "abc日x");
    assert_eq!(
        viewport_window("> ", input.get_text(), 5, 6),
        ("> 日x".into(), 5, 3)
    );
    // The second cell of 日 is column 3 within this scrolled row.
    let click = Event::Mouse(Mouse::LeftClick(3, 10));
    for bounds in [
        Rect::new(7, 3, 0, 1),
        Rect::new(7, 3, 6, 0),
        Rect::new(7, 3, 6, 2),
    ] {
        assert_eq!(input_event(&mut input, &click, "> ", bounds), NoAction);
    }
    for event in [
        Event::InputReceived,
        Event::Mouse(Mouse::LeftClick(-1, 10)),
        Event::Mouse(Mouse::LeftClick(4, 10)),
        Event::Mouse(Mouse::LeftClick(3, 6)),
        Event::Mouse(Mouse::LeftClick(3, 13)),
        Event::Mouse(Mouse::Release(3, 10)),
        Event::Mouse(Mouse::RightClick(3, 10)),
    ] {
        assert_eq!(input_event(&mut input, &event, "> ", row), NoAction);
    }
    assert_eq!(input.get_cursor_position(), 5);
    assert_eq!(input_event(&mut input, &click, "> ", row), Continue);
    assert_eq!(input.get_cursor_position(), 3);
    assert_eq!(input.get_text(), "abc日x");
}
