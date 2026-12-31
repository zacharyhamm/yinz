//! Replay the original strider recordings against the Rust plugin.
use super::runtime_parity::{assert_same_cells, cells, default_reply, WasmReference};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use yinz_builtins::strider::Strider;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    ui::{serialize_text_with_coordinates, Text},
    v1, Actor, TypedReply,
};
use yinz_types::data::{
    Event, EventType, FileMetadata, ModeInfo, Mouse, PipeMessage, PluginCommand,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

struct Replay {
    recording: WasmReference,
    plugin: Harness<Strider>,
    _root: tempfile::TempDir,
}

impl Replay {
    fn new(configuration: &[(&str, &str)]) -> Self {
        let configuration: BTreeMap<String, String> = configuration
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect();
        let root = tempfile::tempdir().unwrap();
        let mut replay = Self {
            recording: WasmReference::new(
                "strider",
                configuration.clone(),
                root.path(),
                Arc::new(default_reply),
            ),
            plugin: Harness::start(Strider::default(), parent()).unwrap(),
            _root: root,
        };
        replay.expect_recorded_commands();
        replay.plugin.load(CLIENT, configuration, false).unwrap();
        replay.plugin.verify().unwrap();
        replay
    }

    /// Script the recorded step's commands, in order, as the only ones the plugin may send.
    fn expect_recorded_commands(&mut self) -> Vec<Value> {
        let commands = self.recording.take_commands();
        for command in &commands {
            if command.get("Subscribe").is_some() {
                let mut subscribe: PluginCommand = serde_json::from_value(command.clone()).unwrap();
                // The recordings predate the redraw on theme changes.
                if let PluginCommand::Subscribe(events) = &mut subscribe {
                    assert!(events.insert(EventType::ModeUpdate));
                }
                self.plugin.expect(subscribe, TypedReply::Unit(())).unwrap();
                continue;
            }
            let reply = if command == "GetPluginIds" {
                let reply = default_reply(&PluginCommand::GetPluginIds).unwrap();
                reply.unwrap().expect_json()
            } else {
                Value::Null
            };
            self.plugin.expect_raw(command.clone(), Ok(reply));
        }
        commands
    }

    fn expect_scan(&mut self) {
        self.plugin
            .expect_raw(json!({"ScanHostFolder":"/host"}), Ok(Value::Null));
    }

    fn event(&mut self, event: Event) -> Vec<Value> {
        self.event_with(event, |_| {})
    }

    /// A recorded listing that answers no scan. The plugin reads the folder again, because the
    /// listing can belong to an earlier folder.
    fn unrequested_listing(&mut self, event: Event) {
        self.event_with(event, Self::expect_scan);
    }

    fn event_with(&mut self, event: Event, more: impl FnOnce(&mut Self)) -> Vec<Value> {
        let redraw = self.recording.update(&event);
        let commands = self.expect_recorded_commands();
        more(self);
        let done = self.plugin.update(CLIENT, event.clone()).unwrap();
        assert_eq!(
            done.render_requested, redraw,
            "update decision for {event:?}"
        );
        self.plugin.verify().unwrap();
        commands
    }

    /// The confirmation that a real host sends before a new folder's listing. The recording
    /// left it out.
    fn unrecorded_folder_change(&mut self, path: &str) {
        self.expect_scan();
        let event = Event::HostFolderChanged(path.into());
        assert!(self.plugin.update(CLIENT, event).unwrap().render_requested);
        self.plugin.verify().unwrap();
    }

    fn key(&mut self, key: &str) -> Vec<Value> {
        self.event(Event::Key(key.parse().unwrap()))
    }

    /// Clear a search with Ctrl+C. The original kept the old results on screen, where the pointer
    /// would no longer match them, so only the plugin redraws.
    fn clear_search(&mut self) {
        let event = Event::Key("Ctrl c".parse().unwrap());
        assert!(!self.recording.update(&event));
        assert!(self.expect_recorded_commands().is_empty());
        assert!(self.plugin.update(CLIENT, event).unwrap().render_requested);
        self.plugin.verify().unwrap();
    }

    fn pipe(&mut self, message: PipeMessage) {
        let redraw = self.recording.pipe(&message);
        self.expect_recorded_commands();
        let done = self.plugin.pipe(CLIENT, message).unwrap();
        assert_eq!(Some(done.render_requested), redraw);
        self.plugin.verify().unwrap();
    }

    fn render(&mut self, rows: usize, cols: usize) {
        self.render_with_rows(rows, cols, &[]);
    }

    /// Compare a render, with these rows in place of the recorded ones.
    fn render_with_rows(&mut self, rows: usize, cols: usize, replaced: &[(usize, String)]) {
        let recorded = self.recording.render(rows, cols);
        assert!(self.expect_recorded_commands().is_empty());
        let done = self.plugin.render(CLIENT, rows, cols).unwrap();
        self.plugin.verify().unwrap();
        let Ok(v1::Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        let cells = |frame: &str| cells(frame, rows, cols, &ModeInfo::default());
        let mut expected = cells(&recorded);
        for (row, line) in replaced {
            let line = cells(line)[*row].clone();
            assert_ne!(
                expected[*row], line,
                "row {row} no longer differs from the recording"
            );
            expected[*row] = line;
        }
        assert_same_cells(&expected, &cells(&frame), &format!("{rows}x{cols}"));
    }

    fn viewports(&mut self) {
        for (rows, cols) in [(30, 120), (30, 100), (20, 60), (12, 34), (6, 20)] {
            self.render(rows, cols);
        }
    }
}

fn files(files: impl IntoIterator<Item = (String, u64)>) -> Event {
    let metadata = |len| FileMetadata {
        is_file: true,
        len,
        ..Default::default()
    };
    Event::FileSystemUpdate(
        files
            .into_iter()
            .map(|(name, len)| (format!("/host/{name}").into(), Some(metadata(len))))
            .collect(),
    )
}

fn directory() -> Event {
    let Event::FileSystemUpdate(files) = files([
        ("alpha.rs".into(), 13000),
        ("zebra.txt".into(), 1024),
        (".env".into(), 14),
    ]) else {
        unreachable!()
    };
    let docs = FileMetadata {
        is_dir: true,
        ..Default::default()
    };
    let symlink = FileMetadata {
        is_symlink: true,
        ..Default::default()
    };
    let mut paths = vec![("/host/docs".into(), Some(docs))];
    paths.extend(files);
    paths.push(("/host/symlink".into(), Some(symlink)));
    Event::FileSystemUpdate(paths)
}

#[test]
fn strider_rust_plugin_matches_recorded_navigation_search_and_file_selection() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "actual_wasm_and_steel_strider_navigation_search_and_file_selection",
    );
    let mut replay = Replay::new(&[]);
    replay.event(directory());
    replay.render(20, 100);
    replay.key("Down");
    replay.render(20, 100);
    replay.key("Right");
    replay.event(Event::HostFolderChanged("/work/docs".into()));
    replay.key("Left");
    replay.unrecorded_folder_change("/work");
    replay.event(directory());
    replay.key("a");
    replay.render(20, 100);
    replay.key("r");
    replay.key("s");
    replay.render(20, 100);
    // The /work/docs scan never answered, so verify the match before the recorded open.
    replay.plugin.expect_raw(
        json!({"FsMetadata": {"path": "/host/alpha.rs", "follow_symlinks": false}}),
        Ok(json!({"is_dir": false, "is_file": true, "is_symlink": false, "len": 13000})),
    );
    let commands = replay.key("Enter");
    assert!(commands
        .iter()
        .any(|command| command.get("OpenFile").is_some()));
}

#[test]
fn strider_rust_plugin_matches_recorded_filepicker_and_standalone_open() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "actual_wasm_and_steel_strider_filepicker_and_standalone_open",
    );
    for source in [json!({"Plugin":8}), json!({"Cli":"pipe-8"})] {
        let mut replay = Replay::new(&[]);
        let message = json!({"source":source,"name":"filepicker","payload":null,
            "args":{"request":"pick-42"},"is_private":true});
        replay.pipe(serde_json::from_value(message).unwrap());
        replay.event(directory());
        replay.key("z");
        assert!(replay.key("Enter").contains(&json!("CloseSelf")));
    }
    let mut replay = Replay::new(&[("close_on_selection", "true")]);
    replay.key("Enter");
    replay.event(directory());
    replay.key("a");
    replay.key("Enter");
}

#[test]
fn strider_rust_plugin_matches_recorded_hidden_files_live_search_and_scrolling() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "actual_wasm_and_steel_strider_hidden_files_live_search_and_scrolling",
    );
    let mut replay = Replay::new(&[("show_hidden_files", "true")]);
    replay.event(directory());
    replay.viewports();
    replay.key("Ctrl e");
    replay.unrecorded_folder_change("/work");
    replay.event(directory());
    replay.viewports();
    replay.key("t");
    replay.key("x");
    replay.key("t");
    replay.unrequested_listing(files([("new.txt".into(), 14)]));
    let status = Text::new("Refreshing /work").color_range(3, 0..10);
    let refreshing = [(
        1,
        serialize_text_with_coordinates(&status, 0, 1, None, None),
    )];
    replay.render_with_rows(20, 80, &refreshing);
    replay.key("Backspace");
    replay.render_with_rows(20, 80, &refreshing);
    replay.clear_search();
    replay.key("Ctrl c");
    replay.key("/");
    replay.unrecorded_folder_change("/work");
    replay.event(files((0..20).map(|n| (format!("file{n:02}.txt"), n))));
    replay.render(10, 80);
    for _ in 0..12 {
        replay.event(Event::Mouse(Mouse::ScrollDown(1)));
    }
    replay.render(10, 80);
    // The original hit-tested a window two rows taller than the list, so the pointer selected
    // file09 and then file07. The plugin selects the row under the pointer: file10 at the top of
    // the first list, then file09 at the top of the next one.
    let row = |row: usize, n: usize, selected: bool| {
        let name = format!("file{n:02}.txt");
        let size = format!("{n} B");
        let line = Text::new(format!("{name}{size:>0$}", 80 - name.len()));
        let line = if selected { line.selected() } else { line };
        let line = serialize_text_with_coordinates(&line, 0, row, Some(80), None);
        (row, line)
    };
    replay.event(Event::Mouse(Mouse::Hover(4, 0)));
    replay.render_with_rows(
        10,
        80,
        &[row(4, 9, false), row(5, 10, true), row(6, 11, false)],
    );
    replay.event(Event::Mouse(Mouse::LeftClick(4, 0)));
    replay.render_with_rows(
        10,
        80,
        &[row(4, 8, false), row(5, 9, true), row(6, 10, false)],
    );
}

#[test]
fn strider_rejects_legacy_clicks_outside_the_file_list() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "strider_rejects_legacy_clicks_outside_the_file_list",
    );
    let mut replay = Replay::new(&[]);
    replay.event(directory());
    replay.render(20, 80);
    // The original maps header clicks to the first entry and opens it on a second click.
    // Rejecting those coordinates prevents opening an unrelated path.
    let click = || Event::Mouse(Mouse::LeftClick(0, 0));
    for _ in 0..2 {
        assert!(replay.recording.update(&click()));
        let done = replay.plugin.update(CLIENT, click()).unwrap();
        assert!(!done.render_requested);
        replay.plugin.verify().unwrap();
    }
    assert!(replay
        .recording
        .take_commands()
        .iter()
        .any(|command| command.get("ChangeHostFolder").is_some()));
}
