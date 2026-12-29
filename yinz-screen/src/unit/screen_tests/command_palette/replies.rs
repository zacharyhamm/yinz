//! What an open palette does with a plugin's answer, and with input that comes before it.

use super::*;
use std::time::{Duration, Instant};
use yinz_types::command_palette::{Command, Field, Message, Reply, Scope, View};

/// Another action of the plugin, or another plugin, so that its views belong to another provider.
const OTHER: &str = "2";

type Notifications = Receiver<(ScreenInstruction, ErrorContext)>;

fn notified(receiver: &Notifications) -> Vec<String> {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::Notify(message, ..) => Some(message),
            _ => None,
        })
        .collect()
}

/// A plugin's list over the root, with its rows on screen. Also returns the ID of its view.
fn list_of(rows: &[&str]) -> (SourceView, Notifications, u64) {
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(rows);
    view.paint();
    let _ = view.messages();
    let notifications = palette_actions_receiver(&mut view.screen);
    let id = view.scope.view;
    (view, notifications, id)
}

fn text_field(value: &str) -> Field {
    Field::Text {
        id: "name".into(),
        label: "Name".into(),
        initial_value: value.into(),
    }
}

fn form(title: &str, fields: Vec<Field>) -> View {
    View::Form {
        title: title.into(),
        description: String::new(),
        fields,
        submit_label: "Apply".into(),
        handle: format!("{title}-form"),
        actions: vec![],
        confirmation: false,
    }
}

fn confirmation(title: &str) -> View {
    match form(title, vec![]) {
        View::Form {
            title,
            description,
            fields,
            submit_label,
            handle,
            actions,
            ..
        } => View::Form {
            title,
            description,
            fields,
            submit_label,
            handle,
            actions,
            confirmation: true,
        },
        view => view,
    }
}

fn rows(title: &str, ids: &[&str], source: Option<&str>) -> View {
    View::Actions {
        title: title.into(),
        description: String::new(),
        initial_query: String::new(),
        source: source.map(str::to_owned),
        columns: vec![],
        actions: ids.iter().map(|id| source_action(id, 0)).collect(),
    }
}

fn text(title: &str) -> View {
    View::Text {
        title: title.into(),
        text: format!("{title} contents"),
    }
}

impl SourceView {
    fn widget(&self) -> &crate::ui::command_palette::CommandPalette {
        self.screen.palette.command_palettes[&CLIENT].widget()
    }

    fn type_text(&mut self, text: &str) {
        self.screen
            .command_palette_handles_input(&None, text.as_bytes(), false, CLIENT);
    }

    fn type_keys(&mut self, text: &str) {
        for character in text.chars() {
            self.key(BareKey::Char(character));
        }
    }

    /// Search the plugin's list, and send the request that a short pause in the typing sends.
    fn search(&mut self, text: &str) {
        self.type_text(text);
        self.screen
            .plugin_palette_instruction(yinz_bus::command_palette::Instruction::Discover {
                client: CLIENT,
                opening: self.scope.opening,
                revision: self.scope.revision + 1,
            });
        self.discovered();
    }

    /// Choose the highlighted row or button. Returns the scope of its action.
    fn choose(&mut self) -> Scope {
        let _ = self.messages();
        self.key(BareKey::Enter);
        self.executed().1
    }

    fn answer(&mut self, scope: Scope, result: Result<Reply, String>) {
        self.command(Command::Reply { scope, result });
    }

    fn show(&mut self, scope: Scope, view: View) {
        self.answer(scope, Ok(Reply::View { view }));
    }

    /// Choose the highlighted row, which opens `view`.
    fn choose_page(&mut self, view: View) {
        let scope = self.choose();
        self.show(scope, view);
        self.paint();
    }

    /// Move the screen's clock, which stands still from the first call.
    fn pass(&mut self, milliseconds: u64) {
        let now = self.screen.core.pinned_now.unwrap_or_else(Instant::now);
        self.screen.core.pinned_now = Some(now + Duration::from_millis(milliseconds));
    }

    fn click(&mut self, text: &str) {
        let position = palette_text_position(&mut self.screen, CLIENT, text);
        self.click_at(position);
    }

    fn click_at(&mut self, position: Position) {
        self.screen
            .handle_mouse_event(MouseEvent::new_left_press_event(position), CLIENT);
        self.screen
            .handle_mouse_event(MouseEvent::new_left_release_event(position), CLIENT);
    }

    /// The handles released and the actions run since the last look.
    fn effects(&mut self) -> (Vec<String>, Vec<String>) {
        let mut released = Vec::new();
        let mut executed = Vec::new();
        for message in self.messages() {
            match message {
                Message::Release { handles } => released.extend(handles),
                Message::Execute { handle, .. } => executed.push(handle),
                Message::Discover { scope, .. } => self.scope = scope,
                _ => {},
            }
        }
        (released, executed)
    }
}

fn returned(to: u64, notification: &str, view: Option<View>) -> Result<Reply, String> {
    Ok(Reply::Return {
        to,
        notification: notification.into(),
        view,
    })
}

#[track_caller]
fn assert_says_once(frame: &str, message: &str) {
    assert_eq!(frame.matches(message).count(), 1, "{message}: {frame}");
}

#[test]
fn returning_to_a_list_keeps_its_search_and_selection_and_reports_in_the_palette() {
    let (mut view, notifications, list) = list_of(&["red", "green", "blue"]);
    view.search("re");
    view.reply(&["red", "green"]);
    view.paint();
    view.key(BareKey::Down);
    assert_eq!(view.highlighted().as_deref(), Some("green"));
    view.choose_page(form("Edit", vec![]));
    let scope = view.choose();
    view.answer(scope, returned(list, "green: Saved", None));

    assert_eq!(view.widget().view(), list);
    assert_eq!(view.widget().query(), "re");
    assert_eq!(view.highlighted().as_deref(), Some("green"));
    let frame = view.paint();
    assert_says_once(&frame, "green: Saved");
    assert_palette_query(&frame, "re");
    let (released, _) = view.effects();
    assert_eq!(released, ["Edit-form"], "the form is closed");
    assert!(notified(&notifications).is_empty(), "the palette says it");

    // The list asks again, so it shows the new value. The result stays until the next key.
    assert_eq!(view.refresh().as_deref(), Some("green"));
    let latest = view.reply(&["red", "green"]);
    assert_says_once(&view.paint(), "green: Saved");
    view.key(BareKey::Up);
    assert!(!view.paint().contains("green: Saved"));
    assert_eq!(view.enter(), Some(format!("red#{latest}")));
    let (released, _) = view.effects();
    assert!(!released.contains(&"Edit-form".to_owned()));
}

#[test]
fn returning_to_a_list_highlights_a_neighbour_of_a_row_that_is_gone() {
    let (mut view, _notifications, list) = list_of(&["red", "green", "blue"]);
    view.key(BareKey::Down);
    view.choose_page(form("Delete", vec![]));
    let scope = view.choose();
    view.answer(scope, returned(list, "green: Deleted", None));
    view.discovered();
    let latest = view.reply(&["red", "blue"]);
    assert_eq!(view.enter(), None, "the user has not seen this highlight");
    let frame = view.paint();
    assert!(!frame.contains("Select again"), "{frame}");
    let row = view.highlighted().unwrap();
    assert_eq!(view.enter(), Some(format!("{row}#{latest}")));
}

#[test]
fn returning_to_a_list_drops_a_search_for_the_row_that_is_gone() {
    let (mut view, _notifications, list) = list_of(&["red", "green"]);
    view.search("gre");
    view.reply(&["green"]);
    view.paint();
    view.choose_page(form("Delete", vec![]));
    let scope = view.choose();
    view.answer(scope, returned(list, "green: Deleted", None));
    view.discovered();
    view.reply(&[]);
    assert_eq!(view.widget().query(), "");
    view.discovered();
    view.reply(&["red"]);
    let frame = view.paint();
    assert_eq!(view.highlighted().as_deref(), Some("red"));
    assert_says_once(&frame, "green: Deleted");
    assert!(!frame.contains("No matches"), "{frame}");

    // A search that the user types stays, whatever it finds.
    view.search("x");
    view.reply(&[]);
    assert_eq!(view.widget().query(), "x");
}

/// A provider can answer a new search from what it read before the action.
#[test]
fn a_search_after_an_action_never_shows_the_row_that_it_removed() {
    for enter in [false, true] {
        let (mut view, _notifications, _) = list_of(&["red", "Shades"]);
        view.key(BareKey::Down);
        view.choose_page(rows("Shades", &["red"], Some("shades")));
        let shades = view.widget().view();
        view.discovered();
        view.reply(&["red"]);
        view.paint();
        view.choose_page(form("Remove", vec![]));
        let scope = view.choose();
        view.answer(scope, returned(shades, "red: Removed", None));
        // The list under the one that the action returns to is out of date too.
        view.key(BareKey::Esc);
        view.discovered();
        view.search("re");
        if enter {
            view.key(BareKey::Enter);
        }
        let old = view.reply(&["red", "redwood"]);
        let (released, executed) = view.effects();
        assert!(executed.is_empty(), "Enter waits for the current rows");
        assert_eq!(released, [format!("red#{old}"), format!("redwood#{old}")]);
        let latest = view.reply(&["redwood"]);
        let redwood = format!("redwood#{latest}");
        if enter {
            assert_eq!(view.effects().1, [redwood]);
            continue;
        }
        let frame = view.paint();
        assert!(!frame.contains("Select again"), "{frame}");
        assert_eq!(view.enter(), Some(redwood));
    }
}

/// Once the provider read again, one answer is enough.
#[test]
fn a_list_asks_again_only_until_it_is_current() {
    let (mut view, _notifications, list) = list_of(&["red", "green"]);
    view.choose_page(form("Remove", vec![]));
    let scope = view.choose();
    view.answer(scope, returned(list, "red: Removed", None));
    view.discovered();
    // The provider gets the text that it answered last, so it reads again.
    view.reply(&["green"]);
    view.search("g");
    let latest = view.reply(&["green"]);
    view.paint();
    assert_eq!(view.enter(), Some(format!("green#{latest}")));
}

#[test]
fn returning_to_the_root_keeps_its_search_and_closes_every_page() {
    let (mut view, notifications, _) = list_of(&["red"]);
    view.choose_page(rows("Shades", &["dark", "light"], None));
    view.choose_page(form("Edit", vec![]));
    let scope = view.choose();
    view.answer(scope, returned(0, "dark: Saved", None));
    assert!(view.widget().is_root());
    let frame = view.paint();
    assert_palette_query(&frame, "unique-source");
    assert_says_once(&frame, "dark: Saved");
    let (mut released, _) = view.effects();
    released.sort();
    // Every handle of the three pages, each once. `red#2` is the row of the first answer.
    assert_eq!(
        released,
        ["Edit-form", "dark#0", "light#0", "red#2", "source"]
    );
    assert!(notified(&notifications).is_empty());
}

#[test]
fn a_page_opens_on_the_view_that_a_result_returns_to() {
    let (mut view, notifications, list) = list_of(&["red", "green"]);
    view.choose_page(form("Edit", vec![]));
    let scope = view.choose();
    view.answer(scope, returned(list, "red: Saved", Some(text("Report"))));
    let frame = view.paint();
    assert!(frame.contains("Report contents"), "{frame}");
    assert_says_once(&frame, "red: Saved");
    assert_eq!(view.effects().0, ["Edit-form"]);
    assert!(notified(&notifications).is_empty());
    view.key(BareKey::Esc);
    assert_eq!(view.widget().view(), list, "the form is closed");
}

#[test]
fn a_view_that_is_gone_or_not_the_plugins_own_is_not_returned_to() {
    for foreign in [false, true] {
        for page in [None, Some(text("Report"))] {
            let mut view = SourceView::closed(screen());
            view.register("one", "1");
            view.register("two", OTHER);
            view.screen.toggle_command_palette(CLIENT);
            // Both providers list one action at the root. The first opens and leaves a page.
            let scopes: Vec<_> = view
                .messages()
                .into_iter()
                .filter_map(|message| match message {
                    Message::Discover { scope, .. } => Some(scope),
                    _ => None,
                })
                .collect();
            for scope in scopes {
                let id = format!("unique-{}", scope.registration);
                view.answer(
                    scope,
                    Ok(Reply::Actions {
                        actions: vec![source_action(&id, 0)],
                    }),
                );
            }
            view.type_text("unique-1");
            view.choose_page(text("First"));
            let gone = view.widget().view();
            view.key(BareKey::Esc);
            if foreign {
                view.key(BareKey::Backspace);
                view.type_text(OTHER);
            }
            // The rows on screen stay valid until the root's next answer.
            view.choose_page(form("Second", vec![]));
            let second = view.widget().view();
            assert!(second > gone);
            let notifications = palette_actions_receiver(&mut view.screen);
            let scope = view.choose();
            let opens = page.is_some();
            view.answer(scope, returned(gone, "Saved", page));
            assert_eq!(view.is_open(), opens);
            if opens {
                let frame = view.paint();
                assert!(frame.contains("Report contents"), "{frame}");
                assert_says_once(&frame, "Saved");
                assert!(notified(&notifications).is_empty());
                view.key(BareKey::Esc);
                assert_eq!(view.widget().view(), second, "nothing was closed");
            } else {
                assert_eq!(notified(&notifications), ["Saved"], "the palette is closed");
            }
        }
    }
}

#[test]
fn a_failure_is_shown_once_where_the_user_looks() {
    // The palette is open.
    let (mut view, notifications, _) = list_of(&["red"]);
    view.choose_page(form("Edit red", vec![]));
    let scope = view.choose();
    view.answer(scope, Err("Disk full".into()));
    let frame = view.paint();
    assert_says_once(&frame, "Disk full");
    // The form has its name at the top.
    assert_says_once(&frame, "Edit red");
    assert!(notified(&notifications).is_empty());
    // The next attempt takes the message away.
    let scope = view.choose();
    let frame = view.paint();
    assert!(!frame.contains("Disk full"), "{frame}");

    // The plugin hid the palette to use the terminal.
    view.command(Command::Suspend {
        scope: scope.clone(),
        suspended: true,
    });
    view.answer(scope, Err("Disk full".into()));
    assert_eq!(notified(&notifications), ["Edit red: Disk full"]);

    // The plugin closed the palette before it finished.
    let (mut view, notifications, _) = list_of(&["red"]);
    let scope = view.choose();
    view.command(Command::Close {
        scope: scope.clone(),
    });
    view.answer(scope, Err("Disk full".into()));
    assert_eq!(notified(&notifications), ["red: Disk full"]);
}

#[test]
fn messages_name_the_button_that_failed() {
    let (mut view, _notifications, _) = list_of(&["red"]);
    let View::Form {
        title,
        fields,
        submit_label,
        handle,
        ..
    } = form("Edit red", vec![])
    else {
        panic!()
    };
    view.choose_page(View::Form {
        title,
        description: String::new(),
        fields,
        submit_label,
        handle,
        actions: vec![yinz_types::command_palette::Action {
            label: "Save permanently…".into(),
            ..source_action("save", 0)
        }],
        confirmation: false,
    });
    view.key(BareKey::Down);
    let _ = view.messages();
    view.key(BareKey::Enter);
    let (handle, scope) = view.executed();
    assert_eq!(handle, "save#0");
    view.answer(scope, Err("Disk full".into()));
    assert_says_once(&view.paint(), "Save permanently: Disk full");
}

#[test]
fn input_typed_while_an_action_runs_reaches_the_page_that_opens() {
    let (mut view, _notifications, _) = list_of(&["red"]);
    let scope = view.choose();
    view.type_keys("ab");
    view.type_text(" pasted");
    let frame = view.paint();
    assert!(frame.contains("Working…"), "{frame}");
    view.show(scope, form("Rename", vec![text_field("")]));
    let frame = view.paint();
    assert!(frame.contains("Name: ab pasted"), "{frame}");

    // The queue also crosses a second action: Enter chooses in the list that opens.
    let (mut view, _notifications, _) = list_of(&["red"]);
    let scope = view.choose();
    view.key(BareKey::Down);
    view.key(BareKey::Enter);
    view.type_keys("x");
    assert!(view.effects().1.is_empty(), "nothing runs twice");
    view.show(scope, rows("Shades", &["dark", "light"], None));
    let (handle, scope) = view.executed();
    assert_eq!(handle, "light#0");
    view.show(scope, form("Rename", vec![text_field("")]));
    let frame = view.paint();
    assert!(frame.contains("Name: x"), "{frame}");
}

#[test]
fn input_typed_while_an_action_runs_searches_the_list_that_opens() {
    let (mut view, _notifications, _) = list_of(&["red"]);
    let scope = view.choose();
    view.type_keys("li");
    view.show(scope, rows("Shades", &["dark", "light"], Some("shades")));
    view.scope = Scope {
        view: view.widget().view(),
        ..view.scope.clone()
    };
    let frame = view.paint();
    assert_palette_query(&frame, "li");
}

#[test]
fn input_typed_while_an_action_runs_is_dropped_where_it_could_do_harm() {
    // A confirmation is only answered by someone who can read it.
    let (mut view, _notifications, _) = list_of(&["red"]);
    let scope = view.choose();
    for key in [BareKey::Up, BareKey::Enter, BareKey::Enter] {
        view.key(key);
    }
    view.show(scope, confirmation("Delete red?"));
    assert!(view.effects().1.is_empty());
    let frame = view.paint();
    assert!(frame.contains("Enter Cancel"), "{frame}");
    view.key(BareKey::Enter);
    assert!(view.effects().1.is_empty(), "Cancel is still focused");

    // An error stops what the user had in mind.
    let (mut view, _notifications, _) = list_of(&["red", "green"]);
    let scope = view.choose();
    for key in [BareKey::Down, BareKey::Enter] {
        view.key(key);
    }
    view.answer(scope, Err("Disk full".into()));
    assert!(view.effects().1.is_empty());
    assert_eq!(view.highlighted().as_deref(), Some("red"));
    assert_says_once(&view.paint(), "red: Disk full");

    // The palette closes.
    let (mut view, _notifications, _) = list_of(&["red"]);
    let scope = view.choose();
    view.type_keys("ab");
    view.answer(scope, Ok(Reply::Close));
    assert!(!view.is_open());
    view.screen.toggle_command_palette(CLIENT);
    assert_eq!(view.widget().query(), "");

    // Escape stops the action.
    let (mut view, _notifications, _) = list_of(&["red"]);
    view.choose();
    view.type_keys("ab");
    view.key(BareKey::Esc);
    assert_eq!(view.widget().query(), "");
    view.type_keys("c");
    assert_eq!(view.widget().query(), "c");
}

#[test]
fn a_second_enter_in_a_form_does_not_choose_in_the_list_behind_it() {
    let (mut view, _notifications, list) = list_of(&["red", "green"]);
    view.choose_page(form("Edit", vec![]));
    let scope = view.choose();
    view.key(BareKey::Enter);
    view.key(BareKey::Down);
    view.answer(scope, returned(list, "red: Saved", None));
    assert!(view.effects().1.is_empty());
    assert_eq!(view.highlighted().as_deref(), Some("green"));
    assert_says_once(&view.paint(), "red: Saved");
}

#[test]
fn enter_waits_for_the_rows_of_the_query_unless_another_key_follows() {
    for (follow, runs) in [(None, true), (Some(BareKey::Char('u')), false)] {
        let (mut view, _notifications, _) = list_of(&["red", "green", "blue"]);
        view.search("bl");
        view.key(BareKey::Enter);
        assert!(
            view.effects().1.is_empty(),
            "`red` does not answer the query"
        );
        if let Some(key) = follow {
            view.key(key);
        }
        let latest = view.reply(&["blue"]);
        let expected = runs.then(|| format!("blue#{latest}"));
        assert_eq!(view.effects().1, Vec::from_iter(expected));
    }
    // An error leaves nothing to choose.
    let (mut view, _notifications, _) = list_of(&["red"]);
    view.search("bl");
    view.key(BareKey::Enter);
    let scope = view.scope.clone();
    view.answer(scope, Err("Provider stopped".into()));
    assert_says_once(&view.paint(), "Provider stopped");
    assert!(view.effects().1.is_empty());
}

#[test]
fn enter_pressed_while_the_session_list_opens_chooses_its_best_match() {
    let mut view = SourceView::with_two_providers();
    view.open_sessions();
    view.discovered();
    view.type_text("wor");
    view.key(BareKey::Enter);
    let scope = view.answer_discovery();
    view.show_list(scope, vec![source_action("other", 0)]);
    view.discovered();
    let number = view.reply(&["work"]);
    assert_eq!(view.effects().1, [format!("work#{number}")]);
}

#[test]
fn enter_rejects_a_selected_status_action_before_discovery_refreshes() {
    let mut screen = screen();
    let bar = yinz_runtime::plugin_location::run_plugin_from_url("yinz:status-bar").unwrap();
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .new_tiled_pane(
            PaneId::Plugin(PluginId::new(50)),
            None,
            Some(Run::Plugin(RunPluginOrAlias::RunPlugin(bar))),
            false,
            false,
            true,
            Some(CLIENT),
            None,
            Some(true),
        )
        .unwrap();
    let mut view = SourceView::root(screen);
    view.reply(&["unique-build"]);
    view.type_text("unique-build");
    assert!(view.paint().contains("› unique-build"));

    // Hide the bar and press Enter without delivering another provider reply.
    view.screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .toggle_active_pane_no_ui_fullscreen(CLIENT);
    assert_eq!(view.enter(), None);
    assert!(view
        .paint()
        .contains("This status action is no longer available"));
}

#[test]
fn enter_at_the_root_waits_for_every_plugin() {
    let mut view = SourceView::closed(screen());
    view.register("one", "1");
    view.register("two", OTHER);
    view.screen.toggle_command_palette(CLIENT);
    let scopes: Vec<_> = view
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            Message::Discover { scope, .. } => Some(scope),
            _ => None,
        })
        .collect();
    let [first, second] = scopes.as_slice() else {
        panic!("expected two discoveries: {scopes:?}");
    };
    view.scope = first.clone();
    view.type_text("unique");
    view.screen
        .plugin_palette_instruction(yinz_bus::command_palette::Instruction::Discover {
            client: CLIENT,
            opening: first.opening,
            revision: first.revision + 1,
        });
    let frame = view.paint();
    assert_says_once(&frame, "Loading…");
    view.key(BareKey::Enter);
    let _ = view.messages();
    let answer = |scope: &Scope, id: &str| {
        (
            Scope {
                revision: scope.revision + 1,
                ..scope.clone()
            },
            Ok(Reply::Actions {
                actions: vec![source_action(id, 0)],
            }),
        )
    };
    let (scope, result) = answer(second, "unique-longer-name");
    view.answer(scope, result);
    assert!(view.effects().1.is_empty(), "a better match can follow");
    let (scope, result) = answer(first, "unique");
    view.answer(scope, result);
    assert_eq!(view.effects().1, ["unique#0"]);
}

#[test]
fn escape_leaves_a_page_that_is_refreshing() {
    let (mut view, _notifications, list) = list_of(&["red"]);
    view.choose_page(rows("Shades", &["dark"], Some("shades")));
    view.discovered();
    view.reply(&["dark"]);
    view.refresh();
    assert!(view.widget().pending());
    view.key(BareKey::Esc);
    assert_eq!(view.widget().view(), list, "one key goes back");
    let (released, _) = view.effects();
    assert!(released.contains(&"shades".to_owned()), "{released:?}");
}

#[test]
fn an_empty_list_loads_or_names_the_search_that_found_nothing() {
    let mut view = SourceView::open(screen());
    view.discovered();
    let frame = view.paint();
    assert_says_once(&frame, "Loading…");
    assert!(!frame.contains("Searching…"), "{frame}");
    view.reply(&[]);
    assert_says_once(&view.paint(), "No actions");
    view.search("font");
    assert_says_once(&view.paint(), "Loading…");
    view.reply(&[]);
    assert_says_once(&view.paint(), "No matches for \"font\"");
    // The refresh each second must not make the row flicker.
    view.refresh();
    let frame = view.paint();
    assert_says_once(&frame, "No matches for \"font\"");
    assert!(!frame.contains("Loading…"), "{frame}");

    // Rows that are on screen stay while the plugin looks for better ones.
    view.reply(&["font size"]);
    view.search(" s");
    let frame = view.paint();
    assert!(frame.contains("font size"), "{frame}");
    assert!(!frame.contains("Loading…"), "{frame}");
    assert_says_once(&frame, "Searching…");
}

#[test]
fn a_list_that_could_not_be_loaded_does_not_say_that_it_is_empty() {
    let mut view = SourceView::open(screen());
    view.discovered();
    let error = "config.kdl, line 3: Expected closing '}'";
    let not_loaded = "This list could not be loaded";
    view.answer(view.scope.clone(), Err(error.into()));
    let frame = view.paint();
    assert_says_once(&frame, not_loaded);
    assert_says_once(&frame, error);
    assert!(!frame.contains("No actions"), "{frame}");
    // The refresh each second must not make the row flicker.
    view.refresh();
    let frame = view.paint();
    assert_says_once(&frame, not_loaded);
    assert!(!frame.contains("Loading…"), "{frame}");

    view.search("font");
    assert_says_once(&view.paint(), "Loading…");
    view.answer(view.scope.clone(), Err(error.into()));
    let frame = view.paint();
    assert_says_once(&frame, not_loaded);
    assert!(!frame.contains("No matches"), "{frame}");

    view.refresh();
    view.reply(&["font size"]);
    let frame = view.paint();
    assert!(frame.contains("font size"), "{frame}");
    assert!(!frame.contains(not_loaded), "{frame}");
}

#[test]
fn the_root_says_once_that_a_search_found_nothing() {
    let mut view = SourceView::with_two_providers();
    view.screen.toggle_command_palette(CLIENT);
    view.type_text("zz-nothing");
    let messages = view.messages();
    let opening = messages
        .iter()
        .find_map(|message| match message {
            Message::Discover { scope, .. } => Some(scope.clone()),
            _ => None,
        })
        .unwrap();
    view.screen
        .plugin_palette_instruction(yinz_bus::command_palette::Instruction::Discover {
            client: CLIENT,
            opening: opening.opening,
            revision: opening.revision + 1,
        });
    assert_says_once(&view.paint(), "Loading…");
    for message in view.messages() {
        if let Message::Discover { scope, .. } = message {
            view.answer(scope, Ok(Reply::Actions { actions: vec![] }));
        }
    }
    let frame = view.paint();
    assert_says_once(&frame, "No matches for \"zz-nothing\"");
    assert!(!frame.contains("No actions"), "{frame}");
    assert!(!frame.contains("Loading…"), "{frame}");
}

#[test]
fn an_outside_click_keeps_a_page_with_unsaved_changes() {
    let outside = Position::new(0, 0);
    for (edited, running) in [(false, false), (true, false), (true, true)] {
        let (mut view, _notifications, list) = list_of(&["red"]);
        view.choose_page(form("Rename", vec![text_field("red")]));
        if edited {
            view.type_keys("dish");
        }
        if running {
            view.key(BareKey::Enter);
            view.choose();
        }
        let page = view.widget().view();
        let pane = view.screen.get_active_pane_id(&CLIENT);
        for event in [
            MouseEvent::new_left_press_event(outside),
            MouseEvent::new_left_release_event(outside),
        ] {
            view.screen.handle_mouse_event(event, CLIENT);
        }
        assert_eq!(view.is_open(), edited);
        assert_eq!(view.screen.get_active_pane_id(&CLIENT), pane);
        assert!(!view.screen.palette.palette_captures_mouse(CLIENT));
        if !edited {
            continue;
        }
        let frame = view.paint();
        assert!(frame.contains("Name: reddish"), "{frame}");
        assert_eq!(frame.contains("Esc to go back"), !running, "{frame}");
        if running {
            assert!(frame.contains("Working…"), "{frame}");
            continue;
        }
        assert_eq!(view.widget().view(), page);
        view.key(BareKey::Esc);
        assert_eq!(view.widget().view(), list);
    }
}

#[test]
fn buttons_run_on_a_click_and_not_after_a_drag() {
    let (mut view, _notifications, list) = list_of(&["red"]);
    view.pass(0);
    view.choose_page(confirmation("Delete red?"));
    let _ = view.messages();
    let start = palette_text_position(&mut view.screen, CLIENT, "Apply");
    let end = Position::new(start.line() as i32, (start.column() + 5) as u16);
    view.screen
        .handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
    assert!(view.effects().1.is_empty(), "a press can start a drag");
    view.screen
        .handle_mouse_event(MouseEvent::new_left_motion_event(end), CLIENT);
    view.screen
        .handle_mouse_event(MouseEvent::new_left_release_event(end), CLIENT);
    assert!(view.effects().1.is_empty());

    // Cancel goes back, and the list behind it asks for its rows again.
    view.click("Cancel");
    assert_eq!(view.widget().view(), list);
    view.discovered();
    view.reply(&["red"]);
    view.paint();

    // The highlighted row runs on a click, and so does the button of the page it opens.
    view.pass(500);
    view.click("red");
    let scope = view.executed().1;
    view.show(scope, confirmation("Delete red?"));
    view.paint();
    view.pass(500);
    view.click("Apply");
    assert_eq!(view.effects().1, ["Delete red?-form"]);
}

#[test]
fn a_double_click_does_not_act_on_the_page_that_it_opens() {
    let (mut view, _notifications, _) = list_of(&["red", "blue"]);
    view.pass(0);
    // The first click highlights a row. It opens nothing, so the next one counts at once.
    view.click("blue");
    assert!(view.effects().1.is_empty());
    let row = palette_text_position(&mut view.screen, CLIENT, "blue");
    view.click_at(row);
    let scope = view.executed().1;

    // The page appears long after the click. It gets the second click where its button is.
    view.pass(3_000);
    view.show(scope, confirmation("Delete blue?"));
    view.paint();
    let button = palette_text_position(&mut view.screen, CLIENT, "Apply");
    view.pass(499);
    view.click_at(button);
    assert!(view.effects().1.is_empty());
    // A release alone does not act later either.
    view.screen
        .handle_mouse_event(MouseEvent::new_left_press_event(button), CLIENT);
    view.pass(1);
    view.screen
        .handle_mouse_event(MouseEvent::new_left_release_event(button), CLIENT);
    assert!(view.effects().1.is_empty());
    view.click_at(button);
    assert_eq!(view.effects().1, ["Delete blue?-form"]);

    // A page that a click goes back to is a page that it opens.
    let (mut view, _notifications, _) = list_of(&["red", "blue"]);
    view.pass(0);
    view.choose_page(confirmation("Delete red?"));
    let _ = view.effects();
    view.click("Cancel");
    view.discovered();
    view.reply(&["red", "blue"]);
    view.paint();
    let _ = view.effects();
    view.click("red");
    assert!(view.effects().1.is_empty());
    // Keys act at once.
    view.key(BareKey::Enter);
    assert_eq!(view.effects().1.len(), 1);
}

#[test]
fn a_double_click_beside_the_smaller_page_that_it_opens_does_not_close_the_palette() {
    let names: Vec<_> = (0..8).map(|i| format!("row {i}")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let (mut view, _notifications, _) = list_of(&names);
    view.pass(0);
    let last = palette_text_position(&mut view.screen, CLIENT, "row 7");
    view.click_at(last);
    view.click_at(last);
    let scope = view.executed().1;
    view.show(scope, confirmation("Delete it?"));
    view.paint();
    view.click_at(last);
    assert!(view.screen.palette.command_palettes.contains_key(&CLIENT));
    view.pass(500);
    view.click_at(last);
    assert!(!view.screen.palette.command_palettes.contains_key(&CLIENT));
}

#[test]
fn a_click_after_a_page_opened_by_a_key_counts_at_once() {
    let (mut view, _notifications, _) = list_of(&["red"]);
    view.pass(0);
    view.choose_page(confirmation("Delete red?"));
    let _ = view.effects();
    view.click("Apply");
    assert_eq!(view.effects().1, ["Delete red?-form"]);
}
