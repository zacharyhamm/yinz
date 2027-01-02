use super::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        command::PaneTarget,
        data::PaneInfo,
        internal_ids::{PluginId, TabPosition, TerminalId},
    },
    Actor,
};

const SEGMENT: &str = r"[A-Za-z0-9_./\-+@%,#=~!\$\{\}\[\]]+";
const LINE: &str = r"(?::\d+(?::\d+)?)?)(?::|\s|$)";

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: None,
    }
}

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn panes(ids: &[PaneId]) -> Event {
    Event::PaneUpdate(PaneManifest {
        panes: HashMap::from([(
            TabPosition::new(0),
            ids.iter()
                .map(|id| PaneInfo {
                    id: *id,
                    ..Default::default()
                })
                .collect(),
        )]),
    })
}

fn ssh() -> PaneTarget {
    PaneTarget::ssh("server").unwrap()
}

/// A manifest whose only pane is terminal 7, launched on `target`. `host` is the machine its
/// process reported.
fn pane_on(target: PaneTarget, host: Option<&str>) -> Event {
    let mut pane = PaneInfo {
        id: terminal(7),
        ..Default::default()
    };
    pane.process.target = target;
    pane.process.host = host.map(str::to_owned);
    Event::PaneUpdate(PaneManifest {
        panes: HashMap::from([(TabPosition::new(0), vec![pane])]),
    })
}

fn cwd_changed(id: u32, cwd: &str) -> Event {
    Event::CwdChanged(terminal(id), cwd.into(), vec![])
}

fn click(text: &str, cwd: Option<&str>) -> Event {
    Event::HighlightClicked {
        pane_id: terminal(7),
        pattern: "irrelevant".into(),
        matched_string: text.into(),
        context: cwd
            .map(|cwd| ("cwd".into(), cwd.into()))
            .into_iter()
            .collect(),
    }
}

fn entries(names: &[&str]) -> Value {
    names
        .iter()
        .map(|name| json!({"path": format!("/host/listed/{name}"), "metadata": null}))
        .collect()
}

fn metadata(is_dir: bool) -> Value {
    json!({"is_dir": is_dir, "is_file": !is_dir, "is_symlink": false, "len": 4})
}

/// The pattern for an entry, given its name with regex characters already escaped.
fn entry(escaped: &str) -> String {
    format!(r"(?:^|\s)({escaped}(?:/{SEGMENT})?{LINE}")
}

fn highlights(id: u32, cwd: Option<&str>, escaped: &[&str]) -> Value {
    let general = format!(
        r"(?:^|\s)((?:(?:\./|\.\./|/){SEGMENT}|~/{SEGMENT}|\$\{{?[A-Za-z_][A-Za-z0-9_]*\}}?/{SEGMENT}){LINE}"
    );
    let context = cwd.map_or_else(|| json!({}), |cwd| json!({"cwd": cwd}));
    let highlights: Vec<_> = std::iter::once(general)
        .chain(escaped.iter().map(|name| entry(name)))
        .map(|pattern| {
            json!({
                "pattern": pattern, "style": "None", "layer": "Hint", "context": context,
                "on_hover": true, "bold": false, "italic": true, "underline": true,
                "tooltip_text": "Open",
            })
        })
        .collect();
    json!({"SetPaneRegexHighlights": [{"Terminal": id}, highlights]})
}

fn opened(path: &str, line: Option<u32>) -> Value {
    json!({"OpenFileFloating": [{"path": path, "line_number": line, "cwd": null}, null, {}]})
}

struct Test(Harness<Link>);

impl Test {
    fn new(environment: Value) -> Self {
        let mut test = Self(Harness::start(Link::default(), parent()).unwrap());
        test.load(Ok(environment));
        test
    }

    fn load(&mut self, environment: Result<Value, String>) {
        self.0
            .expect(
                PluginCommand::Subscribe(
                    [
                        EventType::PaneUpdate,
                        EventType::HighlightClicked,
                        EventType::CwdChanged,
                    ]
                    .into(),
                ),
                TypedReply::Unit(()),
            )
            .unwrap();
        self.reply(json!({"ChangeHostFolder": "/"}), Value::Null);
        self.0
            .expect_raw(json!("GetSessionEnvironmentVariables"), environment);
        self.0.load(actor(), BTreeMap::new(), false).unwrap();
        self.0.verify().unwrap();
    }

    fn reply(&mut self, command: Value, reply: Value) {
        self.0.expect_raw(command, Ok(reply));
    }

    fn fail(&mut self, command: Value, error: &str) {
        self.0.expect_raw(command, Err(error.into()));
    }

    fn cwd(&mut self, id: u32, cwd: &str) {
        self.reply(
            json!({"GetPaneCwd": {"pane_id": {"Terminal": id}}}),
            json!(cwd),
        );
    }

    fn list(&mut self, path: &str, listing: Value) {
        self.reply(json!({"FsList": {"path": path}}), listing);
    }

    fn stat(&mut self, path: &str, metadata: Value) {
        self.reply(stat(path), metadata);
    }

    /// Delivers an event, checks every scripted command and returns the diagnostics.
    fn event(&mut self, event: Event) -> String {
        let finished = self.0.update(actor(), event).unwrap();
        assert!(!finished.render_requested);
        self.0.verify().unwrap();
        format!("{:?}", finished.diagnostics)
    }
}

fn stat(path: &str) -> Value {
    json!({"FsMetadata": {"path": path, "follow_symlinks": true}})
}

fn environment() -> Value {
    json!({"HOME": "/home/me", "PROJECT": "/work", "_N1": "one", "EMPTY": "", "NEST": "$HOME"})
}

#[test]
fn new_terminal_panes_are_scanned_once_and_plugin_panes_are_ignored() {
    let mut test = Test::new(environment());
    let plugin = PaneId::Plugin(PluginId::new(7));
    test.event(panes(&[plugin]));

    test.cwd(7, "/work");
    test.list("/host/work", entries(&["b.rs", "a"]));
    test.reply(highlights(7, Some("/work"), &[r"b\.rs", "a"]), Value::Null);
    test.event(panes(&[plugin, terminal(7)]));
    test.event(panes(&[terminal(7), plugin]));

    // Only the pane that appeared is scanned.
    test.cwd(8, "/");
    test.list("/host/", entries(&[]));
    test.reply(highlights(8, Some("/"), &[]), Value::Null);
    test.event(panes(&[terminal(7), terminal(8)]));
}

#[test]
fn entry_names_are_escaped_and_reduced_to_their_leaf() {
    let mut test = Test::new(environment());
    test.cwd(7, "/work");
    test.list(
        "/host/work",
        json!([
            {"path": r"/host/work/\.+*?()|[]{}^$", "metadata": null},
            {"path": "/host/work/café -_#", "metadata": metadata(false)},
            {"path": "/host/work/trailing//", "metadata": metadata(true)},
            {"path": "/", "metadata": metadata(true)},
        ]),
    );
    test.reply(
        highlights(
            7,
            Some("/work"),
            &[r"\\\.\+\*\?\(\)\|\[\]\{\}\^\$", "café -_#", "trailing"],
        ),
        Value::Null,
    );
    test.event(panes(&[terminal(7)]));
}

#[test]
fn unavailable_cwds_and_listings_keep_the_general_highlight_silently() {
    let mut test = Test::new(environment());
    test.fail(
        json!({"GetPaneCwd": {"pane_id": {"Terminal": 7}}}),
        "pane closed",
    );
    test.reply(highlights(7, None, &[]), Value::Null);
    let log = test.event(panes(&[terminal(7)]));
    assert!(!log.contains("pane closed"), "{log}");

    test.fail(json!({"FsList": {"path": "/host/private"}}), "denied");
    test.reply(json!({"ClearPaneHighlights": {"Terminal": 7}}), Value::Null);
    test.reply(highlights(7, Some("/private"), &[]), Value::Null);
    let log = test.event(cwd_changed(7, "/private"));
    assert!(!log.contains("denied"), "{log}");
}

#[test]
fn cwd_changes_replace_highlights_and_equal_cwds_are_ignored() {
    let mut test = Test::new(environment());
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["old"]));
    test.reply(highlights(7, Some("/work"), &["old"]), Value::Null);
    test.event(panes(&[terminal(7)]));
    test.event(cwd_changed(7, "/work"));

    test.list("/host/next", entries(&["new"]));
    test.reply(json!({"ClearPaneHighlights": {"Terminal": 7}}), Value::Null);
    test.reply(highlights(7, Some("/next"), &["new"]), Value::Null);
    test.event(cwd_changed(7, "/next"));
    test.event(cwd_changed(7, "/next"));
    test.event(panes(&[terminal(7)]));
}

#[test]
fn directories_above_the_entry_limit_have_no_entry_highlights() {
    let mut test = Test::new(environment());
    let names: Vec<String> = (0..=MAX_ENTRIES).map(|index| index.to_string()).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();

    test.cwd(7, "/limit");
    test.list("/host/limit", entries(&names[..MAX_ENTRIES]));
    test.reply(
        highlights(7, Some("/limit"), &names[..MAX_ENTRIES]),
        Value::Null,
    );
    test.event(panes(&[terminal(7)]));

    test.list("/host/over", entries(&names));
    test.reply(json!({"ClearPaneHighlights": {"Terminal": 7}}), Value::Null);
    test.reply(highlights(7, Some("/over"), &[]), Value::Null);
    test.event(cwd_changed(7, "/over"));
}

#[test]
fn removed_panes_are_forgotten_even_after_a_late_cwd_change() {
    let mut test = Test::new(environment());
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(panes(&[terminal(7)]));
    test.event(panes(&[]));
    assert!(test.0.plugin().known.is_empty() && test.0.plugin().folders.is_empty());

    test.event(cwd_changed(7, "/late"));

    // Nothing from the late change reaches a pane that reuses the ID.
    test.fail(json!({"GetPaneCwd": {"pane_id": {"Terminal": 7}}}), "gone");
    test.reply(highlights(7, None, &[]), Value::Null);
    test.event(panes(&[terminal(7)]));
}

#[test]
fn remote_pane_paths_are_never_read_or_opened_on_this_machine() {
    // The harness rejects every host command that is not scripted.
    for (target, host) in [
        // Connecting, or the connection failed over restored output.
        (ssh(), None),
        (ssh(), Some("server")),
        (PaneTarget::Local, Some("server")),
    ] {
        let mut test = Test::new(environment());
        test.event(pane_on(target.clone(), host));
        test.event(cwd_changed(7, "/work"));
        test.event(click("./a.rs:42", Some("/work")));
        test.event(click("~/a.rs", None));
        test.event(pane_on(target, host));
    }
}

#[test]
fn a_rerun_that_cannot_reconnect_stays_remote() {
    let mut test = Test::new(environment());
    test.event(pane_on(ssh(), Some("server")));
    test.event(pane_on(ssh(), None));
    test.event(click("/work/a.rs", None));
}

#[test]
fn sandboxed_panes_keep_their_links() {
    let mut test = Test::new(environment());
    let sandbox = PaneTarget::bubblewrap("/work".as_ref()).unwrap();
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(pane_on(sandbox, None));
}

#[test]
fn highlights_follow_a_pane_between_machines() {
    let mut test = Test::new(environment());
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(pane_on(PaneTarget::Local, None));

    test.reply(json!({"ClearPaneHighlights": {"Terminal": 7}}), Value::Null);
    test.event(pane_on(ssh(), None));
    test.event(pane_on(ssh(), Some("server")));
    test.event(cwd_changed(7, "/next"));
    test.event(click("a", Some("/work")));

    // A rerun can bring the pane back to this machine.
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(pane_on(PaneTarget::Local, None));
    test.stat("/host/work/a", metadata(false));
    test.reply(opened("/work/a", None), Value::Null);
    test.event(click("a", Some("/work")));
}

#[test]
fn a_directory_change_waits_for_the_update_that_says_where_the_pane_runs() {
    let mut test = Test::new(environment());
    test.event(cwd_changed(7, "/work"));
    test.event(pane_on(ssh(), None));

    let mut test = Test::new(environment());
    test.event(cwd_changed(7, "/work"));
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(pane_on(PaneTarget::Local, None));
}

#[test]
fn clicks_open_files_at_the_leftmost_line_suffix() {
    let mut test = Test::new(environment());
    for (text, path, line) in [
        ("a.rs", "/work/a.rs", None),
        ("a.rs:42", "/work/a.rs", Some(42)),
        ("a.rs:42:10", "/work/a.rs", Some(42)),
        ("a.rs:1:2:3", "/work/a.rs", Some(1)),
        ("a.rs:0", "/work/a.rs", Some(0)),
        ("a.rs:4294967295", "/work/a.rs", Some(u32::MAX)),
        ("a.rs:4294967296", "/work/a.rs", None),
        ("a.rs:4294967296:5", "/work/a.rs", None),
        ("a.rs:5:4294967296", "/work/a.rs", Some(5)),
        (" /abs/a.rs ", "/abs/a.rs", None),
        ("/abs/a.rs :3", "/abs/a.rs", Some(3)),
        // These are not line suffixes, so they stay part of the name.
        ("a.rs:", "/work/a.rs:", None),
        ("a.rs:2 ", "/work/a.rs:2", None),
        ("a.rs:+2", "/work/a.rs:+2", None),
        ("a.rs:x:7", "/work/a.rs:x", Some(7)),
        ("a.rs:٣", "/work/a.rs:٣", None),
    ] {
        test.stat(&format!("/host{path}"), metadata(false));
        test.reply(opened(path, line), Value::Null);
        test.event(click(text, Some("/work")));
    }
}

#[test]
fn clicks_expand_home_and_variables_and_leave_unknown_ones_literal() {
    let mut test = Test::new(environment());
    for (text, path) in [
        ("~", "/home/me"),
        ("~/a", "/home/me/a"),
        ("~other/a", "/work/~other/a"),
        ("x/~/a", "/work/x/~/a"),
        ("$HOME/a", "/home/me/a"),
        ("${PROJECT}/a", "/work/a"),
        ("/x/$_N1-${_N1}$_N1.rs", "/x/one-oneone.rs"),
        ("/x$EMPTY/a", "/x/a"),
        ("/x/$NEST", "/x/$HOME"),
        ("$UNSET/a", "/work/$UNSET/a"),
        ("${UNSET}/a", "/work/${UNSET}/a"),
        ("${unclosed/a", "/work/${unclosed/a"),
        ("${$HOME", "/work/${/home/me"),
        ("${}/a", "/work/${}/a"),
        ("$9/a", "/work/$9/a"),
        ("$é/a", "/work/$é/a"),
        ("a$$", "/work/a$$"),
        ("a$", "/work/a$"),
    ] {
        test.stat(&format!("/host{path}"), metadata(false));
        test.reply(opened(path, None), Value::Null);
        test.event(click(text, Some("/work")));
    }

    let mut test = Test::new(json!({}));
    test.stat("/host/work/~/a", Value::Null);
    test.event(click("~/a", Some("/work")));
}

#[test]
fn relative_clicks_join_the_highlight_cwd() {
    let mut test = Test::new(environment());
    for (text, cwd, stat, path) in [
        ("a", Some("/work"), "/host/work/a", "/work/a"),
        ("a", Some("/"), "/host/a", "/a"),
        ("../a", Some("/work"), "/host/work/../a", "/work/../a"),
        ("a", Some(""), "/host/a", "a"),
        ("a", None, "/host/a", "a"),
        ("/a", None, "/host/a", "/a"),
    ] {
        test.stat(stat, metadata(false));
        test.reply(opened(path, None), Value::Null);
        test.event(click(text, cwd));
    }
}

#[test]
fn clicked_directories_open_the_filepicker_and_missing_targets_do_nothing() {
    let mut test = Test::new(environment());
    test.stat("/host/work/src", metadata(true));
    test.reply(
        json!({"MessageToPlugin": {
            "plugin_url": "filepicker",
            "destination_plugin_id": null,
            "plugin_config": {"caller_cwd": "/work/src"},
            "message_name": "filepicker",
            "message_payload": null,
            "message_args": {"open_directly": "true"},
            "new_plugin_args": {
                "should_float": null,
                "pane_id_to_replace": null,
                "pane_title": "Browse: /work/src",
                "cwd": "/work/src",
                "skip_cache": false,
                "should_focus": true,
            },
            "floating_pane_coordinates": null,
        }}),
        Value::Null,
    );
    test.event(click("src:3", Some("/work")));

    test.stat("/host/work/missing", Value::Null);
    test.event(click("missing", Some("/work")));
    test.fail(stat("/host/work/private"), "denied");
    let log = test.event(click("private", Some("/work")));
    assert!(!log.contains("denied"), "{log}");
}

#[test]
fn failed_host_commands_are_logged_and_later_events_still_work() {
    let mut test = Test(Harness::start(Link::default(), parent()).unwrap());
    test.load(Err("no environment".into()));
    let log = format!("{:?}", test.0.terminals().last().unwrap().diagnostics);
    assert!(log.contains("no environment"), "{log}");

    // A pane whose highlights failed is retried by the next update.
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.fail(highlights(7, Some("/work"), &["a"]), "no highlights");
    let log = test.event(panes(&[terminal(7)]));
    assert!(log.contains("no highlights"), "{log}");
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(panes(&[terminal(7)]));

    test.list("/host/next", entries(&[]));
    test.fail(
        json!({"ClearPaneHighlights": {"Terminal": 7}}),
        "nothing to clear",
    );
    test.reply(highlights(7, Some("/next"), &[]), Value::Null);
    let log = test.event(cwd_changed(7, "/next"));
    assert!(log.contains("nothing to clear"), "{log}");

    test.stat("/host/next/a", metadata(false));
    test.fail(opened("/next/a", None), "no editor");
    let log = test.event(click("a", Some("/next")));
    assert!(log.contains("no editor"), "{log}");

    // Without an environment, home and variables stay literal.
    test.stat("/host/next/$HOME", Value::Null);
    test.event(click("$HOME", Some("/next")));
}

#[test]
fn loading_discards_panes_seen_before_the_environment_and_mount() {
    // The SDK allows deliveries before load, when `/host` is not the root yet.
    let mut test = Test(Harness::start(Link::default(), parent()).unwrap());
    test.cwd(7, "/work");
    test.fail(json!({"FsList": {"path": "/host/work"}}), "not mounted");
    test.reply(highlights(7, Some("/work"), &[]), Value::Null);
    test.event(panes(&[terminal(7)]));

    test.load(Ok(environment()));
    test.cwd(7, "/work");
    test.list("/host/work", entries(&["a"]));
    test.reply(highlights(7, Some("/work"), &["a"]), Value::Null);
    test.event(panes(&[terminal(7)]));
}
