use super::*;
use yinz_plugin_sdk::{
    json,
    protocol::encode_command,
    testing::{parent as plugin_parent, Harness},
    types::internal_ids::PluginId,
    v1::Value,
    Actor, Json,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

struct Browser {
    test: Harness<Strider>,
    size: (usize, usize),
}

/// One drawn line, read back from the frame.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    row: usize,
    text: String,
    selected: bool,
    highlights: Vec<usize>,
}

fn change(path: &str) -> PluginCommand {
    PluginCommand::ChangeHostFolder(path.into())
}

fn scan() -> PluginCommand {
    PluginCommand::ScanHostFolder("/host".into())
}

fn complete(result: Result<Option<&str>, &str>) -> PluginCommand {
    PluginCommand::Pick(PickCommand::Complete {
        result: result
            .map(|path| path.map(str::to_owned))
            .map_err(str::to_owned),
    })
}

fn opened(path: &str, cwd: Option<&str>) -> FileToOpen {
    FileToOpen {
        path: path.into(),
        line_number: None,
        cwd: cwd.map(PathBuf::from),
    }
}

fn open_terminal(path: &str) -> PluginCommand {
    PluginCommand::OpenTerminal(opened(path, None))
}

fn open_file(path: &str, cwd: &str) -> PluginCommand {
    PluginCommand::OpenFile(opened(path, Some(cwd)), BTreeMap::new())
}

fn result_message(plugin: u32, path: &str) -> PluginCommand {
    PluginCommand::MessageToPlugin(MessageToPlugin {
        destination_plugin_id: Some(PluginId::new(plugin)),
        message_name: "filepicker_result".into(),
        message_payload: Some(path.into()),
        message_args: BTreeMap::from([("request".into(), "abc".into())]),
        ..Default::default()
    })
}

fn subscribe() -> PluginCommand {
    PluginCommand::Subscribe(
        [
            EventType::Key,
            EventType::Mouse,
            EventType::CustomMessage,
            EventType::Timer,
            EventType::FileSystemUpdate,
            EventType::HostFolderChanged,
            EventType::PermissionRequestResult,
            EventType::ModeUpdate,
        ]
        .into(),
    )
}

fn subscribe_to_failures() -> PluginCommand {
    PluginCommand::Subscribe([EventType::FailedToChangeHostFolder].into())
}

fn ids() -> Json {
    json!({"plugin_id":1,"client_id":1,"yinz_pid":1234,"initial_cwd":"/work",
        "hostname":"host","host_id":"host-id","max_session_name_bytes":80})
}

/// Folders end in `/`. Files are one byte long.
fn listing(names: &[&str]) -> Event {
    let entry = |name: &&str| {
        let is_dir = name.ends_with('/');
        let metadata = FileMetadata {
            is_dir,
            is_file: !is_dir,
            len: u64::from(!is_dir),
            ..Default::default()
        };
        let path = format!("/host/{}", name.trim_end_matches('/'));
        (PathBuf::from(path), Some(metadata))
    };
    Event::FileSystemUpdate(names.iter().map(entry).collect())
}

fn usual_listing() -> Event {
    let Event::FileSystemUpdate(mut paths) =
        listing(&["zebra.txt", "docs/", "alpha.rs", ".env", "日本語.txt"])
    else {
        unreachable!()
    };
    paths[0].1.as_mut().unwrap().len = 1024;
    paths[2].1.as_mut().unwrap().len = 13000;
    let link = FileMetadata {
        is_dir: true,
        is_symlink: true,
        ..Default::default()
    };
    paths.push(("/host/link".into(), Some(link)));
    paths.push(("/host/unknown".into(), None));
    Event::FileSystemUpdate(paths)
}

fn changed(path: &str) -> Event {
    Event::HostFolderChanged(path.into())
}

fn refused_folder(reason: &str) -> Event {
    Event::FailedToChangeHostFolder(Some(reason.into()))
}

fn click(line: isize) -> Event {
    Event::Mouse(Mouse::LeftClick(line, 0))
}

fn hover(line: isize) -> Event {
    Event::Mouse(Mouse::Hover(line, 0))
}

fn scroll(down: bool) -> Event {
    Event::Mouse(if down {
        Mouse::ScrollDown(1)
    } else {
        Mouse::ScrollUp(1)
    })
}

fn filepicker(source: PipeSource, args: &[(&str, &str)], is_private: bool) -> PipeMessage {
    let mut message: PipeMessage = serde_json::from_value(json!({
        "source": "Keybind", "name": "filepicker", "payload": null, "args": {}, "is_private": true,
    }))
    .unwrap();
    message.source = source;
    message.is_private = is_private;
    message.args = args
        .iter()
        .map(|(key, value)| ((*key).into(), (*value).into()))
        .collect();
    message
}

fn configuration(values: &[(&str, &str)]) -> BTreeMap<String, String> {
    values
        .iter()
        .map(|(key, value)| ((*key).into(), (*value).into()))
        .collect()
}

impl Browser {
    fn new() -> Self {
        Self {
            test: Harness::start(Strider::default(), plugin_parent()).unwrap(),
            size: (20, 100),
        }
    }

    /// An ordinary browser whose first scan has not answered.
    fn open(values: &[(&str, &str)]) -> Self {
        let mut browser = Self::new();
        browser.reply("GetPluginIds".into(), ids());
        browser.accept([subscribe(), scan()]);
        browser.load(values);
        browser
    }

    fn listed() -> Self {
        let mut browser = Self::open(&[]);
        browser.event(usual_listing(), []);
        browser
    }

    /// A pick whose first folder has been requested.
    fn picking(options: Json, folder: &str) -> Self {
        let mut browser = Self::new();
        browser.reply("GetPluginIds".into(), ids());
        browser.accept([subscribe()]);
        browser.reply(
            json!({"Pick":"Request"}),
            json!({"options": options, "cwd": "/work"}),
        );
        browser.accept([subscribe_to_failures(), change(folder)]);
        browser.load(&[("structured_picker", "true"), ("shared", "true")]);
        browser
    }

    fn picked(options: Json) -> Self {
        let mut browser = Self::picking(options, "/work");
        browser.enter("/work", usual_listing());
        browser
    }

    fn load(&mut self, values: &[(&str, &str)]) {
        let configuration = configuration(values);
        assert!(Strider::pane(&configuration));
        self.test.load(CLIENT, configuration, false).unwrap();
        self.test.verify().unwrap();
    }

    fn reply(&mut self, command: Json, reply: Json) {
        self.test.expect_raw(command, Ok(reply));
    }

    fn accept(&mut self, commands: impl IntoIterator<Item = PluginCommand>) {
        for command in commands {
            if matches!(command, PluginCommand::Subscribe(_)) {
                self.test.expect(command, TypedReply::Unit(())).unwrap();
            } else {
                self.reply(encode_command(command).unwrap(), Json::Null);
            }
        }
    }

    fn refuse(&mut self, command: PluginCommand) {
        self.test.expect_refused(command, "denied").unwrap();
    }

    /// Deliver an event that must redraw and send exactly these commands.
    fn event(&mut self, event: Event, commands: impl IntoIterator<Item = PluginCommand>) {
        assert!(self.deliver(event.clone(), commands), "{event:?}");
    }

    /// Deliver an event that must change nothing.
    fn ignored(&mut self, event: Event) {
        let before = self.draw();
        assert!(!self.deliver(event.clone(), []), "{event:?}");
        assert_eq!(self.draw(), before, "{event:?}");
    }

    fn deliver(&mut self, event: Event, commands: impl IntoIterator<Item = PluginCommand>) -> bool {
        self.accept(commands);
        let done = self.test.update(CLIENT, event).unwrap();
        self.test.verify().unwrap();
        done.render_requested
    }

    fn key(&mut self, key: &str, commands: impl IntoIterator<Item = PluginCommand>) {
        self.event(Event::Key(key.parse().unwrap()), commands);
    }

    fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let key = KeyWithModifier::new(BareKey::Char(character));
            self.event(Event::Key(key), []);
        }
    }

    fn enter(&mut self, folder: &str, entries: Event) {
        self.event(changed(folder), [scan()]);
        self.event(entries, []);
    }

    fn pipe(&mut self, message: PipeMessage, commands: impl IntoIterator<Item = PluginCommand>) {
        self.accept(commands);
        let done = self.test.pipe(CLIENT, message).unwrap();
        self.test.verify().unwrap();
        assert!(done.render_requested);
    }

    fn draw(&mut self) -> Vec<Line> {
        let (rows, columns) = self.size;
        let done = self.test.render(CLIENT, rows, columns).unwrap();
        self.test.verify().unwrap();
        let Ok(Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        let mut lines = vec![];
        for component in frame.split_terminator("\u{1b}\\") {
            let (place, content) = component
                .strip_prefix("\u{1b}Pytext;")
                .unwrap()
                .split_once(';')
                .unwrap();
            let row = place.split('/').nth(1).unwrap().parse().unwrap();
            let selected = content.starts_with('x');
            let mut levels: Vec<_> = content.trim_start_matches('x').split('$').collect();
            let numbers = |text: &str| -> Vec<usize> {
                let parts = text.split(',').filter(|part| !part.is_empty());
                parts.map(|part| part.parse().unwrap()).collect()
            };
            let bytes = numbers(levels.pop().unwrap());
            let text = String::from_utf8(bytes.iter().map(|byte| *byte as u8).collect()).unwrap();
            let count = text.chars().count();
            let levels: Vec<_> = levels.iter().map(|level| numbers(level)).collect();
            assert!(row < rows, "{row} is outside {rows} rows");
            assert!(
                levels.iter().flatten().all(|index| *index < count),
                "{text}"
            );
            lines.push(Line {
                row,
                text,
                selected,
                highlights: levels.get(3).cloned().unwrap_or_default(),
            });
        }
        lines
    }

    fn resize(&mut self, rows: usize, columns: usize) -> Vec<Line> {
        self.size = (rows, columns);
        self.draw()
    }

    fn screen(&mut self) -> String {
        let lines: Vec<_> = self.draw().into_iter().map(|line| line.text).collect();
        lines.join("\n")
    }

    /// The first word of each list row, between the hint and the help.
    fn names(&mut self) -> Vec<String> {
        let hint = self
            .draw()
            .iter()
            .position(|line| line.text.starts_with("(<↓↑>"))
            .map_or(2, |index| index + 1);
        let last = self.size.0 - 1;
        self.draw()
            .into_iter()
            .skip(hint)
            .filter(|line| line.row < last)
            .map(|line| line.text.split("  ").next().unwrap().trim_end().to_owned())
            .collect()
    }

    fn selected(&mut self) -> Option<String> {
        let mut lines = self.draw().into_iter().filter(|line| line.selected);
        let line = lines.next();
        assert_eq!(lines.next(), None);
        line.map(|line| line.text.split("  ").next().unwrap().trim_end().to_owned())
    }

    fn shows(&mut self, text: &str) {
        let screen = self.screen();
        assert!(screen.contains(text), "missing {text:?} in\n{screen}");
    }

    fn path(&mut self) -> String {
        let line = self.draw().into_iter().find(|line| line.row == 1).unwrap();
        let path = line.text.strip_prefix("PATH: ").unwrap();
        path.split(" (").next().unwrap().to_owned()
    }

    /// Nothing may reach the host once the browser has answered or given up.
    fn assert_inert(&mut self) {
        for key in ["Enter", "Ctrl Enter", "Right", "Left", "a", "/", "Ctrl c"] {
            assert!(!self.deliver(Event::Key(key.parse().unwrap()), []), "{key}");
        }
        for event in [
            changed("/work"),
            usual_listing(),
            refused_folder("late"),
            hover(4),
            click(4),
            click(4),
            scroll(true),
        ] {
            assert!(!self.deliver(event.clone(), []), "{event:?}");
        }
        let message = filepicker(PipeSource::Cli("late".into()), &[], true);
        assert!(!self.test.pipe(CLIENT, message).unwrap().render_requested);
        self.test.verify().unwrap();
    }
}

#[test]
fn opens_the_initial_or_the_callers_folder() {
    let mut browser = Browser::open(&[("caller_cwd", "/work")]);
    browser.event(usual_listing(), []);
    assert_eq!(browser.path(), "/work");

    let mut browser = Browser::new();
    browser.reply("GetPluginIds".into(), ids());
    browser.accept([subscribe(), change("/elsewhere")]);
    browser.load(&[("caller_cwd", "/elsewhere")]);
    browser.enter("/elsewhere", listing(&["found"]));
    assert_eq!(browser.path(), "/elsewhere");
    assert_eq!(browser.names(), ["found"]);

    // The host still has the initial folder after refusing the caller's.
    let mut browser = Browser::new();
    browser.reply("GetPluginIds".into(), ids());
    browser.accept([subscribe()]);
    browser.refuse(change("/elsewhere"));
    browser.accept([scan()]);
    browser.load(&[("caller_cwd", "/elsewhere")]);
    browser.event(usual_listing(), []);
    assert_eq!(browser.path(), "/work");
}

#[test]
fn refused_ordinary_setup_is_inert() {
    let mut browser = Browser::new();
    browser.refuse(PluginCommand::GetPluginIds);
    browser.load(&[]);
    browser.assert_inert();
    browser.shows("denied");
}

#[test]
fn lists_folders_first_and_hides_dotfiles_and_symlinks() {
    let mut browser = Browser::listed();
    assert_eq!(
        browser.names(),
        ["docs/", "alpha.rs", "unknown", "zebra.txt", "日本語.txt"]
    );
    browser.shows(" 13 kB");
    browser.shows(" 1.02 kB");

    let mut browser = Browser::open(&[("show_hidden_files", "true")]);
    browser.event(usual_listing(), []);
    assert!(browser.names().contains(&".env".into()));
    browser.key("Ctrl e", [change("/work")]);
    browser.enter("/work", usual_listing());
    assert!(!browser.names().contains(&".env".into()));
}

#[test]
fn keys_visit_folders_and_open_the_current_one() {
    let mut browser = Browser::listed();
    browser.key("Up", []);
    assert_eq!(browser.selected(), None);
    browser.key("Down", []);
    assert_eq!(browser.selected().as_deref(), Some("docs/"));
    browser.key("Right", [change("/work/docs")]);
    assert_eq!(browser.path(), "/work/docs");
    assert_eq!(browser.selected(), None);
    assert!(browser.names().is_empty());
    browser.enter("/work/docs", listing(&["guide.md"]));
    assert_eq!(browser.selected(), None);
    browser.key("Enter", [open_terminal("/work/docs")]);
    browser.key("Backspace", [change("/work")]);
    browser.type_text(".");
    browser.key(".", [change("/")]);
    browser.key("/", [change("/work")]);
    browser.enter("/work", usual_listing());
    browser.key("Down", []);
    browser.key("Esc", []);
    assert_eq!(browser.selected(), None);
    browser.key("Enter", [open_terminal("/work")]);
    for key in ["Alt a", "Shift Enter", "Ctrl x", "PageDown"] {
        browser.ignored(Event::Key(key.parse().unwrap()));
    }
}

#[test]
fn the_root_is_its_own_parent() {
    let mut browser = Browser::listed();
    browser.key("Left", [change("/")]);
    browser.enter("/", listing(&["work/"]));
    for key in ["Left", "Backspace"] {
        browser.key(key, [change("/")]);
        browser.enter("/", listing(&["work/"]));
        assert_eq!(browser.path(), "/");
        assert_eq!(browser.names(), ["work/"]);
    }
    browser.key("Down", []);
    browser.key("Enter", [change("/work")]);

    assert_eq!(parent("/a.txt"), "/");
    assert_eq!(parent("/a//b/"), "/a");
    assert_eq!(parent("a/b"), "a");
}

#[test]
fn an_empty_folder_opens_itself() {
    let mut browser = Browser::open(&[]);
    browser.event(listing(&[]), []);
    assert!(browser.names().is_empty());
    browser.ignored(click(4));
    browser.ignored(hover(4));
    browser.key("Down", []);
    assert_eq!(browser.selected(), None);
    browser.key("Enter", [open_terminal("/work")]);
    browser.type_text("a");
    browser.key("Enter", [open_terminal("/work")]);
    browser.shows("FIND: _");
}

#[test]
fn searches_by_name_and_edits_unicode() {
    let mut browser = Browser::listed();
    let all_entries = browser.names();
    for chord in ["Esc", "Ctrl c"] {
        browser.type_text("日本");
        browser.key("Backspace", []);
        browser.shows("FIND: 日_");
        assert_eq!(browser.names(), ["日本語.txt"]);
        browser.key(chord, []);
        browser.shows("FIND: _");
        assert_eq!(browser.names(), all_entries);
    }
    assert!(!browser.deliver(Event::Key("Ctrl c".parse().unwrap()), [change("/")]));

    let mut browser = Browser::listed();
    browser.type_text("ars");
    assert_eq!(browser.names(), ["alpha.rs"]);
    let found = browser
        .draw()
        .into_iter()
        .find(|line| line.row == 4)
        .unwrap();
    assert_eq!(found.highlights, [0, 6, 7]);
    browser.key("Tab", [open_file("/work/alpha.rs", "/work")]);
    browser.shows("FIND: _");
    browser.shows("Open in editor");
    // The folder of an opened file is one step back.
    browser.key("Left", [change("/work")]);
}

#[test]
fn searches_accept_the_character_produced_by_shifted_keys() {
    let mut browser = Browser::open(&[]);
    browser.event(listing(&["A_B", "other"]), []);
    for character in ['/', '.', '.'] {
        let key = KeyWithModifier::new(BareKey::Char(character)).with_shift_modifier();
        browser.ignored(Event::Key(key));
    }
    for character in ['A', '_'] {
        let key = KeyWithModifier::new(BareKey::Char(character)).with_shift_modifier();
        browser.event(Event::Key(key), []);
    }
    browser.ignored(Event::Key("Shift Enter".parse().unwrap()));
    browser.ignored(Event::Key("Ctrl Shift a".parse().unwrap()));
    browser.shows("FIND: A__");
    assert_eq!(browser.names(), ["A_B"]);
    browser.key("Enter", [open_file("/work/A_B", "/work")]);
}

#[test]
fn the_pointer_works_after_ctrl_c_clears_a_search() {
    for mut browser in [Browser::listed(), Browser::picked(json!({"kind": "file"}))] {
        browser.type_text("alpha");
        assert_eq!(browser.names(), ["alpha.rs"]);
        // The pointer selects drawn rows, so it works again only once the full list is drawn.
        browser.key("Ctrl c", []);
        browser.shows("FIND: _");
        let names = browser.names();
        assert_eq!(names[..2], ["docs/", "alpha.rs"]);
        browser.event(hover(5), []);
        assert_eq!(browser.selected().as_deref(), Some("alpha.rs"));
        browser.event(click(4), []);
        assert_eq!(browser.selected().as_deref(), Some("docs/"));
        browser.event(click(4), [change("/work/docs")]);
    }
}

#[test]
fn search_results_stay_until_the_next_edit_or_rescan() {
    let mut browser = Browser::listed();
    browser.type_text("txt");
    browser.key("Down", []);
    browser.key("Down", []);
    let before = (browser.names(), browser.selected());
    assert_eq!(before.0.len(), 2);
    browser.event(listing(&["new.txt"]), [scan()]);
    assert_eq!((browser.names(), browser.selected()), before);
    browser.key("Backspace", []);
    assert_eq!(browser.names(), ["new.txt"]);
    browser.key("Esc", []);
    browser.key("Down", []);
    browser.key("Down", []);
    assert_eq!(browser.selected().as_deref(), Some("new.txt"));
}

#[test]
fn a_search_typed_before_the_listing_finds_names_when_it_arrives() {
    let mut browser = Browser::listed();
    browser.key("Down", []);
    browser.key("Right", [change("/work/docs")]);
    browser.type_text("gu");
    browser.event(changed("/work/docs"), [scan()]);
    browser.type_text("i");
    assert!(browser.names().is_empty());
    browser.event(listing(&["guide.md", "other.md"]), []);
    browser.type_text("de");
    assert_eq!(browser.names(), ["guide.md"]);
    browser.key("Enter", [open_file("/work/docs/guide.md", "/work/docs")]);
}

#[test]
fn refusing_an_editor_keeps_the_list_available_for_another_choice() {
    let mut browser = Browser::listed();
    browser.type_text("alpha");
    browser.refuse(open_file("/work/alpha.rs", "/work"));
    browser.key("Enter", []);
    browser.shows("denied");
    browser.shows("FIND: alpha_");
    assert_eq!(browser.path(), "/work");
    assert_eq!(browser.selected().as_deref(), Some("alpha.rs"));
    browser.key("Esc", []);
    browser.type_text("zebra");
    browser.key("Enter", [open_file("/work/zebra.txt", "/work")]);
    assert_eq!(browser.path(), "/work/zebra.txt");
    assert!(!browser.screen().contains("denied"));
}

#[test]
fn close_on_selection_replaces_the_browser_every_time() {
    let mut browser = Browser::open(&[("close_on_selection", "true")]);
    let terminal = || PluginCommand::OpenTerminalInPlaceOfPlugin(opened("/work", None), true);
    browser.key("Enter", [terminal()]);
    browser.key("Enter", [terminal()]);

    let mut browser = Browser::open(&[]);
    let args = [("open_directly", "true")];
    browser.pipe(
        filepicker(PipeSource::Plugin(PluginId::new(3)), &args, true),
        [],
    );
    browser.event(usual_listing(), []);
    browser.type_text("alpha");
    let file = opened("/work/alpha.rs", Some("/work"));
    browser.key(
        "Enter",
        [PluginCommand::OpenFileInPlaceOfPlugin(
            file,
            true,
            BTreeMap::new(),
        )],
    );
}

#[test]
fn a_plugin_that_asks_for_a_path_is_answered_once() {
    let mut browser = Browser::listed();
    let caller = || PipeSource::Plugin(PluginId::new(9));
    let public = filepicker(caller(), &[], false);
    assert!(!browser.test.pipe(CLIENT, public).unwrap().render_requested);
    browser.shows("Open terminal here");
    browser.pipe(filepicker(caller(), &[("request", "abc")], true), []);
    browser.shows("(<ENTER> - Select)");
    browser.type_text("alpha");
    // A refused message keeps the browser open, so the caller can still get its path.
    browser.refuse(result_message(9, "/work/alpha.rs"));
    browser.key("Enter", []);
    browser.shows("denied");
    assert_eq!(browser.selected().as_deref(), Some("alpha.rs"));
    browser.key(
        "Enter",
        [
            result_message(9, "/work/alpha.rs"),
            PluginCommand::CloseSelf,
        ],
    );
    browser.assert_inert();
}

#[test]
fn closing_a_picker_can_be_retried_without_sending_a_second_answer() {
    let mut browser = Browser::listed();
    let caller = PipeSource::Plugin(PluginId::new(9));
    browser.pipe(filepicker(caller, &[("request", "abc")], true), []);
    browser.type_text("alpha");
    browser.accept([result_message(9, "/work/alpha.rs")]);
    browser.refuse(PluginCommand::CloseSelf);
    browser.key("Enter", []);
    browser.shows("Esc to retry closing");
    browser.assert_inert();
    browser.key("Esc", [PluginCommand::CloseSelf]);
    browser.ignored(Event::Key("Esc".parse().unwrap()));
}

#[test]
fn a_command_line_that_asks_for_a_path_is_always_unblocked() {
    let pipe = || "pipe-id".to_owned();
    for output_refused in [false, true] {
        let mut browser = Browser::open(&[]);
        browser.pipe(
            filepicker(PipeSource::Cli(pipe()), &[], true),
            [PluginCommand::BlockCliPipeInput(pipe())],
        );
        let output = PluginCommand::CliPipeOutput(pipe(), "/work".into());
        if output_refused {
            browser.refuse(output);
        } else {
            browser.accept([output]);
        }
        browser.key(
            "Enter",
            [
                PluginCommand::UnblockCliPipeInput(pipe()),
                PluginCommand::CloseSelf,
            ],
        );
        browser.assert_inert();
    }
}

#[test]
fn a_refused_folder_change_keeps_the_folder_listing_and_selection() {
    let mut browser = Browser::listed();
    browser.key("Down", []);
    let before = browser.draw();
    for (key, folder) in [
        ("Right", "/work/docs"),
        ("Left", "/"),
        ("/", "/work"),
        ("Ctrl e", "/work"),
    ] {
        browser.refuse(change(folder));
        browser.key(key, []);
        assert_eq!(browser.draw(), before, "{key}");
    }
    browser.type_text(".");
    let before = browser.draw();
    browser.refuse(change("/"));
    browser.key(".", []);
    assert_eq!(browser.draw(), before);
    // A refused scan is not waited for, so the next answer is checked.
    browser.key("Esc", []);
    browser.key("Left", [change("/")]);
    browser.refuse(scan());
    browser.event(changed("/"), []);
    browser.event(listing(&["work/"]), [scan()]);
}

#[test]
fn a_folder_that_fails_to_open_stays_empty_until_left() {
    let mut browser = Browser::listed();
    browser.key("Down", []);
    browser.key("Right", [change("/work/docs")]);
    browser.ignored(refused_folder("gone"));
    browser.ignored(listing(&["late"]));
    assert!(browser.names().is_empty());
    browser.key("Left", [change("/work")]);
    browser.enter("/work", usual_listing());
    assert_eq!(browser.names().len(), 5);
}

#[test]
fn listings_from_an_earlier_folder_are_ignored_or_corrected() {
    // The first scan answers after the folder changed.
    let mut browser = Browser::open(&[]);
    browser.key("Left", [change("/")]);
    browser.ignored(listing(&["late"]));
    browser.ignored(changed("/elsewhere"));
    browser.event(changed("/"), [scan()]);
    browser.event(listing(&["late"]), []);
    assert_eq!(browser.names(), ["late"]);
    // Both answers have arrived and either may be the last, so the folder is read again.
    browser.event(listing(&["work/"]), [scan()]);
    assert_eq!(browser.names(), ["work/"]);
    browser.key("Down", []);
    browser.event(listing(&["work/"]), []);
    assert_eq!(browser.selected(), None);
    // Nothing is outstanding and nothing more is sent.
    assert_eq!(browser.names(), ["work/"]);
}

#[test]
fn a_scan_that_never_answers_does_not_hide_a_later_stale_listing() {
    // An unreadable folder between two others.
    let mut browser = Browser::listed();
    browser.key("Down", []);
    browser.key("Right", [change("/work/docs")]);
    browser.event(changed("/work/docs"), [scan()]);
    browser.key("Left", [change("/work")]);
    browser.enter("/work", usual_listing());
    browser.event(listing(&["late"]), [scan()]);
    browser.event(usual_listing(), []);
    assert_eq!(browser.names().len(), 5);
}

#[test]
fn toggling_hidden_after_opening_a_file_scans_its_folder() {
    let mut browser = Browser::listed();
    browser.type_text("alpha");
    browser.key("Enter", [open_file("/work/alpha.rs", "/work")]);
    browser.ignored(listing(&["late"]));
    browser.key("Ctrl e", [change("/work")]);
    browser.enter("/work", usual_listing());
    assert_eq!(browser.path(), "/work");
    assert!(browser.names().contains(&".env".into()));
    browser.event(listing(&["late"]), [scan()]);
    browser.event(usual_listing(), []);
    assert_eq!(browser.names().len(), 6, "hidden files are shown");
}

#[test]
fn a_repeated_folder_change_restarts_the_stale_check() {
    // Ctrl+E, Left and / are pressed before the host confirms any of them. Its first confirmation
    // of /work arrives while it is already in /, so that scan reads /.
    for stale_last in [false, true] {
        let mut browser = Browser::listed();
        browser.key("Ctrl e", [change("/work")]);
        browser.key("Left", [change("/")]);
        browser.key("/", [change("/work")]);
        browser.event(changed("/work"), [scan()]);
        browser.ignored(changed("/"));
        browser.event(changed("/work"), [scan()]);
        let (own, other) = (listing(&["mine"]), listing(&["other"]));
        let (first, last) = if stale_last {
            (own, other)
        } else {
            (other, own)
        };
        browser.event(first, []);
        browser.type_text("o");
        browser.event(last, [scan()]);
        browser.event(listing(&["mine"]), []);
        assert!(
            browser.names().is_empty(),
            "'o' matches only the other folder"
        );
        browser.key("Esc", []);
        assert_eq!(browser.names(), ["mine"]);
    }

    // The first listing may have been searched before the second confirmation.
    let mut browser = Browser::listed();
    browser.key("Ctrl e", [change("/work")]);
    browser.key("Ctrl e", [change("/work")]);
    browser.event(changed("/work"), [scan()]);
    browser.event(listing(&["other"]), []);
    browser.type_text("o");
    browser.event(changed("/work"), [scan()]);
    browser.event(listing(&["one", "two"]), []);
    assert_eq!(browser.names(), ["one", "two"]);
}

#[test]
fn a_stale_search_cannot_open_or_answer_until_the_rescan() {
    for picker in [false, true] {
        let mut browser = Browser::open(&[]);
        if picker {
            let caller = PipeSource::Plugin(PluginId::new(9));
            browser.pipe(filepicker(caller, &[("request", "abc")], true), []);
        }
        browser.key("Left", [change("/")]);
        browser.event(changed("/"), [scan()]);
        browser.type_text("txt");
        browser.event(listing(&["stale.txt"]), []);
        assert_eq!(browser.selected().as_deref(), Some("stale.txt"));
        browser.reply(
            json!({"FsMetadata": {"path": "/host/stale.txt", "follow_symlinks": false}}),
            Json::Null,
        );
        browser.key("Enter", []);
        browser.event(listing(&["fresh.txt"]), [scan()]);
        browser.shows("Refreshing /");
        browser.key("Enter", []);
        browser.event(click(4), []);
        browser.event(listing(&["fresh.txt"]), []);
        assert_eq!(browser.selected().as_deref(), Some("fresh.txt"));
        assert!(!browser.screen().contains("Refreshing"));
        if picker {
            browser.key(
                "Enter",
                [result_message(9, "/fresh.txt"), PluginCommand::CloseSelf],
            );
        } else {
            browser.key("Enter", [open_file("/fresh.txt", "/")]);
        }
    }
}

#[test]
fn an_overlapping_scan_allows_only_a_verified_first_match() {
    let mut browser = Browser::open(&[]);
    browser.key("Left", [change("/")]);
    browser.event(changed("/"), [scan()]);
    browser.type_text("txt");
    browser.event(listing(&["fresh.txt"]), []);
    let command = PluginCommand::FsMetadata {
        path: "/host/fresh.txt".into(),
        follow_symlinks: false,
    };
    browser.refuse(command.clone());
    browser.key("Enter", []);
    for (is_dir, is_symlink) in [(true, false), (false, true), (false, false)] {
        let metadata = FileMetadata {
            is_dir,
            is_symlink,
            is_file: !is_dir && !is_symlink,
            len: 1,
        };
        browser
            .test
            .expect(command.clone(), TypedReply::FsMetadata(Some(metadata)))
            .unwrap();
        let valid = !is_dir && !is_symlink;
        browser.key("Enter", valid.then(|| open_file("/fresh.txt", "/")));
    }
}

#[test]
fn a_refused_rescan_keeps_stale_results_inactive() {
    let mut browser = Browser::listed();
    browser.type_text("txt");
    browser.refuse(scan());
    browser.event(listing(&["new.txt"]), []);
    browser.shows("Refresh failed /work");
    browser.key("Enter", []);
    browser.key("Left", [change("/")]);
    browser.enter("/", listing(&["work/"]));
    browser.key("Enter", [open_terminal("/")]);
}

/// Every order in which up to four late answers and the folder's own answers can arrive.
#[test]
fn every_arrival_order_ends_on_the_folders_own_listing() {
    fn arrive(order: &[bool], late: usize, orders: &mut usize) {
        let mut browser = Browser::open(&[]);
        browser.key("Left", [change("/")]);
        browser.event(changed("/"), [scan()]);
        browser.type_text("e");
        let (mut scans, mut own, mut waiting) = (1, 0, 1);
        for fresh in order {
            let rescan = waiting == 0;
            let name = if *fresh { "fresh" } else { "stale" };
            browser.event(listing(&[name]), rescan.then(scan));
            assert_eq!(browser.names().len(), 1);
            own += usize::from(*fresh);
            if rescan {
                (scans, waiting) = (scans + 1, 1);
            } else {
                waiting -= 1;
            }
        }
        let late_left = late - (order.len() - own);
        if late_left == 0 && own == scans {
            *orders += 1;
            assert_eq!(browser.names(), ["fresh"], "{order:?}");
            browser.key("Esc", []);
            assert_eq!(browser.names(), ["fresh"], "{order:?}");
            assert!(scans <= 1 + late, "{order:?} used {scans} scans");
            return;
        }
        for fresh in [false, true] {
            if if fresh { own < scans } else { late_left > 0 } {
                arrive(&[order, &[fresh]].concat(), late, orders);
            }
        }
    }
    let mut orders = 0;
    for late in 0..=4 {
        arrive(&[], late, &mut orders);
    }
    assert!(orders > 50, "{orders}");
}

#[test]
fn the_pointer_selects_the_row_under_it() {
    let names: Vec<_> = (0..20).map(|n| format!("file{n:02}.txt")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    // Both layouts have three list rows.
    for (structured, rows) in [(false, 10), (true, 8)] {
        for line in 4..7 {
            for pointer in [hover(line), click(line)] {
                let mut browser = if structured {
                    let mut pick = Browser::picking(json!({"kind":"file"}), "/work");
                    pick.event(changed("/work"), [scan()]);
                    pick
                } else {
                    Browser::open(&[])
                };
                browser.event(listing(&names), []);
                // The new list has not been drawn yet.
                assert!(!browser.deliver(pointer.clone(), []));
                browser.resize(rows, 80);
                for outside in [-1, 0, 3, 7, 9, 40] {
                    browser.ignored(click(outside));
                    browser.ignored(hover(outside));
                }
                for _ in 0..12 {
                    browser.event(scroll(true), []);
                }
                assert_eq!(browser.names(), ["file10.txt", "file11.txt", "file12.txt"]);
                // Select the last row, so that no click lands on the selection.
                browser.event(scroll(true), []);
                browser.event(scroll(false), []);
                browser.event(scroll(false), []);
                assert_eq!(browser.selected().as_deref(), Some("file10.txt"));
                let shown = browser.names();
                let under = &shown[line as usize - 4];
                if browser.selected().as_ref() != Some(under) {
                    browser.event(pointer.clone(), []);
                }
                assert_eq!(browser.selected().as_ref(), Some(under), "{pointer:?}");
            }
        }
    }
}

#[test]
fn a_second_click_opens_the_row_before_and_after_a_resize() {
    let mut browser = Browser::listed();
    browser.draw();
    browser.event(click(5), []);
    assert_eq!(browser.selected().as_deref(), Some("alpha.rs"));
    browser.resize(8, 40);
    assert_eq!(browser.names(), ["alpha.rs"]);
    browser.ignored(click(5));
    browser.event(click(4), [open_file("/work/alpha.rs", "/work")]);

    let mut browser = Browser::listed();
    browser.draw();
    browser.event(hover(4), []);
    browser.draw();
    browser.event(click(4), [change("/work/docs")]);
}

#[test]
fn tiny_and_empty_panes_draw_within_their_bounds() {
    let mut ordinary = Browser::new();
    ordinary.reply("GetPluginIds".into(), ids());
    ordinary.accept([subscribe(), change("/長いパス/フォルダー/資料")]);
    ordinary.load(&[("caller_cwd", "/長いパス/フォルダー/資料")]);
    ordinary.enter("/長いパス/フォルダー/資料", usual_listing());
    let picks = [json!({"kind":"file"}), json!({"kind":"directory"})].map(Browser::picked);
    for mut browser in std::iter::once(ordinary).chain(picks) {
        browser.type_text("txt日");
        for rows in [0, 1, 2, 3, 4, 5, 6, 7, 8, 20] {
            for columns in [0, 1, 4, 10, 26, 57, 79, 100] {
                let lines = browser.resize(rows, columns);
                if rows == 0 || columns == 0 {
                    assert!(lines.is_empty());
                    assert!(!browser.deliver(click(0), []));
                    continue;
                }
                let mut drawn: Vec<_> = lines.iter().map(|line| line.row).collect();
                drawn.dedup();
                assert_eq!(drawn.len(), lines.len(), "{rows}x{columns}: {lines:?}");
                let label = &lines[0].text[..lines[0].text.len().min(6)];
                assert_eq!(label, &"FIND: "[..columns.min(6)]);
                if columns > 10 {
                    assert!(lines[0].text.ends_with("日_"));
                    assert!(width(&lines[0].text) <= columns);
                }
            }
        }
    }
}

#[test]
fn folders_that_share_a_name_with_the_plugins_own_open_the_real_ones() {
    for (folder, sent) in [
        ("/tmp/work", "/../tmp/work"),
        ("/data", "/../data"),
        ("/cache/a", "/../cache/a"),
        ("/host", "/../host"),
        ("/tmpfiles", "/tmpfiles"),
        ("/home/tmp", "/home/tmp"),
    ] {
        let mut browser = Browser::new();
        browser.reply("GetPluginIds".into(), ids());
        browser.accept([subscribe(), change(folder)]);
        browser.load(&[("caller_cwd", folder)]);
        browser.enter(folder, listing(&["a.txt"]));
        browser.deliver(Event::Key("Enter".parse().unwrap()), [open_terminal(sent)]);
        browser.key("Down", []);
        browser.key("Enter", [open_file(&format!("{sent}/a.txt"), sent)]);
    }
}

#[test]
fn names_draw_as_one_safe_line_but_open_the_original_path() {
    let name = "new\nline\t\u{1b}[31me\u{301}日.txt";
    let mut browser = Browser::open(&[]);
    browser.event(listing(&[name, "other"]), []);
    browser.shows("new line    [31me\u{301}日.txt");
    for columns in [8, 12, 20] {
        browser.resize(20, columns);
        assert!(!browser.screen().contains(['\u{1b}', '\t']));
    }
    // The control characters are not drawn, so the highlight must not count them.
    browser.type_text("日");
    let found = browser.resize(20, 80)[3].clone();
    let highlighted = found.text.chars().nth(found.highlights[0]);
    assert_eq!(highlighted, Some('日'));
    let path = format!("/work/{name}");
    browser.key("Enter", [open_file(&path, "/work")]);

    let mut browser = Browser::open(&[]);
    browser.event(listing(&["a\nb/"]), []);
    browser.key("Down", []);
    browser.key("Enter", [change("/work/a\nb")]);
    browser.shows("PATH: /work/a b ");
}

#[test]
fn long_paths_and_sizes_are_shortened() {
    assert_eq!(shorten("/work/long/日本語/e", 13), "/w/l/日本語/e");
    assert_eq!(shorten("/work/long/日本語", 0), "/w/l/日");
    assert_eq!(shorten("/", 0), "/");
    for (bytes, text) in [
        (0, "0 B"),
        (999, "999 B"),
        (1000, "1 kB"),
        (1024, "1.02 kB"),
        (1500, "1.5 kB"),
        (100_000, "100 kB"),
        (1_234_567, "1.23 MB"),
        (u64::MAX, "18.45 EB"),
    ] {
        assert_eq!(readable_size(bytes), text);
    }
}

#[test]
fn a_folder_pick_browses_then_selects_the_current_folder() {
    let options = json!({"kind":"directory","roots":["docs"]});
    let mut browser = Browser::picking(options, "/work/docs");
    // The host reports the resolved folder.
    browser.enter("/real/docs", usual_listing());
    assert_eq!(browser.names(), ["docs/"]);
    browser.shows("Ctrl+Enter: select folder");
    browser.key("Enter", []);
    browser.key("Down", []);
    browser.key("Enter", [change("/real/docs/docs")]);
    // Nothing is accepted until the new folder is listed.
    for event in [
        Event::Key("Enter".parse().unwrap()),
        Event::Key("Ctrl Enter".parse().unwrap()),
        click(4),
        scroll(true),
    ] {
        browser.ignored(event);
    }
    browser.enter("/real/docs/docs", usual_listing());
    browser.type_text("docs");
    browser.key("Ctrl Enter", [complete(Ok(Some("/real/docs/docs")))]);
    browser.assert_inert();
}

#[test]
fn slash_returns_to_the_resolved_start_of_a_structured_pick() {
    let options = json!({"kind":"directory","roots":["docs"]});
    let mut browser = Browser::picking(options, "/work/docs");
    browser.enter("/real/docs", listing(&["sub/"]));
    browser.key("Down", []);
    browser.key("Enter", [change("/real/docs/sub")]);
    browser.enter("/real/docs/sub", listing(&[]));
    browser.key("/", [change("/real/docs")]);
    browser.enter("/real/docs", listing(&["sub/"]));
    browser.key("Ctrl Enter", [complete(Ok(Some("/real/docs")))]);
}

#[test]
fn a_file_pick_filters_extensions_and_searches_each_listing_again() {
    let mut browser = Browser::picked(json!({"kind":"file","extensions":["RS"]}));
    assert_eq!(browser.names(), ["docs/", "alpha.rs"]);
    browser.ignored(Event::Key("Ctrl Enter".parse().unwrap()));
    browser.type_text("alpha");
    browser.event(listing(&["alphabet.rs"]), []);
    // A refused answer leaves the pick open for another try.
    browser.refuse(complete(Ok(Some("/work/alphabet.rs"))));
    browser.key("Enter", []);
    browser.shows("denied");
    assert_eq!(browser.selected().as_deref(), Some("alphabet.rs"));
    browser.key("Enter", [complete(Ok(Some("/work/alphabet.rs")))]);
    browser.assert_inert();

    for options in [
        json!({"kind":"file"}),
        json!({"kind":"file","extensions":[]}),
    ] {
        assert_eq!(Browser::picked(options).names().len(), 5);
    }
}

#[test]
fn a_pick_is_cancelled_while_loading_searching_or_browsing() {
    for typed in [None, Some("docs"), Some("")] {
        let mut browser = Browser::picking(json!({"kind":"directory"}), "/work");
        if let Some(search) = typed {
            browser.enter("/work", usual_listing());
            browser.type_text(search);
        }
        browser.key("Esc", [complete(Ok(None))]);
        browser.assert_inert();
    }
}

#[test]
fn a_refused_refresh_does_not_consume_the_hidden_file_toggle() {
    let mut browser = Browser::picked(json!({"kind":"file"}));
    assert!(!browser.names().contains(&".env".into()));
    browser.key("Ctrl e", [change("/work")]);
    browser.event(refused_folder("Temporarily unavailable"), []);
    browser.shows("Temporarily unavailable");
    assert!(!browser.names().contains(&".env".into()));
    browser.key("Ctrl e", [change("/work")]);
    browser.enter("/work", usual_listing());
    assert!(browser.names().contains(&".env".into()));
}

#[test]
fn a_pick_shows_hidden_files_and_keeps_its_folder_when_another_fails() {
    let mut browser = Browser::picked(json!({"kind":"file","hidden":true}));
    assert!(browser.names().contains(&".env".into()));
    browser.key("Ctrl e", [change("/work")]);
    browser.enter("/work", usual_listing());
    let names = browser.names();
    assert!(!names.contains(&".env".into()));
    browser.key("Down", []);
    browser.key("Enter", [change("/work/docs")]);
    browser.event(refused_folder("Permission denied"), []);
    browser.shows("Permission denied");
    assert_eq!((browser.path(), browser.names()), ("/work".into(), names));
    // The next change clears the reason. The host can also refuse it outright.
    browser.key("Enter", [change("/work/docs")]);
    assert!(!browser.screen().contains("Permission denied"));
    browser.event(Event::FailedToChangeHostFolder(None), []);
    browser.shows("Cannot read directory");
    browser.refuse(change("/"));
    browser.key("Left", []);
    browser.shows("denied");
    browser.key("Left", [change("/")]);
    browser.refuse(scan());
    browser.event(changed("/"), []);
    browser.shows("denied");
    browser.key("Esc", [complete(Ok(None))]);
}

#[test]
fn a_short_pick_keeps_the_visible_entry_clickable() {
    let mut browser = Browser::picking(json!({"kind":"directory"}), "/work");
    browser.enter("/work", listing(&["first/", "second/"]));
    browser.resize(18, 80);
    assert_eq!(browser.names(), ["first/", "second/"]);
    // A framed picker in a 40x12 terminal has four content rows.
    browser.resize(4, 30);
    browser.shows("Ctrl+Enter");
    assert_eq!(browser.names(), ["first/"]);
    browser.key("Down", []);
    browser.key("Down", []);
    assert_eq!(browser.names(), ["second/"]);
    for line in [0, 1, 3] {
        browser.ignored(click(line));
    }
    browser.event(click(2), [change("/work/second")]);
}

#[test]
fn a_pick_whose_first_folder_fails_returns_the_reason() {
    let options = json!({"kind":"directory","roots":["/missing"]});
    let mut browser = Browser::picking(options, "/missing");
    let failed = complete(Err("Folder does not exist"));
    browser.event(refused_folder("Folder does not exist"), [failed]);
    browser.assert_inert();
}

#[test]
fn a_pick_without_a_request_is_an_ordinary_browser() {
    let mut browser = Browser::new();
    browser.reply("GetPluginIds".into(), ids());
    browser.accept([subscribe()]);
    browser.reply(json!({"Pick":"Request"}), Json::Null);
    browser.accept([scan()]);
    browser.load(&[("structured_picker", "true")]);
    browser.event(usual_listing(), []);
    browser.key("Enter", [open_terminal("/work")]);
}

/// Script the start of a pick and refuse its setup command number `refused`.
fn pick_refused_at(refused: usize) -> Browser {
    let mut browser = Browser::new();
    let setup = [
        PluginCommand::GetPluginIds,
        subscribe(),
        PluginCommand::Pick(PickCommand::Request),
        subscribe_to_failures(),
        change("/work"),
    ];
    for (index, command) in setup.into_iter().enumerate().take(refused + 1) {
        if index == refused {
            browser.refuse(command);
            break;
        }
        match index {
            0 => browser.reply("GetPluginIds".into(), ids()),
            2 => browser.reply(
                json!({"Pick":"Request"}),
                json!({"options":{"kind":"file"},"cwd":"/work"}),
            ),
            _ => browser.accept([command]),
        }
    }
    browser
}

#[test]
fn a_pick_that_cannot_start_returns_the_error_and_opens_nothing() {
    for refused in 0..6 {
        for answer_refused in [false, true] {
            let mut browser = pick_refused_at(refused);
            let load = [("structured_picker", "true")];
            let answer = || complete(Err("denied"));
            let expect_answer = |browser: &mut Browser| {
                if answer_refused {
                    browser.refuse(answer());
                } else {
                    browser.accept([answer()]);
                }
            };
            if refused < 5 {
                expect_answer(&mut browser);
                browser.load(&load);
                if refused == 1 {
                    // The SDK cannot tell whether a refused subscription took effect, so it
                    // withdraws its interest in timers during the next turn.
                    let timer = [EventType::Timer].into();
                    browser.accept([PluginCommand::Unsubscribe(timer)]);
                }
            } else {
                // Every load command succeeded. The first scan is refused.
                browser.load(&load);
                browser.refuse(scan());
                expect_answer(&mut browser);
                browser.deliver(changed("/work"), []);
            }
            browser.assert_inert();
            browser.shows("denied");
            if answer_refused {
                browser.key("Esc", [answer()]);
            }
            assert!(!browser.deliver(Event::Key("Esc".parse().unwrap()), []));
            browser.assert_inert();
        }
    }
}

#[test]
fn a_theme_change_redraws_the_browser() {
    let mut browser = Browser::listed();
    crate::test_support::assert_redraws_for_themes(|event| browser.deliver(event, []));
}
