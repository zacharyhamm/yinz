use super::runtime_parity::json_reply;
use super::runtime_parity::{default_reply, Responder, WasmReference};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use yinz_builtins::file_finder::FileFinder;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    Actor, TypedReply,
};
use yinz_types::{
    data::{Event, PaneId, PluginCommand},
    internal_ids::TerminalId,
    pick::PickCommand,
};

const FOCUSED_CWD: &str = "/work/project/src";
const SELECTION_FILE: &str = "/host/tmp/yinz-file-finder-1234-1.sel";

fn host() -> Responder {
    Arc::new(|command| {
        Some(match command {
            PluginCommand::GetFocusedPaneInfo => {
                json_reply(json!({"tab_id":1,"pane_id":{"Terminal":7}}))
            },
            PluginCommand::GetPaneCwd { .. } => json_reply(FOCUSED_CWD),
            PluginCommand::Pick(_) => json_reply(()),
            PluginCommand::OpenCommandPaneOverlay(..) => json_reply(json!({"Terminal":10})),
            PluginCommand::OpenEditPaneInPlaceOfPaneId(..) => json_reply(json!({"Terminal":11})),
            PluginCommand::OpenCommandPaneInPlaceOfPaneId(..) => json_reply(json!({"Terminal":12})),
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

/// The original accessed files through WASI, so its recordings have no filesystem calls. Every
/// event states the calls that the plugin makes before the recorded commands.
enum Files<'a> {
    Unused,
    /// Clear an old selection and look for a Git repository from this directory upwards.
    Prepare(&'a str),
    /// Read this selection. An unreadable structured one is only removed at the end.
    Selection {
        contents: &'a [u8],
        removed: bool,
    },
}

struct Pair {
    wasm: WasmReference,
    sdk: Harness<FileFinder>,
    responder: Responder,
    _root: tempfile::TempDir,
}

impl Pair {
    fn new(config: BTreeMap<String, String>, responder: Responder) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut pair = Self {
            wasm: WasmReference::new(
                "file-finder",
                config.clone(),
                root.path(),
                responder.clone(),
            ),
            sdk: Harness::start(FileFinder::default(), parent()).unwrap(),
            responder,
            _root: root,
        };
        let commands = pair.wasm.take_commands();
        assert!(!commands.is_empty());
        commands
            .into_iter()
            .for_each(|command| pair.expect(command));
        pair.sdk.load(actor(), config, false).unwrap();
        pair.sdk
            .verify()
            .unwrap_or_else(|error| panic!("load: {error}"));
        pair
    }

    fn expect(&mut self, mut command: Value) {
        if command.get("Subscribe").is_some() {
            // Recordings sort this set; the harness compares its members.
            let command = serde_json::from_value(command).unwrap();
            self.sdk.expect(command, TypedReply::Unit(())).unwrap();
            return;
        }
        let reply = (self.responder)(&serde_json::from_value(command.clone()).unwrap())
            .map_or(Ok(Value::Null), |reply| {
                reply.map(|reply| reply.expect_json())
            });
        if let Some(script) = command.pointer_mut("/OpenCommandPaneOverlay/0/args/1") {
            *script = keep_partial_listings(script.as_str().unwrap()).into();
        }
        self.sdk.expect_raw(command, reply);
    }

    fn expect_remove(&mut self) {
        self.sdk.expect_raw(
            json!({"FsRemove": {"path": SELECTION_FILE, "recursive": false}}),
            Ok(json!(true)),
        );
    }

    fn expect_files(&mut self, files: Files) {
        match files {
            Files::Unused => {},
            Files::Prepare(cwd) => {
                self.expect_remove();
                for folder in std::path::Path::new(cwd).ancestors() {
                    let path = format!("/host{}", folder.join(".git").display());
                    self.sdk.expect_raw(
                        json!({"FsMetadata": {"path": path, "follow_symlinks": true}}),
                        Ok(Value::Null),
                    );
                }
            },
            Files::Selection { contents, removed } => {
                let read = PluginCommand::FsRead {
                    path: SELECTION_FILE.into(),
                    max_bytes: Some(4_194_304),
                    offset: None,
                };
                self.sdk
                    .expect(read, TypedReply::FsRead(contents.into()))
                    .unwrap();
                if removed {
                    self.expect_remove();
                }
            },
        }
    }

    /// Replay an event and check that the plugin repeats the recorded commands in order.
    fn event(&mut self, event: Event, files: Files) {
        let redraw = self.wasm.update(&event);
        let commands = self.wasm.take_commands();
        assert!(!commands.is_empty(), "{event:?}");
        self.expect_files(files);
        for command in commands {
            // The selection file is removed right before the driver finishes.
            if command == "CloseSelf" || command.get("Pick").is_some() {
                self.expect_remove();
            }
            self.expect(command);
        }
        let finished = self.sdk.update(actor(), event.clone()).unwrap();
        self.sdk
            .verify()
            .unwrap_or_else(|error| panic!("{event:?}: {error}"));
        assert_eq!(finished.render_requested, redraw, "{event:?}");
    }

    fn mount(&mut self, cwd: &str) {
        self.event(Event::HostFolderChanged("/".into()), Files::Prepare(cwd));
    }

    fn select(&mut self, contents: &str) {
        let contents = contents.as_bytes();
        self.event(
            exited(0),
            Files::Selection {
                contents,
                removed: true,
            },
        );
    }
}

/// The finder now keeps the candidates it found when an unreadable folder makes `find` fail. That
/// is the script's only difference from the recordings, all of which list a single root.
fn keep_partial_listings(script: &str) -> String {
    const FIND: &str = r#" && find "$root" "#;
    const END: &str = "); } > \"$candidates\" || exit 10\n";
    if !script.contains("candidates=") {
        return script.to_owned();
    }
    for part in [FIND, END] {
        assert_eq!(script.matches(part).count(), 1, "{part:?} in {script}");
    }
    script
        .replace(FIND, r#" && { find "$root" "#)
        .replace(END, &format!(r#" || [ -s "$candidates" ]; }}{END}"#))
}

fn exited(status: i32) -> Event {
    Event::CommandPaneExited(TerminalId::new(10), Some(status), BTreeMap::new())
}

#[test]
fn file_finder_matches_original_overlay_scripts_selection_and_retirement() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "file_finder_actual_wasm_and_steel_match_overlay_scripts_selection_and_retirement",
    );
    let listing = json!({
        "kind": "file", "roots": ["a'[]\\\n"], "hidden": false, "recursive": false,
        "extensions": ["md"],
    })
    .to_string();
    for (config, selection, viewer) in [
        (BTreeMap::new(), "/work/project/book.md\n", 11),
        (
            BTreeMap::from([
                ("file_command".into(), "rg --files --hidden".into()),
                ("fzf_args".into(), "--preview 'head -50 {}'".into()),
                ("open_md".into(), "glow -p".into()),
            ]),
            "/work/project/book.md\n",
            12,
        ),
        (
            BTreeMap::from([("listing_json".into(), listing)]),
            "/work/project/book.md\0",
            11,
        ),
        (
            BTreeMap::from([
                ("x".into(), "invalid".into()),
                ("y".into(), "101%".into()),
                ("width".into(), "0".into()),
                ("height".into(), "-1".into()),
            ]),
            "/work/project/book.md\n",
            11,
        ),
    ] {
        let mut pair = Pair::new(config, host());
        // The headless SDK plugin has no render call. The original drew nothing.
        assert_eq!(pair.wasm.render(20, 80), "");
        pair.mount(FOCUSED_CWD);
        pair.select(selection);
        pair.event(
            Event::PaneClosed(PaneId::Terminal(TerminalId::new(viewer))),
            Files::Unused,
        );
    }
}

#[test]
fn file_finder_matches_original_picker_success_cancel_errors_and_mount_failure() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "file_finder_actual_runtimes_match_picker_success_cancel_errors_and_mount_failure",
    );
    let start = || {
        let base = host();
        let responder: Responder = Arc::new(move |command| match command {
            PluginCommand::Pick(PickCommand::Request) => Some(json_reply(json!({
                "options": {
                    "kind": "file", "roots": null, "extensions": null, "hidden": false,
                    "timeoutMs": null,
                },
                "cwd": "/work",
            }))),
            _ => base(command),
        });
        Pair::new(BTreeMap::new(), responder)
    };
    for contents in ["/work/a \n雪\0", ""] {
        let mut pair = start();
        pair.mount("/work");
        pair.select(contents);
    }
    for status in [10, 11, 2] {
        let mut pair = start();
        pair.mount("/work");
        pair.event(exited(status), Files::Unused);
    }
    start().event(
        Event::FailedToChangeHostFolder(Some("unavailable".into())),
        Files::Unused,
    );
}

#[test]
fn file_finder_matches_original_reader_reuse_launch_message_and_missing_reader() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "file_finder_actual_runtimes_match_reader_reuse_launch_message_and_missing_reader",
    );
    for (ids, background, delivery, configuration) in [
        (vec![8, 3], false, "auto", json!({"theme":"dark"})),
        (vec![8, 3], true, "auto", json!({})),
        (vec![8, 3], false, "message", json!({})),
        (vec![], false, "auto", json!({})),
        (vec![], false, "message", json!({})),
        (vec![], false, "auto", Value::Null),
    ] {
        let base = host();
        let responder: Responder = Arc::new(move |command| {
            Some(match command {
                PluginCommand::GetPluginIdsForUrlWithConfiguration { .. } => {
                    json_reply(ids.clone())
                },
                PluginCommand::GetPluginInfo(..) => {
                    json_reply(json!({"pluginId":3,"background":background}))
                },
                PluginCommand::OpenPluginPaneFloating { .. } => json_reply(json!({"Plugin":9})),
                _ => return base(command),
            })
        });
        let config = BTreeMap::from([("openers_json".into(), json!({"md":{"plugin":"reader","config":configuration,"delivery":delivery,"message":"view","args":{"literal":"{}"}}}).to_string())]);
        let mut pair = Pair::new(config, responder);
        pair.mount(FOCUSED_CWD);
        pair.select("/work/a '雪 #{}.md\n");
    }
}

#[test]
fn file_finder_matches_original_failed_overlay_and_editor_open() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "file_finder_actual_runtimes_match_failed_overlay_and_editor_open",
    );
    for fail_overlay in [true, false] {
        let base = host();
        let responder: Responder = Arc::new(move |command| match command {
            PluginCommand::OpenCommandPaneOverlay(..) if fail_overlay => Some(json_reply(())),
            PluginCommand::OpenEditPaneInPlaceOfPaneId(..) if !fail_overlay => Some(json_reply(())),
            _ => base(command),
        });
        let mut pair = Pair::new(BTreeMap::new(), responder);
        pair.mount(FOCUSED_CWD);
        if !fail_overlay {
            pair.select("/work/file.md\n");
        }
    }
}

#[test]
fn file_finder_matches_original_non_utf8_selection_files() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "file_finder_actual_runtimes_reject_non_utf8_selection_files",
    );
    for structured in [false, true] {
        let config = if structured {
            BTreeMap::from([("listing_json".into(), json!({"kind":"file"}).to_string())])
        } else {
            BTreeMap::new()
        };
        let mut pair = Pair::new(config, host());
        pair.mount(FOCUSED_CWD);
        pair.event(
            exited(0),
            Files::Selection {
                contents: &[b'/', 255, 0],
                removed: !structured,
            },
        );
    }
}
