use super::*;
use crate::test_support::actor;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        data::Mouse,
        keys::{BareKey, KeyModifier, KeyWithModifier},
    },
    ui::{
        serialize_ribbon_with_coordinates as ribbon, serialize_text_with_coordinates as text,
        take_columns, text::width,
    },
    v1::Value,
    TypedReply,
};

type Pane = Harness<QuitConfirmation>;

fn expect(pane: &mut Pane, command: PluginCommand) {
    pane.expect(command, TypedReply::Unit(())).unwrap();
}

fn open(last: bool, notice: Option<&str>) -> Pane {
    let mut configuration = BTreeMap::new();
    if last {
        configuration.insert("reason".into(), "last_pane".into());
    }
    if let Some(text) = notice {
        configuration.insert("notice".into(), text.into());
    }
    assert!(QuitConfirmation::pane(&configuration));
    let mut pane = Harness::start(QuitConfirmation::default(), parent()).unwrap();
    let id = PluginId::new(1);
    expect(
        &mut pane,
        PluginCommand::Subscribe([EventType::Key, EventType::Mouse, EventType::ModeUpdate].into()),
    );
    expect(&mut pane, PluginCommand::SetSelectable(true));
    expect(
        &mut pane,
        PluginCommand::RenamePluginPane(id, "quit confirmation".into()),
    );
    expect(
        &mut pane,
        PluginCommand::ChangeOverlayCoordinates {
            placements: vec![(
                PaneId::Plugin(id),
                FloatingPaneCoordinates {
                    x: Some(Percent(30)),
                    y: Some(Percent(30)),
                    width: Some(Percent(40)),
                    height: Some(Fixed(if notice.is_some() { 8 } else { 7 })),
                    ..Default::default()
                },
            )],
            override_user_placement: false,
        },
    );
    pane.load(actor(1), configuration, true).unwrap();
    pane.verify().unwrap();
    assert_eq!(
        pane.plugin().dialog.as_ref().unwrap().form().focused_id(),
        Some("cancel")
    );
    pane
}

fn render(pane: &mut Pane, rows: usize, columns: usize) -> String {
    expect(pane, PluginCommand::ShowCursor(None));
    let done = pane.render(actor(1), rows, columns).unwrap();
    let Value::Frame(frame) = done.value.unwrap() else {
        panic!("missing frame")
    };
    frame
}

fn key(bare: BareKey) -> Event {
    Event::Key(KeyWithModifier::new(bare))
}

fn update(pane: &mut Pane, event: Event, redraw: bool) {
    let done = pane.update(actor(2), event.clone()).unwrap();
    assert_eq!(done.value, Ok(Value::Unit), "{event:?}");
    assert_eq!(done.render_requested, redraw, "{event:?}");
}

fn decide(mut pane: Pane, event: Event, quit: bool) {
    let before = pane.commands().len();
    expect(&mut pane, PluginCommand::CloseSelf);
    if quit {
        expect(&mut pane, PluginCommand::QuitYinz);
    }
    update(&mut pane, event.clone(), false);
    assert_eq!(pane.commands().len(), before + 1 + usize::from(quit));
    for command in &pane.commands()[before..] {
        assert_eq!(command.call.actor, Some(Some(actor(2))));
    }
    for queued in [event, key(BareKey::Tab), key(BareKey::Enter)] {
        update(&mut pane, queued, false);
    }
    pane.verify().unwrap();
}

#[test]
fn messages_emphasis_and_viewports() {
    for last in [false, true] {
        for notice in [
            None,
            Some(""),
            Some("agent is working\nanother agent is busy"),
            Some("日本語\tworking\x1b[31m!"),
        ] {
            let mut pane = open(last, notice);
            for rows in 0..=10 {
                for columns in (0..=20).chain([40, 80]) {
                    let frame = render(&mut pane, rows, columns);
                    assert_eq!(frame.is_empty(), rows == 0 || columns == 0);
                }
            }
            let frame = render(&mut pane, 8, 80);
            let message = if last {
                "That was the last pane. Quit Yinz?"
            } else {
                "Are you sure you want to quit?"
            };
            // At five rows a notice displaces the message. Neither layout fits help.
            for (rows, columns) in [(5, 8usize), (6, 40)] {
                let centered = |label: Text, y| {
                    let x = columns.saturating_sub(width(label.content())) / 2;
                    text(&label, x, y, Some(columns - x), None)
                };
                let (button_y, body) = match notice {
                    Some(status) => (
                        2,
                        centered(Text::new(take_columns(status, columns)).color_all(3), 4),
                    ),
                    None => (4, centered(Text::new(message), 2)),
                };
                let buttons = if columns == 8 {
                    text(&Text::new("Canc").selected(), 2, button_y, Some(4), Some(1))
                } else {
                    ribbon(&Text::new("Cancel").selected(), 2, button_y, None, None)
                        + &ribbon(&Text::new("Quit"), 11, button_y, None, None)
                };
                assert_eq!(
                    render(&mut pane, rows, columns),
                    buttons + &centered(Text::new("Quit Yinz?").color_all(2), 0) + &body,
                    "{rows}x{columns}, last={last}, notice={notice:?}"
                );
            }
            for text in [
                Text::new("Quit Yinz?").color_all(2),
                Text::new(message),
                Text::new("<Tab/Arrows> select  <Enter> confirm  <Esc> cancel"),
                Text::new("Cancel").selected(),
                Text::new("Quit"),
            ] {
                assert!(frame.contains(&text.serialize()), "{text:?} in {frame:?}");
            }
            if let Some(text) = notice {
                assert!(frame.contains(&Text::new(take_columns(text, 80)).color_all(3).serialize()));
            }
            update(&mut pane, key(BareKey::Tab), true);
            assert!(render(&mut pane, 8, 80).contains(&Text::new("Quit").selected().serialize()));
            assert!(render(&mut pane, 2, 8).contains(&text(
                &Text::new("Quit").selected(),
                2,
                1,
                Some(4),
                Some(1)
            )));
            pane.verify().unwrap();
        }
    }
}

#[test]
fn keyboard_decisions_are_final() {
    use BareKey::*;
    for last in [false, true] {
        for activate in [Enter, Char(' ')] {
            decide(open(last, None), key(activate), false);
            for movement in [Tab, Left, Right, Up, Down] {
                let mut pane = open(last, Some("busy"));
                update(&mut pane, key(movement), true);
                decide(pane, key(activate), true);
            }
        }
    }
    for cancel in [
        key(Esc),
        Event::Key(KeyWithModifier::new(Char('c')).with_ctrl_modifier()),
    ] {
        let mut pane = open(false, None);
        update(&mut pane, key(Tab), true);
        decide(pane, cancel, false);
    }
}

#[test]
fn modified_keys_do_not_confirm() {
    use BareKey::*;
    use KeyModifier::*;
    for modifiers in [vec![Shift], vec![Ctrl], vec![Alt], vec![Ctrl, Shift]] {
        let mut pane = open(true, Some("busy"));
        update(&mut pane, key(Tab), true);
        for bare in [Enter, Char(' '), Esc, Left, Right, Up, Down, Char('x'), Tab] {
            let mut input = KeyWithModifier::new(bare);
            input.key_modifiers = modifiers.iter().copied().collect();
            update(
                &mut pane,
                Event::Key(input),
                bare == Tab && modifiers == [Shift],
            );
        }
        decide(pane, key(Enter), modifiers != [Shift]);
    }
}

#[test]
fn only_matching_visible_pointer_targets_activate() {
    use Mouse::*;
    for (press, other, quit) in [(2, 12, false), (12, 2, true)] {
        let mut pane = open(false, None);
        update(&mut pane, Event::Mouse(LeftClick(4, press)), false);
        update(&mut pane, Event::Mouse(Release(4, press)), false);
        render(&mut pane, 7, 60);
        update(&mut pane, Event::Mouse(RightClick(4, press)), false);
        update(&mut pane, Event::Mouse(LeftClick(4, press)), true);
        update(&mut pane, Event::Mouse(Release(4, other)), false);
        update(&mut pane, Event::Mouse(LeftClick(4, press)), true);
        update(&mut pane, Event::Mouse(Hover(4, other)), true);
        update(&mut pane, Event::Mouse(Release(4, press)), false);
        update(&mut pane, Event::Mouse(LeftClick(4, press)), true);
        render(&mut pane, 7, 1);
        update(&mut pane, Event::Mouse(Release(4, press)), false);
        render(&mut pane, 7, 60);
        update(&mut pane, Event::Mouse(LeftClick(4, press)), true);
        update(&mut pane, Event::Mouse(Hold(4, press)), true);
        render(&mut pane, 7, 40);
        decide(pane, Event::Mouse(Release(4, press)), quit);
    }
}

#[test]
fn clipped_button_hit_rectangles() {
    for columns in [1, 8, 14, 20, 40] {
        for row in 0..7 {
            for col in 0..columns {
                let mut pane = open(false, None);
                render(&mut pane, 7, columns);
                let inset = if columns > 4 { 2 } else { 0 };
                let visible = row == 4 && (inset..columns - inset).contains(&col);
                let cancel = visible && col < inset + 8;
                let quit = visible && (inset + 9..inset + 15).contains(&col);
                update(
                    &mut pane,
                    Event::Mouse(Mouse::LeftClick(row, col)),
                    cancel || quit,
                );
                let release = Event::Mouse(Mouse::Release(row, col));
                if cancel || quit {
                    decide(pane, release, quit);
                } else {
                    update(&mut pane, release, false);
                    pane.verify().unwrap();
                }
            }
        }
    }
}

#[test]
fn a_theme_change_redraws_the_dialog() {
    let mut pane = open(false, None);
    crate::test_support::assert_redraws_for_themes(|event| {
        pane.update(actor(1), event).unwrap().render_requested
    });
}
