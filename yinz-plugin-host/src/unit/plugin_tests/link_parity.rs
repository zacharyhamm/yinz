use super::runtime_parity::json_reply;
use super::runtime_parity::{default_reply, Responder, WasmReference};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
};
use yinz_builtins::link::Link;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    Actor, TypedReply,
};
use yinz_types::{
    data::{Event, FileMetadata, PaneInfo, PaneManifest, PluginCommand},
    internal_ids::{TabPosition, TerminalId},
    pane_id::PaneId,
};

fn host(root: &Path) -> Responder {
    let root = root.to_owned();
    Arc::new(move |command| {
        Some(match command {
            PluginCommand::GetSessionEnvironmentVariables => {
                json_reply(json!({"HOME":"/work","PROJECT":"/work"}))
            },
            PluginCommand::GetPaneCwd { pane_id } => {
                if *pane_id == PaneId::Terminal(TerminalId::new(99)) {
                    Err("unavailable".into())
                } else {
                    json_reply("/work")
                }
            },
            PluginCommand::FsList { path } => {
                let real = root.join(path.strip_prefix("/host").unwrap());
                match std::fs::read_dir(real) {
                Ok(entries) => json_reply(entries.flatten().map(|entry| serde_json::json!({"path":path.join(entry.file_name()),"metadata":entry.metadata().ok().map(FileMetadata::from)})).collect::<Vec<_>>()),
                Err(error) => Err(error.to_string()),
            }
            },
            PluginCommand::FsMetadata {
                path,
                follow_symlinks,
            } => {
                assert!(
                    follow_symlinks,
                    "link must follow targets as the original std::fs::metadata did"
                );
                let real = root.join(path.strip_prefix("/host").unwrap());
                json_reply(std::fs::metadata(real).ok().map(FileMetadata::from))
            },
            PluginCommand::OpenFileFloating(..) => json_reply(()),
            _ => return default_reply(command),
        })
    })
}
fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}
struct Pair {
    wasm: WasmReference,
    sdk: Harness<Link>,
    responder: Responder,
    root: tempfile::TempDir,
}
impl Pair {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("work/subdir")).unwrap();
        for name in [
            "alpha.rs",
            "café.txt",
            "a+b[0].rs",
            ".hidden",
            "$UNKNOWN",
            "~nobody",
        ] {
            std::fs::write(root.path().join("work").join(name), "file").unwrap();
        }
        let responder = host(root.path());
        let mut pair = Self {
            wasm: WasmReference::new("link", BTreeMap::new(), root.path(), responder.clone()),
            sdk: Harness::start(Link::default(), parent()).unwrap(),
            responder,
            root,
        };
        let commands = pair.wasm.take_commands();
        assert_eq!(commands.len(), 3, "{commands:?}");
        commands
            .into_iter()
            .for_each(|command| pair.expect(command));
        pair.sdk.load(actor(), BTreeMap::new(), false).unwrap();
        pair.sdk.verify().unwrap();
        pair
    }
    fn reply(&self, command: &Value) -> Result<Value, String> {
        let command = serde_json::from_value(command.clone()).unwrap();
        (self.responder)(&command).map_or(Ok(Value::Null), |reply| {
            reply.map(|reply| reply.expect_json())
        })
    }
    fn expect(&mut self, command: Value) {
        if command.get("Subscribe").is_some() {
            // Recordings sort this set; the harness compares its members.
            let command = serde_json::from_value(command).unwrap();
            self.sdk.expect(command, TypedReply::Unit(())).unwrap();
        } else {
            let reply = self.reply(&command);
            self.sdk.expect_raw(command, reply);
        }
    }
    /// The original read the fixture tree through WASI, so its recordings have no filesystem
    /// calls. Expect one listing per scan. read_dir does not promise an entry order, so answer in
    /// the recorded highlight order, which the plugin must then repeat exactly.
    fn expect_listing(&mut self, highlights: &Value) {
        let highlights = &highlights["SetPaneRegexHighlights"][1];
        let Some(cwd) = highlights[0]["context"].get("cwd") else {
            return;
        };
        let command = json!({"FsList": {"path": format!("/host{}", cwd.as_str().unwrap())}});
        let mut reply = self.reply(&command);
        let patterns: Vec<_> = highlights.as_array().unwrap()[1..]
            .iter()
            .map(|highlight| regex::Regex::new(highlight["pattern"].as_str().unwrap()).unwrap())
            .collect();
        if !patterns.is_empty() {
            let files = reply.as_mut().unwrap().as_array_mut().unwrap();
            assert_eq!(files.len(), patterns.len());
            files.sort_by_cached_key(|file| {
                let name = file["path"].as_str().unwrap().rsplit('/').next().unwrap();
                patterns
                    .iter()
                    .position(|pattern| pattern.captures(name).is_some_and(|it| &it[1] == name))
                    .unwrap_or_else(|| panic!("no recorded highlight for {name}"))
            });
        }
        self.sdk.expect_raw(command, reply);
    }
    /// Replays an event and checks that the plugin repeats the recorded commands. `stat` is the
    /// path that a click must look up.
    fn event(&mut self, event: Event, stat: Option<&str>) -> Vec<Value> {
        let redraw = self.wasm.update(&event);
        let commands = self.wasm.take_commands();
        if let Some(path) = stat {
            self.expect(json!({"FsMetadata": {"path": path, "follow_symlinks": true}}));
        }
        let mut highlights = commands
            .iter()
            .find(|command| command.get("SetPaneRegexHighlights").is_some());
        for command in &commands {
            if command.get("GetPaneCwd").is_none()
                && let Some(highlights) = highlights.take()
            {
                self.expect_listing(highlights);
            }
            self.expect(command.clone());
        }
        let finished = self.sdk.update(actor(), event.clone()).unwrap();
        self.sdk
            .verify()
            .unwrap_or_else(|error| panic!("{event:?}: {error}"));
        assert_eq!(finished.render_requested, redraw, "{event:?}");
        commands
    }
    fn click(&mut self, text: &str, context: bool, stat: &str) -> Vec<Value> {
        let event = Event::HighlightClicked {
            pane_id: PaneId::Terminal(TerminalId::new(7)),
            pattern: "irrelevant".into(),
            matched_string: text.into(),
            context: if context {
                BTreeMap::from([("cwd".into(), "/work".into())])
            } else {
                BTreeMap::new()
            },
        };
        self.event(event, Some(stat))
    }
}
fn panes(id: Option<u32>) -> Event {
    Event::PaneUpdate(PaneManifest {
        panes: HashMap::from([(
            TabPosition::new(0),
            id.map(|id| PaneInfo {
                id: PaneId::Terminal(TerminalId::new(id)),
                ..Default::default()
            })
            .into_iter()
            .collect(),
        )]),
    })
}

#[test]
fn link_matches_original_discovery_cwd_changes_and_highlights() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "link_actual_wasm_and_steel_match_discovery_cwd_changes_and_highlights",
    );
    let mut pair = Pair::new();
    let cwd_changed = |id, cwd: &str| {
        Event::CwdChanged(PaneId::Terminal(TerminalId::new(id)), cwd.into(), vec![])
    };
    let initial = pair.event(panes(Some(7)), None);
    assert_eq!(initial.len(), 2);
    assert!(pair.event(panes(Some(7)), None).is_empty());
    assert!(pair.event(cwd_changed(7, "/work"), None).is_empty());
    pair.event(cwd_changed(7, "/work/subdir"), None);
    pair.event(cwd_changed(7, "/missing"), None);
    pair.event(panes(None), None);
    pair.event(panes(Some(7)), None);
    pair.event(panes(Some(99)), None);
    // The headless SDK plugin has no render call. The original drew nothing.
    assert_eq!(pair.wasm.render(20, 80), "");
    for index in 0..501 {
        std::fs::write(
            pair.root.path().join("work/subdir").join(index.to_string()),
            "",
        )
        .unwrap();
    }
    let commands = pair.event(cwd_changed(99, "/work/subdir"), None);
    assert_eq!(
        commands.last().unwrap()["SetPaneRegexHighlights"][1]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn link_matches_original_path_expansion_line_numbers_and_missing_files() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "link_actual_wasm_and_steel_match_path_expansion_line_numbers_and_missing_files",
    );
    let mut pair = Pair::new();
    for (text, stat) in [
        ("alpha.rs", "/host/work/alpha.rs"),
        ("alpha.rs:42", "/host/work/alpha.rs"),
        ("alpha.rs:42:10", "/host/work/alpha.rs"),
        ("alpha.rs:1:2:3", "/host/work/alpha.rs"),
        ("./alpha.rs", "/host/work/./alpha.rs"),
        ("café.txt:2", "/host/work/café.txt"),
        ("~/alpha.rs", "/host/work/alpha.rs"),
        ("$HOME/alpha.rs", "/host/work/alpha.rs"),
        ("${PROJECT}/alpha.rs:9", "/host/work/alpha.rs"),
        (" /work/alpha.rs ", "/host/work/alpha.rs"),
        ("/work/alpha.rs:4294967296", "/host/work/alpha.rs"),
        ("/work/alpha.rs:0", "/host/work/alpha.rs"),
        ("$UNKNOWN", "/host/work/$UNKNOWN"),
        ("~nobody", "/host/work/~nobody"),
    ] {
        let commands = pair.click(text, true, stat);
        assert!(
            commands
                .iter()
                .any(|command| command.get("OpenFileFloating").is_some()),
            "{text}: {commands:?}"
        );
    }
    for (text, stat) in [
        ("/work", "/host/work"),
        ("~/subdir", "/host/work/subdir"),
        ("${PROJECT}/subdir", "/host/work/subdir"),
        ("subdir", "/host/work/subdir"),
    ] {
        assert!(pair
            .click(text, true, stat)
            .iter()
            .any(|command| command.get("MessageToPlugin").is_some()));
    }
    for (text, stat) in [
        ("missing", "/host/work/missing"),
        ("$UNSET/alpha.rs", "/host/work/$UNSET/alpha.rs"),
        ("${unclosed/alpha.rs", "/host/work/${unclosed/alpha.rs"),
        ("$9/alpha.rs", "/host/work/$9/alpha.rs"),
        ("alpha.rs:", "/host/work/alpha.rs:"),
        ("alpha.rs:2 ", "/host/work/alpha.rs:2"),
    ] {
        assert!(pair.click(text, true, stat).is_empty(), "{text}");
    }
    assert!(pair.click("alpha.rs", false, "/host/alpha.rs").is_empty());
    assert!(pair
        .click("/work/alpha.rs", false, "/host/work/alpha.rs")
        .iter()
        .any(|command| command.get("OpenFileFloating").is_some()));
}

#[cfg(unix)]
#[test]
fn link_matches_original_file_directory_and_dangling_symlinks() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "link_actual_wasm_and_steel_follow_file_directory_and_dangling_symlinks",
    );
    let mut pair = Pair::new();
    for (target, name) in [
        ("alpha.rs", "file-link"),
        ("subdir", "dir-link"),
        ("missing", "dangling-link"),
    ] {
        std::os::unix::fs::symlink(target, pair.root.path().join("work").join(name)).unwrap();
    }
    pair.event(panes(Some(7)), None);
    assert!(pair
        .click("file-link:8", true, "/host/work/file-link")
        .iter()
        .any(|command| command.get("OpenFileFloating").is_some()));
    assert!(pair
        .click("dir-link", true, "/host/work/dir-link")
        .iter()
        .any(|command| command.get("MessageToPlugin").is_some()));
    assert!(pair
        .click("dangling-link", true, "/host/work/dangling-link")
        .is_empty());
    assert_eq!(
        pair.click("/work/alpha.rs", false, "/host/work/alpha.rs")
            .last()
            .unwrap()["OpenFileFloating"][0]["path"],
        json!("/work/alpha.rs")
    );
}
