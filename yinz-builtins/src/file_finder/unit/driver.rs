use super::*;
use serde_json::{json, Value};
use yinz_plugin_sdk::{
    testing::{parent as parent_process, Harness},
    types::data::PipeSource,
    Actor,
};

const OUTPUT: &str = "/tmp/yinz-file-finder-1234-42.sel";
const HOST_OUTPUT: &str = "/host/tmp/yinz-file-finder-1234-42.sel";
const FINDER: u32 = 10;
const VIEWER: u32 = 11;
const EVENTS: [EventType; 6] = [
    EventType::HostFolderChanged,
    EventType::FailedToChangeHostFolder,
    EventType::CommandPaneExited,
    EventType::EditPaneExited,
    EventType::PaneClosed,
    EventType::PluginConfigurationChanged,
];

fn config<const N: usize>(settings: [(&str, &str); N]) -> BTreeMap<String, String> {
    settings
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}

fn mounted() -> Event {
    Event::HostFolderChanged("/".into())
}

fn exit(terminal: u32, status: i32) -> Event {
    Event::CommandPaneExited(TerminalId::new(terminal), Some(status), BTreeMap::new())
}

fn closed(terminal: u32) -> Event {
    Event::PaneClosed(PaneId::Terminal(TerminalId::new(terminal)))
}

fn pick_request() -> Value {
    json!({"options": {"kind": "file"}, "cwd": "/work"})
}

fn complete(result: Value) -> Value {
    json!({"Pick": {"Complete": {"result": result}}})
}

/// The overlay for the directory `/work`, with the given coordinates.
fn overlay(
    config: &BTreeMap<String, String>,
    listing: Option<&Listing>,
    coordinates: Value,
) -> Value {
    json!({"OpenCommandPaneOverlay": [
        finder_command(config, listing, "/work", OUTPUT),
        {"kind": "Dismissible", "coordinates": coordinates, "background_opacity": null},
        {},
    ]})
}

fn default_coordinates() -> Value {
    json!({
        "x": null, "y": {"Percent": 15}, "width": {"Fixed": 120}, "height": {"Percent": 70},
        "pinned": null, "borderless": null,
    })
}

fn editor(path: &str, cwd: &str) -> Value {
    json!({"OpenEditPaneInPlaceOfPaneId": [
        {"Terminal": FINDER}, {"path": path, "line_number": null, "cwd": cwd}, true, {},
    ]})
}

struct Test {
    harness: Harness<FileFinder>,
    config: BTreeMap<String, String>,
}

impl Test {
    fn new(config: BTreeMap<String, String>) -> Self {
        Self {
            harness: Harness::start(FileFinder::default(), parent_process()).unwrap(),
            config,
        }
    }

    /// A loaded driver that waits for its mount, with `/work` as the focused pane's directory.
    fn standalone(config: BTreeMap<String, String>) -> Self {
        let mut test = Self::new(config);
        test.identify();
        test.subscribe();
        test.expect(json!({"Pick": "Request"}), Value::Null);
        test.focused("/work");
        test.unit(json!({"ChangeHostFolder": "/"}));
        test.load();
        test
    }

    fn picker(request: Value) -> Self {
        let mut test = Self::new(BTreeMap::new());
        test.identify();
        test.subscribe();
        test.expect(json!({"Pick": "Request"}), request);
        test.unit(json!({"ChangeHostFolder": "/"}));
        test.load();
        test
    }

    /// A driver whose finder is open.
    fn finding(config: BTreeMap<String, String>) -> Self {
        let mut test = Self::standalone(config);
        test.open_finder();
        test
    }

    fn picking() -> Self {
        let mut test = Self::picker(pick_request());
        test.open_finder();
        test
    }

    fn viewing() -> Self {
        let mut test = Self::finding(BTreeMap::new());
        test.selection("/work/a.rs\n");
        test.expect(
            editor("/host/work/a.rs", "/host/work"),
            json!({"Terminal": VIEWER}),
        );
        test.focus(VIEWER);
        test.update(exit(FINDER, 0));
        test
    }

    fn expect(&mut self, command: Value, reply: Value) {
        self.harness.expect_raw(command, Ok(reply));
    }

    fn unit(&mut self, command: Value) {
        self.expect(command, Value::Null);
    }

    fn refuse(&mut self, command: Value, reason: &str) {
        self.harness.expect_raw(command, Err(reason.into()));
    }

    fn identify(&mut self) {
        self.expect(
            json!("GetPluginIds"),
            json!({
                "plugin_id": 42, "client_id": 1, "yinz_pid": 1234, "initial_cwd": "/initial",
                "hostname": "host", "host_id": "host-id", "max_session_name_bytes": 80,
            }),
        );
    }

    fn subscribe(&mut self) {
        self.harness
            .expect(
                PluginCommand::Subscribe(EVENTS.into()),
                TypedReply::Unit(()),
            )
            .unwrap();
    }

    fn focused(&mut self, cwd: &str) {
        self.expect(
            json!("GetFocusedPaneInfo"),
            json!({"tab_id": 1, "pane_id": {"Terminal": 7}}),
        );
        self.expect(
            json!({"GetPaneCwd": {"pane_id": {"Terminal": 7}}}),
            json!(cwd),
        );
    }

    fn remove_output(&mut self) {
        self.expect(
            json!({"FsRemove": {"path": HOST_OUTPUT, "recursive": false}}),
            json!(true),
        );
    }

    fn metadata(&mut self, path: &str, is_dir: Option<bool>) {
        self.expect(
            json!({"FsMetadata": {"path": path, "follow_symlinks": true}}),
            is_dir.map_or(Value::Null, |is_dir| {
                json!({"is_dir": is_dir, "is_file": !is_dir, "is_symlink": false, "len": 4})
            }),
        );
    }

    fn read(&mut self, path: &str, contents: Result<&[u8], &str>) {
        let command = PluginCommand::FsRead {
            path: path.into(),
            max_bytes: Some(MAX_READ),
            offset: None,
        };
        match contents {
            Ok(bytes) => self
                .harness
                .expect(command, TypedReply::FsRead(bytes.into()))
                .unwrap(),
            Err(reason) => self.refuse(
                json!({"FsRead": {"path": path, "max_bytes": MAX_READ, "offset": null}}),
                reason,
            ),
        }
    }

    fn selection(&mut self, contents: &str) {
        self.read(HOST_OUTPUT, Ok(contents.as_bytes()));
        self.remove_output();
    }

    fn close(&mut self, terminal: u32) {
        self.unit(json!({"CloseTerminalPane": terminal}));
    }

    fn focus(&mut self, terminal: u32) {
        self.unit(json!({"FocusTerminalPane": [terminal, true, false]}));
    }

    fn notify(&mut self, reason: &str) {
        self.unit(json!({"Notify": [format!("file-finder: {reason}"), null, null]}));
    }

    fn finish(&mut self) {
        self.remove_output();
        self.unit(json!("CloseSelf"));
    }

    /// Expect the steps before the overlay opens, for a directory outside any repository.
    fn prepare_finder(&mut self) {
        self.remove_output();
        self.metadata("/host/work/.git", None);
        self.metadata("/host/.git", None);
    }

    fn open_finder(&mut self) {
        self.prepare_finder();
        let raw = setting(&self.config, "listing_json").to_owned();
        let mut listing = parse_listing(&raw).unwrap();
        if self.harness.plugin().picker {
            listing = parse_listing(r#"{"kind": "file"}"#).unwrap();
        }
        let command = overlay(&self.config, listing.as_ref(), default_coordinates());
        self.expect(command, json!({"Terminal": FINDER}));
        self.unit(json!({"RenameTerminalPane": [FINDER, "Find file — work"]}));
        self.update(mounted());
    }

    fn load(&mut self) {
        self.harness
            .load(actor(), self.config.clone(), false)
            .unwrap();
        self.verify();
    }

    /// Deliver an event and check that it caused exactly the scripted commands.
    fn update(&mut self, event: Event) {
        let finished = self.harness.update(actor(), event.clone()).unwrap();
        self.harness
            .verify()
            .unwrap_or_else(|error| panic!("{event:?}: {error}"));
        assert!(!finished.render_requested);
    }

    fn pipe(&mut self, name: &str, is_private: bool) {
        let message = PipeMessage::new(PipeSource::Keybind, name, &None, &None, is_private);
        self.harness.pipe(actor(), message).unwrap();
        self.verify();
    }

    /// Nothing that arrives after the driver finished may reach the host.
    fn ignores_everything(&mut self) {
        for event in [
            mounted(),
            Event::FailedToChangeHostFolder(None),
            exit(FINDER, 0),
            exit(FINDER, 10),
            exit(VIEWER, 0),
            Event::EditPaneExited(TerminalId::new(VIEWER), Some(0), BTreeMap::new()),
            closed(FINDER),
            closed(VIEWER),
        ] {
            self.update(event);
        }
        self.pipe("launch_or_focus", true);
    }

    fn verify(&self) {
        self.harness.verify().unwrap();
    }

    fn logs(&self) -> String {
        self.harness
            .terminals()
            .iter()
            .map(|finished| format!("{:?}", finished.diagnostics))
            .collect()
    }
}

#[test]
fn load_failure_closes_the_driver() {
    let refused_at = |step: usize, request: Value| {
        let mut test = Test::new(BTreeMap::new());
        let picker = !request.is_null();
        if step == 0 {
            test.refuse(json!("GetPluginIds"), "refused");
        } else {
            test.identify();
            test.subscribe();
            if step == 1 {
                test.refuse(json!({"Pick": "Request"}), "refused");
            } else {
                test.expect(json!({"Pick": "Request"}), request);
                if !picker {
                    test.focused("/work");
                }
                test.refuse(json!({"ChangeHostFolder": "/"}), "refused");
            }
        }
        test.unit(json!("CloseSelf"));
        test.load();
        test
    };
    for mut test in [
        refused_at(0, Value::Null),
        refused_at(1, Value::Null),
        refused_at(2, Value::Null),
        refused_at(2, pick_request()),
    ] {
        assert!(
            test.logs().contains("file-finder: refused"),
            "{}",
            test.logs()
        );
        test.ignores_everything();
    }
    // The harness compares a refused command's exact JSON, but Subscribe sends a set, whose order
    // is random. Start again until the order matches, about one time in 720.
    let mut test = (0..50_000)
        .find_map(|_| {
            let mut test = Test::new(BTreeMap::new());
            test.identify();
            test.refuse(json!({"Subscribe": EVENTS}), "refused");
            test.unit(json!("CloseSelf"));
            test.harness.load(actor(), BTreeMap::new(), false).ok()?;
            Some(test)
        })
        .expect("a matching subscription order");
    test.verify();
    assert!(
        test.logs().contains("file-finder: refused"),
        "{}",
        test.logs()
    );
    test.ignores_everything();
}

#[test]
fn invalid_geometry_still_opens_the_finder() {
    let coordinates = |x: Value, y: Value, width: Value, height: Value| json!({"x": x, "y": y, "width": width, "height": height, "pinned": null, "borderless": null});
    let null = Value::Null;
    for (settings, expected) in [
        (config([]), default_coordinates()),
        (
            config([("x", " "), ("y", "\t"), ("width", ""), ("height", " \n")]),
            default_coordinates(),
        ),
        (
            config([("x", " 3 "), ("y", "0"), ("width", "100%"), ("height", "9")]),
            coordinates(
                json!({"Fixed": 3}),
                json!({"Fixed": 0}),
                json!({"Percent": 100}),
                json!({"Fixed": 9}),
            ),
        ),
        (
            config([
                ("x", "-1"),
                ("y", "101%"),
                ("width", "0"),
                ("height", "50%"),
            ]),
            coordinates(
                null.clone(),
                null.clone(),
                null.clone(),
                json!({"Percent": 50}),
            ),
        ),
        (
            config([("width", "\u{ff17}0%"), ("height", "\u{e9}%")]),
            coordinates(null.clone(), json!({"Percent": 15}), null.clone(), null),
        ),
        (
            config([("y", "\u{e9}%"), ("width", "0%"), ("height", "\u{ff17}0%")]),
            Value::Null,
        ),
    ] {
        let mut test = Test::standalone(settings.clone());
        test.prepare_finder();
        test.expect(
            overlay(&settings, None, expected),
            json!({"Terminal": FINDER}),
        );
        test.unit(json!({"RenameTerminalPane": [FINDER, "Find file — work"]}));
        test.update(mounted());
    }
}

#[test]
fn opens_one_finder_after_the_root_is_mounted() {
    let mut test = Test::standalone(BTreeMap::new());
    for event in [
        Event::HostFolderChanged("/work".into()),
        exit(FINDER, 0),
        closed(FINDER),
        Event::Visible(true),
    ] {
        test.update(event);
    }
    test.open_finder();
    test.update(mounted());
    test.update(Event::FailedToChangeHostFolder(None));
}

#[test]
fn lists_from_the_focused_directory_or_the_initial_one() {
    let opens_in = |test: &mut Test, cwd: &str, title: &str| {
        test.unit(json!({"ChangeHostFolder": "/"}));
        test.load();
        test.remove_output();
        test.metadata(&host_path(&join(cwd, ".git")), None);
        test.metadata("/host/.git", None);
        test.expect(
            json!({"OpenCommandPaneOverlay": [
                finder_command(&BTreeMap::new(), None, cwd, OUTPUT),
                {"kind": "Dismissible", "coordinates": default_coordinates(), "background_opacity": null},
                {},
            ]}),
            json!({"Terminal": FINDER}),
        );
        test.unit(json!({"RenameTerminalPane": [FINDER, title]}));
        test.update(mounted());
    };
    let start = || {
        let mut test = Test::new(BTreeMap::new());
        test.identify();
        test.subscribe();
        test.expect(json!({"Pick": "Request"}), Value::Null);
        test
    };
    let mut test = start();
    test.focused("/focused");
    opens_in(&mut test, "/focused", "Find file — focused");

    let mut test = start();
    test.refuse(json!("GetFocusedPaneInfo"), "no focused pane");
    opens_in(&mut test, "/initial", "Find file — initial");

    let mut test = start();
    test.expect(
        json!("GetFocusedPaneInfo"),
        json!({"tab_id": 1, "pane_id": {"Plugin": 3}}),
    );
    // The SDK rejects GetPaneCwd for a plugin pane before it reaches the host.
    opens_in(&mut test, "/initial", "Find file — initial");

    let mut test = start();
    test.expect(
        json!("GetFocusedPaneInfo"),
        json!({"tab_id": 1, "pane_id": {"Terminal": 7}}),
    );
    test.refuse(
        json!({"GetPaneCwd": {"pane_id": {"Terminal": 7}}}),
        "no directory",
    );
    opens_in(&mut test, "/initial", "Find file — initial");
}

#[test]
fn a_failed_mount_finishes_once() {
    let failure = || Event::FailedToChangeHostFolder(Some("unavailable".into()));
    let mut test = Test::standalone(BTreeMap::new());
    test.finish();
    test.update(failure());
    test.ignores_everything();

    let mut test = Test::picker(pick_request());
    test.remove_output();
    test.unit(complete(json!({"Err": "failed to mount filesystem root"})));
    test.update(failure());
    test.ignores_everything();
}

#[test]
fn an_editor_replaces_the_finder_and_closes_with_it() {
    for viewer_exit in [
        exit(VIEWER, 1),
        Event::EditPaneExited(TerminalId::new(VIEWER), Some(0), BTreeMap::new()),
    ] {
        let mut test = Test::viewing();
        // The replaced finder reports its own end while its viewer is open.
        test.update(exit(FINDER, 0));
        test.update(closed(FINDER));
        test.update(exit(99, 0));
        test.update(closed(99));
        test.close(VIEWER);
        test.finish();
        test.update(viewer_exit);
        test.ignores_everything();
    }
    let mut test = Test::viewing();
    test.finish();
    test.update(closed(VIEWER));
    test.ignores_everything();
}

#[test]
fn a_command_replaces_the_finder_after_a_configuration_change() {
    let mut test = Test::finding(config([("open_pdf", "old")]));
    test.update(Event::PluginConfigurationChanged(config([(
        "open_pdf",
        "viewer --input={}",
    )])));
    let file = "/tmp/a '雪.PDF";
    test.selection(&format!("{file}\n"));
    test.expect(
        json!({"OpenCommandPaneInPlaceOfPaneId": [
            {"Terminal": FINDER},
            {
                "path": "viewer", "args": [format!("--input={file}")], "cwd": "/host/tmp",
                "target": "Local", "remote_default_shell": false,
            },
            true,
            {},
        ]}),
        json!({"Terminal": VIEWER}),
    );
    test.focus(VIEWER);
    test.update(exit(FINDER, 0));
    test.close(VIEWER);
    test.finish();
    test.update(exit(VIEWER, 0));
    test.ignores_everything();
}

#[test]
fn a_cancelled_finder_closes_without_a_message() {
    // fzf's own failures also leave the legacy script's selection file empty or missing.
    for contents in [
        Ok(&b""[..]),
        Ok(b"\n/ignored"),
        Ok(b"/a\xff\n"),
        Err("missing"),
    ] {
        let mut test = Test::finding(BTreeMap::new());
        test.read(HOST_OUTPUT, contents);
        test.remove_output();
        test.close(FINDER);
        test.finish();
        test.update(exit(FINDER, 130));
        test.ignores_everything();
    }
    let mut test = Test::finding(config([("listing_json", r#"{"kind":"file"}"#)]));
    test.selection("");
    test.close(FINDER);
    test.finish();
    test.update(exit(FINDER, 0));
    test.ignores_everything();

    let mut test = Test::finding(BTreeMap::new());
    test.finish();
    test.update(closed(FINDER));
    test.ignores_everything();
}

#[test]
fn structured_failures_are_reported_once() {
    let listing = || config([("listing_json", r#"{"kind":"file"}"#)]);
    for (status, reason) in [
        (10, "listing failed"),
        (11, "fzf is not installed"),
        (12, "fzf failed"),
        (129, "fzf failed"),
    ] {
        let mut test = Test::finding(listing());
        test.notify(reason);
        test.close(FINDER);
        test.finish();
        test.update(exit(FINDER, status));
        assert!(test.logs().contains(reason));
        test.ignores_everything();

        let mut test = Test::picking();
        test.remove_output();
        test.unit(complete(json!({"Err": reason})));
        test.update(exit(FINDER, status));
        test.ignores_everything();
    }
    let unreadable = "cannot read picker output: ";
    for (contents, reason, removes_first) in [
        (
            Ok(&b"/a"[..]),
            "finder output is not NUL-terminated".to_owned(),
            true,
        ),
        (
            Ok(b"/a\0/b\0"),
            "finder must return exactly one absolute path".into(),
            true,
        ),
        (
            Ok(b"relative\0"),
            "finder must return exactly one absolute path".into(),
            true,
        ),
        (
            Ok(b"/\xff\0"),
            format!("{unreadable}stream did not contain valid UTF-8"),
            false,
        ),
        (
            Err("no such file"),
            format!("{unreadable}no such file"),
            false,
        ),
    ] {
        let mut test = Test::finding(listing());
        test.read(HOST_OUTPUT, contents);
        if removes_first {
            test.remove_output();
        }
        test.notify(&reason);
        test.close(FINDER);
        test.finish();
        test.update(exit(FINDER, 0));
        test.ignores_everything();

        let mut test = Test::picking();
        test.read(HOST_OUTPUT, contents);
        if removes_first {
            test.remove_output();
        }
        test.remove_output();
        test.unit(complete(json!({"Err": reason})));
        test.update(exit(FINDER, 0));
        test.ignores_everything();
    }
}

#[test]
fn a_picker_request_is_answered_exactly_once() {
    for (contents, result) in [
        ("", json!({"Ok": null})),
        ("/work/a \n雪\0", json!({"Ok": "/work/a \n雪"})),
    ] {
        let mut test = Test::picking();
        // The request's options apply instead of the plugin's configuration.
        test.update(Event::PluginConfigurationChanged(config([(
            "open_default",
            "viewer",
        )])));
        assert!(test.harness.plugin().config.is_empty());
        test.selection(contents);
        test.remove_output();
        test.unit(complete(result));
        test.update(exit(FINDER, 0));
        test.ignores_everything();
    }
    let mut test = Test::picking();
    test.remove_output();
    test.unit(complete(json!({"Ok": null})));
    test.update(closed(FINDER));
    test.ignores_everything();
}

#[test]
fn a_picker_request_keeps_its_own_options() {
    let options = json!({
        "kind": "directory", "roots": ["a", "/b"], "extensions": null, "hidden": true,
        "timeoutMs": 5,
    });
    let mut test = Test::picker(json!({"options": options, "cwd": "/work"}));
    test.prepare_finder();
    let listing = parse_listing(&options.to_string()).unwrap();
    test.expect(
        overlay(&BTreeMap::new(), listing.as_ref(), default_coordinates()),
        Value::Null,
    );
    test.remove_output();
    test.unit(complete(json!({"Err": "failed to open finder pane"})));
    test.update(mounted());
    test.ignores_everything();
}

#[test]
fn a_finder_that_cannot_open_retires_the_driver() {
    let mut test = Test::standalone(BTreeMap::new());
    test.prepare_finder();
    test.expect(
        overlay(&BTreeMap::new(), None, default_coordinates()),
        Value::Null,
    );
    test.finish();
    test.update(mounted());
    assert!(test.logs().contains("failed to open the finder pane"));
    test.ignores_everything();

    let mut test = Test::standalone(BTreeMap::new());
    test.prepare_finder();
    test.refuse(
        overlay(&BTreeMap::new(), None, default_coordinates()),
        "no tab",
    );
    test.notify("no tab");
    test.finish();
    test.update(mounted());
    test.ignores_everything();

    let mut test = Test::standalone(config([("listing_json", r#"{"kind":"other"}"#)]));
    test.prepare_finder();
    let error = parse_listing(r#"{"kind":"other"}"#).unwrap_err();
    test.notify(&format!("{error:#}"));
    test.finish();
    test.update(mounted());
    test.ignores_everything();
}

#[test]
fn a_viewer_that_cannot_open_retires_the_driver() {
    let mut test = Test::finding(BTreeMap::new());
    test.selection("/work/a.rs\n");
    test.expect(editor("/host/work/a.rs", "/host/work"), Value::Null);
    test.close(FINDER);
    test.finish();
    test.update(exit(FINDER, 0));
    assert!(test.logs().contains("failed to open /work/a.rs"));
    test.ignores_everything();

    let mut test = Test::finding(BTreeMap::new());
    test.selection("/work/a.rs\n");
    test.refuse(editor("/host/work/a.rs", "/host/work"), "no such pane");
    test.notify("no such pane");
    test.close(FINDER);
    test.finish();
    test.update(exit(FINDER, 0));
    test.ignores_everything();

    let openers = r#"{"pdf":{"argv":[]}}"#;
    let mut test = Test::finding(config([("openers_json", openers)]));
    test.selection("/work/a.rs\n");
    test.notify(r#"openers_json: opener "pdf": argv must contain an executable"#);
    test.close(FINDER);
    test.finish();
    test.update(exit(FINDER, 0));
    test.ignores_everything();
}

#[test]
fn a_failed_rename_or_focus_keeps_the_panes_usable() {
    let mut test = Test::standalone(BTreeMap::new());
    test.prepare_finder();
    test.expect(
        overlay(&BTreeMap::new(), None, default_coordinates()),
        json!({"Terminal": FINDER}),
    );
    test.refuse(
        json!({"RenameTerminalPane": [FINDER, "Find file — work"]}),
        "rename refused",
    );
    test.update(mounted());
    assert!(test.logs().contains("file-finder: rename refused"));

    test.selection("/work/a.rs\n");
    test.expect(
        editor("/host/work/a.rs", "/host/work"),
        json!({"Terminal": VIEWER}),
    );
    test.refuse(
        json!({"FocusTerminalPane": [VIEWER, true, false]}),
        "focus refused",
    );
    test.update(exit(FINDER, 0));
    assert!(test.logs().contains("file-finder: focus refused"));
    test.close(VIEWER);
    test.finish();
    test.update(exit(VIEWER, 0));
    test.ignores_everything();
}

#[test]
fn launching_again_focuses_the_finder_then_its_viewer() {
    let mut test = Test::standalone(BTreeMap::new());
    test.pipe("launch_or_focus", true);
    test.open_finder();
    test.pipe("launch_or_focus", false);
    test.pipe("something_else", true);
    test.focus(FINDER);
    test.pipe("launch_or_focus", true);

    let mut test = Test::viewing();
    test.focus(VIEWER);
    test.pipe("launch_or_focus", true);
    test.close(VIEWER);
    test.finish();
    test.update(exit(VIEWER, 0));
    test.ignores_everything();
}

struct ReaderTest(Test);

impl ReaderTest {
    const SELECTION: &str = "/work/docs/a '雪 #{}.md";

    fn new(opener: Value) -> Self {
        let openers = json!({"md": opener}).to_string();
        let mut test = Test::finding(config([("openers_json", &openers)]));
        test.selection(&format!("{}\n", Self::SELECTION));
        Self(test)
    }

    fn lookup(&mut self, config: Value, ids: Value) {
        let query = json!({"url": "reader", "configuration": config});
        self.0
            .expect(json!({"GetPluginIdsForUrlWithConfiguration": query}), ids);
    }

    fn info(&mut self, id: u32, background: bool) {
        self.0.expect(
            json!({"GetPluginInfo": id}),
            json!({"pluginId": id, "background": background, "pane": !background}),
        );
    }

    fn message(id: u32, name: &str, args: Value) -> Value {
        json!({"MessageToPlugin": {
            "plugin_url": null, "destination_plugin_id": id, "plugin_config": {},
            "message_name": name, "message_payload": Self::SELECTION, "message_args": args,
            "new_plugin_args": null, "floating_pane_coordinates": null,
        }})
    }

    fn focus(&mut self, id: u32) {
        self.0.unit(json!({"FocusPluginPane": [id, true, false]}));
    }

    fn run(mut self) {
        self.0.update(exit(FINDER, 0));
        self.0.ignores_everything();
    }
}

#[test]
fn a_running_reader_gets_the_selection_after_the_finder_closes() {
    for (background, delivery, focused) in [
        (false, "auto", true),
        (true, "auto", false),
        (false, "message", false),
    ] {
        let mut test = ReaderTest::new(json!({
            "plugin": "reader", "config": {"theme": "dark"}, "message": "view",
            "args": {"literal": "{}"}, "delivery": delivery,
        }));
        test.lookup(json!({"theme": "dark"}), json!([9, 3, 8]));
        test.info(3, background);
        test.0.close(FINDER);
        test.0
            .unit(ReaderTest::message(3, "view", json!({"literal": "{}"})));
        if focused {
            test.focus(3);
        }
        test.0.finish();
        test.run();
    }
    let mut test = ReaderTest::new(json!({"plugin_id": 5}));
    test.info(5, false);
    test.0.close(FINDER);
    test.0.unit(ReaderTest::message(5, "open", json!({})));
    test.focus(5);
    test.0.finish();
    test.run();
}

#[test]
fn a_missing_reader_is_launched_unless_it_only_takes_messages() {
    let launch = json!({"OpenPluginPaneFloating": {
        "plugin_url": "reader", "configuration": {"theme": "dark", "caller_cwd": "/work/docs"},
        "floating_pane_coordinates": null, "context": {},
    }});
    let opener = json!({"plugin": "reader", "config": {"theme": "dark"}});
    let start = || {
        let mut test = ReaderTest::new(opener.clone());
        test.lookup(json!({"theme": "dark"}), json!([]));
        test.0.close(FINDER);
        test
    };
    let mut test = start();
    test.0.expect(launch.clone(), json!({"Plugin": 9}));
    test.0.unit(ReaderTest::message(9, "open", json!({})));
    test.focus(9);
    test.0.finish();
    test.run();

    // The finder is already closed, so a failure from here on only reports and finishes.
    let mut test = start();
    test.0.expect(launch.clone(), Value::Null);
    test.0.notify("failed to open reader reader");
    test.0.finish();
    test.run();

    let mut test = start();
    test.0.refuse(launch.clone(), "unknown alias");
    test.0.notify("unknown alias");
    test.0.finish();
    test.run();

    let mut test = start();
    test.0.expect(launch, json!({"Plugin": 9}));
    test.0
        .refuse(ReaderTest::message(9, "open", json!({})), "plugin is gone");
    test.0.notify("plugin is gone");
    test.0.finish();
    test.run();

    let mut test = ReaderTest::new(json!({"plugin": "reader", "delivery": "message"}));
    test.lookup(json!({}), json!([]));
    test.0.notify("message destination is not running");
    test.0.close(FINDER);
    test.0.finish();
    test.run();
}

#[test]
fn a_reader_that_disappears_before_the_handoff_is_reported() {
    let mut test = ReaderTest::new(json!({"plugin": "reader"}));
    test.lookup(json!({}), json!([3]));
    test.0.expect(json!({"GetPluginInfo": 3}), Value::Null);
    test.0.notify("reader disappeared before handoff");
    test.0.close(FINDER);
    test.0.finish();
    test.run();

    let mut test = ReaderTest::new(json!({"plugin": "reader"}));
    test.0.refuse(
        json!({"GetPluginIdsForUrlWithConfiguration": {"url": "reader", "configuration": {}}}),
        "lookup refused",
    );
    test.0.notify("lookup refused");
    test.0.close(FINDER);
    test.0.finish();
    test.run();
}

/// Looks up the label for its `cwd` setting and logs it.
struct Label;

impl Plugin for Label {
    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        let label = project_label(&config["cwd"], host);
        assert_eq!(label.as_ref(), config.get("expected"), "{config:?}");
    }
}

#[test]
fn project_labels_follow_worktrees_and_skip_detached_heads() {
    let files: BTreeMap<&str, &str> = [
        ("/host/work/main/.git/HEAD", "ref: refs/heads/main\n"),
        (
            "/host/work/main/.git/worktrees/other/HEAD",
            "ref: refs/heads/feature/nested\n",
        ),
        (
            "/host/work/other/.git",
            "gitdir: /work/main/.git/worktrees/other\n",
        ),
        (
            "/host/work/module/.git",
            "gitdir: ../main/.git/worktrees/other\n",
        ),
        (
            "/host/work/module/../main/.git/worktrees/other/HEAD",
            "ref: refs/heads/relative\n",
        ),
        ("/host/work/broken/.git", "not a pointer\n"),
        ("/host/work/empty/.git", "gitdir: \n"),
        ("/host/work/detached/.git/HEAD", "abcdef1234\n"),
        ("/host/work/tag/.git/HEAD", "ref: refs/tags/v1\n"),
        ("/host/work/headless/.git/config", ""),
    ]
    .into();
    for (cwd, lookups, reads, expected) in [
        (
            "/work/main/src",
            &["/work/main/src", "/work/main"][..],
            &["/host/work/main/.git/HEAD"][..],
            Some("main (main)"),
        ),
        (
            "/work/other/",
            &["/work/other"],
            &[
                "/host/work/other/.git",
                "/host/work/main/.git/worktrees/other/HEAD",
            ],
            Some("other (feature/nested)"),
        ),
        (
            "/work/module",
            &["/work/module"],
            &[
                "/host/work/module/.git",
                "/host/work/module/../main/.git/worktrees/other/HEAD",
            ],
            Some("module (relative)"),
        ),
        (
            "/work/broken",
            &["/work/broken"],
            &["/host/work/broken/.git"],
            Some("broken"),
        ),
        (
            "/work/empty",
            &["/work/empty"],
            &["/host/work/empty/.git"],
            Some("empty"),
        ),
        (
            "/work/detached",
            &["/work/detached"],
            &["/host/work/detached/.git/HEAD"],
            Some("detached"),
        ),
        (
            "/work/tag",
            &["/work/tag"],
            &["/host/work/tag/.git/HEAD"],
            Some("tag"),
        ),
        (
            "/work/headless",
            &["/work/headless"],
            &["/host/work/headless/.git/HEAD"],
            Some("headless"),
        ),
        ("/downloads", &["/downloads", "/"], &[], Some("downloads")),
        ("/", &["/"], &[], None),
        (".", &[], &[], None),
    ] {
        let mut harness = Harness::start(Label, parent_process()).unwrap();
        for lookup in lookups {
            let path = host_path(&join(lookup, ".git"));
            let is_file = files.contains_key(path.as_str());
            let is_dir = files
                .keys()
                .any(|file| file.starts_with(&format!("{path}/")));
            let metadata = json!({
                "is_dir": is_dir, "is_file": is_file, "is_symlink": false, "len": 0,
            });
            harness.expect_raw(
                json!({"FsMetadata": {"path": path, "follow_symlinks": true}}),
                // An unreadable directory counts as one without a repository.
                if is_file || is_dir {
                    Ok(metadata)
                } else if *lookup == "/downloads" {
                    Err("permission denied".into())
                } else {
                    Ok(Value::Null)
                },
            );
        }
        for path in reads {
            let command = PluginCommand::FsRead {
                path: path.into(),
                max_bytes: Some(MAX_READ),
                offset: None,
            };
            match files.get(path) {
                Some(text) => harness
                    .expect(command, TypedReply::FsRead(text.as_bytes().into()))
                    .unwrap(),
                None => harness.expect_raw(
                    json!({"FsRead": {"path": path, "max_bytes": MAX_READ, "offset": null}}),
                    Err("missing".into()),
                ),
            }
        }
        let mut settings = config([("cwd", cwd)]);
        settings.extend(expected.map(|label| ("expected".to_owned(), label.to_owned())));
        harness.load(actor(), settings, false).unwrap();
        harness
            .verify()
            .unwrap_or_else(|error| panic!("{cwd}: {error}"));
    }
}
