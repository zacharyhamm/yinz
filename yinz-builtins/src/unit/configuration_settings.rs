//! Settings against a small host that keeps its layers apart: the user's file, the saved palette
//! edits, a later file, and the changes of the session and of each client. The real host is
//! covered by the round trips in `src/unit/builtin_packaging`.

use super::super::tests::{leaf as bare, node, section, settled};
use super::*;
use serde_json::json;

const BOTH: [Destination; 2] = [Destination::Session, Destination::Permanent];

/// A catalog entry whose path is its dotted name.
pub(crate) fn setting(name: &str, kind: &str, timing: &str) -> ConfigurationSetting {
    let path: Vec<_> = name.split('.').map(str::to_owned).collect();
    ConfigurationSetting {
        name: name.into(),
        label: name.into(),
        kind: kind.into(),
        choices: vec![],
        minimum: None,
        maximum: None,
        help: String::new(),
        timing: timing.into(),
        path: if path.len() > 1 { path } else { vec![] },
        default: String::new(),
        category: String::new(),
        range: None,
    }
}

fn ranged(name: &str, kind: &str, range: [f64; 2]) -> ConfigurationSetting {
    ConfigurationSetting {
        range: Some(range),
        ..setting(name, kind, timing::OPEN_WINDOWS)
    }
}

pub(crate) fn catalog() -> Vec<ConfigurationSetting> {
    let choice = |name: &str| ConfigurationSetting {
        choices: vec!["full".into(), "titles".into()],
        ..setting(name, "choice", timing::SESSION)
    };
    vec![
        choice("pane_frame_style"),
        setting("theme", "theme", timing::SESSION),
        ConfigurationSetting {
            minimum: Some(1),
            maximum: Some(12),
            ..setting("scroll_buffer_size", "number", timing::NEXT_SESSION)
        },
        ranged("terminal.font_size", "decimal", [3.0, 384.0]),
        ranged("terminal.line_height", "decimal", [0.5, 3.0]),
        ranged("terminal.baseline_offset", "integer", [-64.0, 64.0]),
        ranged("terminal.button_depth", "depth", [-16.0, 16.0]),
        setting("terminal.font_features", "list", timing::OPEN_WINDOWS),
        setting("web.port", "number", timing::NEXT_SESSION),
        setting("web.address", "text", timing::NEXT_SESSION),
        setting("web.allowed_hosts", "list", timing::NEXT_SESSION),
        setting("ui.rounded_corners", "boolean", timing::SESSION).with_path(&[
            "ui",
            "pane_frames",
            "rounded_corners",
        ]),
        setting("plugins.status-bar.classic", "boolean", timing::NEW_PLUGINS),
        setting("plugins.status-bar.rows", "number", timing::NEW_PLUGINS),
        setting("plugins.status-bar.title", "text", timing::NEW_PLUGINS),
    ]
}

trait WithPath {
    fn with_path(self, path: &[&str]) -> Self;
}

impl WithPath for ConfigurationSetting {
    fn with_path(self, path: &[&str]) -> Self {
        Self {
            path: path.iter().map(|part| (*part).into()).collect(),
            ..self
        }
    }
}

pub(crate) fn parts(path: &str) -> Vec<String> {
    path.split('/').map(str::to_owned).collect()
}

/// One patch as the host applies it. It creates missing parents, even for a removal.
fn put(nodes: &mut Vec<Node>, path: &[String], node: Option<&Node>) {
    let (part, rest) = path.split_first().unwrap();
    let found = nodes.iter().position(|node| key(node) == *part);
    if !rest.is_empty() {
        let index = found.unwrap_or_else(|| {
            nodes.push(bare(part));
            nodes.len() - 1
        });
        return put(&mut nodes[index].children, rest, node);
    }
    match (found, node) {
        (Some(index), Some(node)) => nodes[index] = node.clone(),
        (Some(index), None) => drop(nodes.remove(index)),
        (None, Some(node)) => nodes.push(node.clone()),
        (None, None) => {},
    }
}

fn patch(path: &str, node: Option<Node>) -> Patch {
    Patch {
        path: parts(path),
        node,
        reset: false,
    }
}

/// A setting's patch. Its node has the name of the last path part.
fn set(path: &str, arguments: Vec<Value>) -> Patch {
    let path_parts = parts(path);
    let name = path_parts.last().unwrap();
    patch(path, Some(node(name, arguments, vec![])))
}

#[derive(Clone)]
struct Host {
    revision: usize,
    user: Vec<Node>,
    managed: Vec<Patch>,
    /// A file that sorts after the managed one.
    later: Vec<Patch>,
    session: Vec<Patch>,
    clients: BTreeMap<String, Vec<Patch>>,
}

impl Host {
    fn new(user: Vec<Node>) -> Self {
        Self {
            revision: 0,
            user,
            managed: vec![],
            later: vec![],
            session: vec![],
            clients: BTreeMap::from([("1".into(), vec![]), ("2".into(), vec![])]),
        }
    }

    fn saved(&self) -> Vec<Node> {
        let mut nodes = self.user.clone();
        for patch in self.managed.iter().chain(&self.later) {
            put(&mut nodes, &patch.path, patch.node.as_ref());
        }
        nodes
    }

    fn inspect(&self) -> ConfigurationSnapshot {
        let saved = self.saved();
        let client = |own: &Vec<Patch>| {
            let mut base = saved.clone();
            for patch in own {
                put(&mut base, &patch.path, patch.node.as_ref());
            }
            let mut nodes = base.clone();
            for patch in &self.session {
                let restored = leaf(&base, &patch.path).unwrap();
                let node = if patch.reset {
                    restored
                } else {
                    patch.node.as_ref()
                };
                put(&mut nodes, &patch.path, node);
            }
            nodes
        };
        let clients = self.clients.iter();
        let mut state = super::super::tests::snapshot(bare("unused"));
        state.revision = format!("revision {}", self.revision);
        state.catalog = catalog();
        state.sections = vec!["ui".into(), "plugins".into()];
        state.clients = clients.map(|(id, own)| (id.clone(), client(own))).collect();
        state.saved = saved;
        state.overrides = self.session.clone();
        state.managed = self
            .managed
            .iter()
            .map(|patch| patch.path.clone())
            .collect();
        state
    }

    fn apply(&mut self, edit: &Edit) -> Result<ConfigurationSnapshot> {
        assert_eq!(edit.revision, self.inspect().revision);
        let catalog = catalog();
        let mut touched = edit.patches.iter().map(|patch| &patch.path);
        let permanent = edit.destination == Destination::Permanent;
        if !permanent
            && touched.any(|path| {
                let mut settings = catalog.iter().filter(|setting| setting.permanent_only());
                settings.any(|setting| intersects(path, &setting.full_path()))
            })
        {
            bail!("This setting can only be saved permanently");
        }
        let paths = edit.patches.iter().map(|patch| &patch.path);
        let paths: Vec<_> = paths.chain(&edit.reset).cloned().collect();
        let keep = |patch: &Patch| !paths.iter().any(|path| patch.path.starts_with(path));
        self.session.retain(keep);
        for path in &paths {
            let covers = |patch: &Patch| path.starts_with(&patch.path);
            if self.session.iter().any(covers) {
                self.session.push(Patch {
                    path: path.clone(),
                    node: None,
                    reset: true,
                });
            }
        }
        if permanent {
            self.managed.retain(keep);
            self.managed.extend(edit.patches.iter().cloned());
            for own in self.clients.values_mut() {
                own.retain(keep);
            }
        } else {
            self.session.extend(edit.patches.iter().cloned());
        }
        if !edit.preview {
            self.revision += 1;
        }
        Ok(self.inspect())
    }

    fn draft(&self, name: &str) -> Draft {
        Draft::open(Rc::new(self.inspect()), "1", name).unwrap()
    }

    fn try_commit(&self, draft: &Draft, destination: Destination) -> Result<Commit> {
        let pending = draft.commit(destination)?;
        settled(draft.snapshot(), pending, |_, edit| {
            self.clone().apply(edit).unwrap()
        })
    }

    /// Commit without a question, and write.
    fn write(&mut self, draft: &Draft, destination: Destination) -> Edit {
        let commit = self.try_commit(draft, destination).unwrap();
        assert_eq!(commit.replaces(), []);
        let edit = commit.into_edit();
        self.apply(&edit).unwrap();
        edit
    }

    fn set(&mut self, name: &str, input: &str, destination: Destination) -> Edit {
        let mut draft = self.draft(name);
        draft.set_scalar(input).unwrap();
        self.write(&draft, destination)
    }

    /// The arguments in the saved layer and in both clients.
    fn values(&self, path: &str) -> [Option<Vec<Value>>; 3] {
        let state = self.inspect();
        [&state.saved, &state.clients["1"], &state.clients["2"]].map(|nodes| {
            let found = leaf(nodes, &parts(path)).unwrap();
            found.map(|node| node.arguments.clone())
        })
    }
}

fn everywhere(arguments: Vec<Value>) -> [Option<Vec<Value>>; 3] {
    [0; 3].map(|_| Some(arguments.clone()))
}

fn status_bar(options: Vec<Node>) -> Node {
    let mut alias = section("status-bar", options);
    let location = json!("yinz:status-bar");
    alias.properties.insert("location".into(), location);
    section("plugins", vec![alias])
}

#[test]
fn decimals_have_one_form_and_keep_their_limits() {
    let size = Scalar::Decimal(Some([0.5, 384.0]));
    for (input, value) in [
        ("13.3", json!(13.3)),
        ("13.30", json!(13.3)),
        ("14", json!(14)),
        ("14.0", json!(14)),
        ("0.5", json!(0.5)),
        (".5", json!(0.5)),
        ("384", json!(384)),
        // Beyond 32 bits.
        ("13.300000190734863", json!(13.3)),
        ("16.123456789", json!(16.123457)),
    ] {
        assert_eq!(size.parse(input).unwrap(), value, "{input}");
        assert_eq!(size.parse(input).unwrap().is_i64(), value.is_i64());
    }
    let error = |scalar: &Scalar<'_>, input: &str| scalar.parse(input).unwrap_err().to_string();
    for input in [
        "",
        "-",
        ".",
        "1.2.3",
        "inf",
        "NaN",
        "1e2",
        "+1",
        "1,5",
        "12 points",
    ] {
        assert_eq!(error(&size, input), format!("{input:?} is not a number"));
    }
    assert_eq!(error(&size, "0.49"), "0.49 is too small");
    assert_eq!(error(&size, "384.1"), "384.1 is too large");
    let free = Scalar::Decimal(None);
    assert_eq!(free.parse("-0").unwrap(), json!(0));
    assert_eq!(free.parse("-2.25").unwrap(), json!(-2.25));
    let huge = "9".repeat(60);
    assert_eq!(error(&free, &huge), format!("{huge} is too large"));
}

#[test]
fn whole_numbers_and_depths_name_their_limits() {
    let state = Rc::new(Host::new(vec![]).inspect());
    let open = |name: &str| Draft::open(state.clone(), "1", name).unwrap();
    let set = |name: &str, input: &str| {
        let mut draft = open(name);
        let result = draft.set_scalar(input);
        result.map(|()| draft.root().unwrap().node().arguments)
    };
    for (name, input, value) in [
        ("terminal.baseline_offset", "-64", json!(-64)),
        ("terminal.baseline_offset", " 7 ", json!(7)),
        ("terminal.button_depth", "Enabled", json!(true)),
        ("terminal.button_depth", "false", json!(false)),
        ("terminal.button_depth", "-16", json!(-16)),
        ("scroll_buffer_size", "12", json!(12)),
        ("web.port", "0", json!(0)),
    ] {
        assert_eq!(set(name, input).unwrap(), [value], "{name} {input}");
    }
    for (name, input, message) in [
        (
            "terminal.baseline_offset",
            "1.5",
            r#""1.5" is not a whole number"#,
        ),
        ("terminal.baseline_offset", "65", "65 is too large"),
        ("terminal.baseline_offset", "-65", "-65 is too small"),
        ("terminal.button_depth", "17", "17 is too large"),
        ("terminal.button_depth", "", r#""" is not a whole number"#),
        ("scroll_buffer_size", "0", "0 is too small"),
        ("web.port", "x", r#""x" is not a whole number"#),
        ("ui.rounded_corners", "maybe", "Choose Enabled or Disabled"),
        (
            "pane_frame_style",
            "none",
            "Choose one of the listed values",
        ),
    ] {
        let error = set(name, input).unwrap_err().to_string();
        assert_eq!(error, message, "{name} {input}");
        // A refused value leaves no trace.
        let mut draft = open(name);
        assert!(draft.set_scalar(input).is_err());
        assert!(!draft.sets_value() && !draft.has_edits());
    }
    // Without a limit, a number must still be one that every reader keeps.
    let free = Scalar::Integer {
        minimum: None,
        maximum: None,
    };
    let huge = "9".repeat(30);
    for (input, message) in [
        (huge.clone(), format!("{huge} is too large")),
        (format!("-{huge}"), format!("-{huge} is too small")),
    ] {
        assert_eq!(free.parse(&input).unwrap_err().to_string(), message);
    }
}

#[test]
fn plugin_options_that_their_plugin_would_ignore_are_refused() {
    let alias = |name: &str, options: Vec<Node>| {
        let mut alias = section(name, options);
        alias.properties.insert("location".into(), json!("yinz:x"));
        alias
    };
    let old = node("height", vec![json!("huge")], vec![]);
    let plugins = vec![
        alias("file-finder", vec![old]),
        alias("compact-bar", vec![]),
        alias("web", vec![]),
    ];
    let mut state = Host::new(vec![section("plugins", plugins)]).inspect();
    let options = ["width", "height", "x", "y"].map(|name| format!("plugins.file-finder.{name}"));
    let options = options.iter().map(String::as_str);
    let options = options.chain([
        "plugins.compact-bar.tooltip",
        "plugins.web.title",
        "plugins.file-finder.openers_json",
        "plugins.file-finder.listing_json",
    ]);
    let options = options.map(|name| setting(name, "text", timing::SESSION));
    state.catalog.extend(options);
    let state = Rc::new(state);
    let set = |name: &str, input: &str| {
        let mut draft = Draft::open(state.clone(), "1", &format!("plugins.{name}")).unwrap();
        let result = draft.set_scalar(input).map_err(|error| error.to_string());
        result.map(|()| draft.root().unwrap().node().arguments[0].clone())
    };
    let long = "雪".repeat(64);
    for (name, input, value) in [
        ("file-finder.width", "80", "80"),
        ("file-finder.width", " 80% ", "80%"),
        ("file-finder.x", "0", "0"),
        // An old value can stay.
        ("file-finder.height", "huge", "huge"),
        ("compact-bar.tooltip", "F1", "F1"),
        ("compact-bar.tooltip", "Ctrl h ", "Ctrl h"),
        ("web.title", &long, &long),
        (
            "file-finder.openers_json",
            "{\"pdf\": {\"argv\": [\"zathura\"]}}\n",
            "{\"pdf\": {\"argv\": [\"zathura\"]}}",
        ),
        (
            "file-finder.listing_json",
            r#"{"kind": "file"}"#,
            r#"{"kind": "file"}"#,
        ),
    ] {
        assert_eq!(set(name, input).unwrap(), value, "{name} {input}");
    }
    for (name, input, message) in [
        ("file-finder.width", "wide", "\"wide\" is not a size."),
        ("file-finder.width", "0", "\"0\" is not a size."),
        ("file-finder.height", "0%", "\"0%\" is not a size."),
        ("file-finder.height", "101%", "\"101%\" is not a size."),
        ("file-finder.y", "-5", "\"-5\" is not a distance."),
        ("compact-bar.tooltip", "help", "\"help\" is not a key."),
        (
            "web.title",
            &format!("{long}x"),
            "This title has 65 characters.",
        ),
        ("web.title", "a\tb", "A title cannot have tabs"),
        (
            "file-finder.openers_json",
            "{bad",
            "This is not JSON: key must be a string at line 1 column 2",
        ),
        (
            "file-finder.openers_json",
            r#"{"pdf": {"argv": []}}"#,
            "The file finder cannot use this: opener \"pdf\": argv must contain an executable",
        ),
        (
            "file-finder.listing_json",
            "[1",
            "This is not JSON: EOF while parsing a list",
        ),
        (
            "file-finder.listing_json",
            r#"{"kind": "other"}"#,
            "The file finder cannot use this: invalid listing options",
        ),
    ] {
        let error = set(name, input).unwrap_err();
        assert!(error.starts_with(message), "{name} {input}: {error}");
    }
}

/// The host would refuse these in the words of a file, or the web app would skip them.
#[test]
fn addresses_that_the_web_app_cannot_use_are_refused() {
    let labelled = |name: &str, kind: &str, label: &str| ConfigurationSetting {
        label: label.into(),
        ..setting(name, kind, timing::NEXT_SESSION)
    };
    let state = |entries: Vec<Node>| {
        let mut state = Host::new(vec![section("web", entries)]).inspect();
        state.catalog = vec![
            labelled("web.address", "text", "Listen address"),
            labelled("web.allow_non_loopback", "boolean", "Network access"),
            labelled("web.allowed_origins", "list", "Extra origins"),
        ];
        Rc::new(state)
    };
    let edit = |state: &Rc<ConfigurationSnapshot>, name: &str, input: Option<&str>| {
        let mut draft = Draft::open(state.clone(), "1", name).unwrap();
        let result = match input {
            Some(input) => draft.set_scalar(input),
            None => draft.unset(),
        };
        let arguments = || draft.root().map(|root| root.node().arguments);
        result
            .map(|()| arguments().unwrap_or_default())
            .map_err(|error| error.to_string())
    };
    let access = |enabled: bool| node("allow_non_loopback", vec![json!(enabled)], vec![]);
    let address = |text: &str| node("address", vec![json!(text)], vec![]);
    let closed = [state(vec![]), state(vec![access(false)])];
    let open = state(vec![access(true), address("192.168.1.5")]);
    for state in closed.iter().chain([&open]) {
        for (input, stored) in [
            ("127.0.0.2", "127.0.0.2"),
            (" ::1 ", "::1"),
            ("[::1]", "[::1]"),
        ] {
            assert_eq!(edit(state, "web.address", Some(input)).unwrap(), [stored]);
        }
        for input in ["abc", "localhost", "[::1", "1.2.3", "127.0.0.1:80"] {
            let error = edit(state, "web.address", Some(input)).unwrap_err();
            assert_eq!(error, format!("{input:?} is not an IP address"));
        }
        edit(state, "web.address", None).unwrap();
        edit(state, "web.allow_non_loopback", Some("Enabled")).unwrap();
    }
    for state in &closed {
        assert_eq!(
            edit(state, "web.address", Some("192.168.1.5")).unwrap_err(),
            "Turn on Network access first: other computers can reach 192.168.1.5"
        );
        edit(state, "web.allow_non_loopback", None).unwrap();
    }
    edit(&open, "web.address", Some("0.0.0.0")).unwrap();
    // The address in use needs the access.
    for input in [Some("Disabled"), None] {
        assert_eq!(
            edit(&open, "web.allow_non_loopback", input).unwrap_err(),
            "Change Listen address first: other computers can reach 192.168.1.5"
        );
    }

    let origins = |input| edit(&closed[0], "web.allowed_origins", Some(input));
    let both = "https://my-host:7443\nhttp://b";
    assert_eq!(origins(both).unwrap(), ["https://my-host:7443", "http://b"]);
    for (input, wrong) in [
        ("foo", "foo"),
        ("https://a\nhttps://b/", "https://b/"),
        ("my-host:7443", "my-host:7443"),
    ] {
        assert_eq!(
            origins(input).unwrap_err(),
            format!("{wrong:?} is not an address such as https://my-host:7443")
        );
    }
}

#[test]
fn themes_are_chosen_by_name() {
    let names = section("themes", vec![bare("dark"), bare("light")]);
    let host = Host::new(vec![names]);
    assert_eq!(theme_names(&host.inspect(), "1"), ["dark", "light"]);
    let mut draft = host.draft("theme");
    draft.set_scalar("light").unwrap();
    assert!(draft.set_scalar("drak").is_err());
    // The configuration can name a theme that is gone.
    let old = node("theme", vec![json!("old")], vec![]);
    let host = Host::new(vec![section("themes", vec![bare("dark")]), old]);
    host.draft("theme").set_scalar("old").unwrap();
    assert!(host.draft("theme").set_scalar("older").is_err());
}

#[test]
fn nested_settings_open_and_write_at_their_own_path() {
    let terminal = |size: Value| {
        section(
            "terminal",
            vec![
                node("opacity", vec![json!(0.9)], vec![]),
                node("font_size", vec![size], vec![]),
            ],
        )
    };
    let mut host = Host::new(vec![terminal(json!(12))]);
    let draft = host.draft("terminal.font_size");
    assert_eq!(draft.full_path(), ["terminal", "font_size"]);
    let root = draft.root().unwrap();
    assert_eq!(draft.path(root.id()).unwrap(), ["terminal", "font_size"]);
    assert_eq!(root.node(), node("font_size", vec![json!(12)], vec![]));
    assert_eq!(draft.original(), draft.saved().unwrap());
    assert!(draft.permanent_only());

    for (input, value) in [
        ("13.3", json!(13.3)),
        ("14", json!(14)),
        ("14.5", json!(14.5)),
    ] {
        let edit = host.set("terminal.font_size", input, Destination::Permanent);
        assert_eq!(
            edit.patches,
            [set("terminal/font_size", vec![value.clone()])]
        );
        assert_eq!(host.values("terminal/font_size"), everywhere(vec![value]));
    }
    // The rest of the block stays as it was.
    assert_eq!(
        host.values("terminal/opacity"),
        everywhere(vec![json!(0.9)])
    );

    // An unset one starts from an empty node with the stored name.
    let draft = host.draft("terminal.line_height");
    assert_eq!(draft.root().unwrap().node(), bare("line_height"));
    assert!(draft.original().is_none() && !draft.has_edits());
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());
    host.set("terminal.line_height", "1.2", Destination::Permanent);
    assert_eq!(
        host.values("terminal/line_height"),
        everywhere(vec![json!(1.2)])
    );

    // The host creates the block for the first setting in it.
    let mut empty = Host::new(vec![]);
    empty.set("terminal.font_size", "13.3", Destination::Permanent);
    assert_eq!(
        empty.saved(),
        [section(
            "terminal",
            vec![node("font_size", vec![json!(13.3)], vec![])]
        )]
    );
}

#[test]
fn a_saved_setting_can_be_removed_or_given_back_to_the_file() {
    let file = section("terminal", vec![node("font_size", vec![json!(11)], vec![])]);
    let mut host = Host::new(vec![file]);
    host.set("terminal.font_size", "13.3", Destination::Permanent);

    // A reset leaves the user's own file in charge.
    let draft = host.draft("terminal.font_size");
    let reset = draft.reset_only(draft.root().unwrap().id()).unwrap();
    let edit = host.write(&reset, Destination::Permanent);
    assert!(edit.patches.is_empty());
    assert_eq!(edit.reset, [parts("terminal/font_size")]);
    assert_eq!(
        host.values("terminal/font_size"),
        everywhere(vec![json!(11)])
    );

    // A removal hides the file.
    let mut draft = host.draft("terminal.font_size");
    draft.unset().unwrap();
    assert!(draft.root().is_none() && !draft.sets_value());
    let edit = host.write(&draft, Destination::Permanent);
    assert_eq!(edit.patches, [patch("terminal/font_size", None)]);
    assert_eq!(host.values("terminal/font_size"), [None, None, None]);
    assert_eq!(host.inspect().managed, [parts("terminal/font_size")]);

    // Nothing is left to remove.
    let mut draft = host.draft("terminal.font_size");
    draft.unset().unwrap();
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());
    // A new value takes the place of the removal.
    draft.set_scalar("12.5").unwrap();
    host.write(&draft, Destination::Permanent);
    assert_eq!(
        host.values("terminal/font_size"),
        everywhere(vec![json!(12.5)])
    );
}

#[test]
fn a_setting_in_a_nested_block_reaches_every_client() {
    let corners = "ui/pane_frames/rounded_corners";
    let on = || everywhere(vec![json!(true)]);
    for destination in BOTH {
        let mut host = Host::new(vec![]);
        // Client 2 has a value of its own.
        let own = set(corners, vec![json!(false)]);
        host.clients.insert("2".into(), vec![own]);
        let edit = host.set("ui.rounded_corners", "Enabled", destination.clone());
        assert_eq!(edit.patches, [set(corners, vec![json!(true)])]);
        let permanent = destination == Destination::Permanent;
        let mut expected = on();
        if !permanent {
            expected[0] = None;
        }
        assert_eq!(host.values(corners), expected);

        // The same value again changes nothing for a session. A save writes it once.
        let mut draft = host.draft("ui.rounded_corners");
        draft.set_scalar("Enabled").unwrap();
        assert!(draft.edit(destination).unwrap().is_none());
        let edit = draft.edit(Destination::Permanent).unwrap();
        assert_eq!(edit.is_some(), !permanent);
    }
    // Only the other client differs, so the session edit is still needed.
    let mut host = Host::new(vec![]);
    host.set("ui.rounded_corners", "Enabled", Destination::Permanent);
    host.clients
        .insert("2".into(), vec![set(corners, vec![json!(false)])]);
    let mut draft = host.draft("ui.rounded_corners");
    draft.set_scalar("Enabled").unwrap();
    let edit = draft.edit(Destination::Session).unwrap().unwrap();
    assert_eq!(edit.patches, [set(corners, vec![json!(true)])]);
    // Removing it would drop a value of client 2 that the page did not show.
    let mut draft = host.draft("ui.rounded_corners");
    draft.unset().unwrap();
    let commit = host.try_commit(&draft, Destination::Session).unwrap();
    let [replaced] = commit.replaces() else {
        panic!("{commit:?}");
    };
    assert_eq!(replaced.layer, Layer::Client("2".into()));
    assert_eq!(replaced.path, parts(corners));
    assert_eq!(
        replaced.current,
        [node("rounded_corners", vec![json!(false)], vec![])]
    );
}

#[test]
fn session_changes_are_undone_by_path() {
    let corners = "ui/pane_frames/rounded_corners";
    let mut host = Host::new(vec![]);
    host.set("ui.rounded_corners", "Enabled", Destination::Session);
    let draft = host.draft("ui.rounded_corners");
    let reset = draft.reset_only(draft.root().unwrap().id()).unwrap();
    let edit = host.write(&reset, Destination::Session);
    assert_eq!(edit.reset, [parts(corners)]);
    assert_eq!(host.values(corners), [None, None, None]);
    assert!(host.session.is_empty());

    // A change of the whole section stays, apart from this setting.
    let hidden = node("hide_session_name", vec![json!(true)], vec![]);
    let frames = section(
        "pane_frames",
        vec![node("rounded_corners", vec![json!(true)], vec![]), hidden],
    );
    host.session = vec![patch("ui", Some(section("ui", vec![frames])))];
    let draft = host.draft("ui.rounded_corners");
    let reset = draft.reset_only(draft.root().unwrap().id()).unwrap();
    host.write(&reset, Destination::Session);
    assert_eq!(host.values(corners), [None, None, None]);
    assert_eq!(
        host.values("ui/pane_frames/hide_session_name")[1],
        Some(vec![json!(true)])
    );
}

#[test]
fn only_overrides_that_meet_the_path_need_a_save() {
    let port = node("port", vec![json!(80)], vec![]);
    let address = node("address", vec![json!("::1")], vec![]);
    let mut host = Host::new(vec![section("web", vec![port, address.clone()])]);
    let saves = |host: &Host| {
        let mut draft = host.draft("web.port");
        draft.set_scalar("80").unwrap();
        draft.edit(Destination::Permanent).unwrap().is_some()
    };
    assert!(!saves(&host));
    // A session change of a neighbor in the same block.
    host.session = vec![patch("web/address", Some(address.clone()))];
    assert!(!saves(&host));
    // One around the setting, and one that was undone for the setting only.
    let web = section("web", vec![node("port", vec![json!(80)], vec![]), address]);
    host.session = vec![patch("web", Some(web))];
    assert!(saves(&host));
    host.session.push(Patch {
        path: parts("web/port"),
        node: None,
        reset: true,
    });
    assert!(!saves(&host));
}

#[test]
fn a_draft_cannot_set_and_reset_the_same_path() {
    let block = section("terminal", vec![node("font_size", vec![json!(12)], vec![])]);
    let host = Host::new(vec![block]);
    let mut draft = host.draft("terminal.font_size");
    draft.reset(draft.root().unwrap().id(), true).unwrap();
    // The value on screen adds nothing to the reset.
    draft.set_scalar("12").unwrap();
    let edit = draft.edit(Destination::Permanent).unwrap().unwrap();
    assert_eq!(edit.reset, [parts("terminal/font_size")]);
    assert!(edit.patches.is_empty());
    for change in [
        |draft: &mut Draft| draft.set_scalar("13.3"),
        |draft: &mut Draft| draft.unset(),
    ] {
        change(&mut draft).unwrap();
        let mut fresh = host.inspect();
        fresh.revision = "fresh".into();
        let rebased = draft.rebase(Rc::new(fresh)).unwrap();
        for refused in [
            draft.edit(Destination::Permanent).map(drop),
            draft.commit(Destination::Permanent).map(drop),
            rebased.edit(Destination::Permanent).map(drop),
        ] {
            let error = refused.unwrap_err().to_string();
            assert!(error.contains("overlap"), "{error}");
            assert!(error.contains("font_size"), "{error}");
        }
    }
}

#[test]
fn settings_that_a_session_does_not_read_are_only_saved() {
    let block = section("terminal", vec![node("font_size", vec![json!(12)], vec![])]);
    let host = Host::new(vec![block]);
    for name in ["terminal.font_size", "scroll_buffer_size", "web.port"] {
        let mut draft = host.draft(name);
        assert!(draft.permanent_only(), "{name}");
        draft.set_scalar("4").unwrap();
        let error = draft.commit(Destination::Session).unwrap_err().to_string();
        assert!(error.contains("saved permanently"), "{error}");
        assert!(host.try_commit(&draft, Destination::Permanent).is_ok());
    }
    let draft = host.draft("terminal.font_size");
    let reset = draft.reset_only(draft.root().unwrap().id()).unwrap();
    assert!(reset.edit(Destination::Session).is_err());
    for name in ["ui.rounded_corners", "plugins.status-bar.classic", "ui"] {
        assert!(!host.draft(name).permanent_only(), "{name}");
    }
    let mut state = host.inspect();
    state.sections = vec!["env".into(), "plugin_runners".into(), "hooks".into()];
    let timing_of = |state: &ConfigurationSnapshot, name: &str| {
        let draft = Draft::open(Rc::new(state.clone()), "1", name).unwrap();
        (draft.timing().map(str::to_owned), draft.permanent_only())
    };
    assert_eq!(timing_of(&state, "env"), (None, true));
    assert_eq!(timing_of(&state, "hooks"), (None, false));
    let runners = timing::RUNNERS.to_owned();
    state
        .section_timing
        .insert("plugin_runners".into(), runners.clone());
    assert_eq!(timing_of(&state, "plugin_runners"), (Some(runners), true));
}

#[test]
fn lists_take_one_entry_from_each_line() {
    let mut host = Host::new(vec![]);
    let features = "terminal/font_features";
    let edit = host.set(
        "terminal.font_features",
        "ss01\n\n  -calt  \n",
        Destination::Permanent,
    );
    let tags = vec![json!("ss01"), json!("-calt")];
    assert_eq!(edit.patches, [set(features, tags.clone())]);
    assert_eq!(host.values(features), everywhere(tags));

    // No features is a value. It is not the same as no setting.
    let edit = host.set("terminal.font_features", "", Destination::Permanent);
    assert_eq!(edit.patches, [set(features, vec![])]);
    assert_eq!(host.values(features), everywhere(vec![]));
    let mut fresh = Host::new(vec![]);
    fresh.set("terminal.font_features", "", Destination::Permanent);
    assert_eq!(fresh.values(features), everywhere(vec![]));

    // The host leaves out an empty web list.
    let hosts = "web/allowed_hosts";
    // Users type lists with commas too.
    host.set(
        "web.allowed_hosts",
        "a.example, b.example,",
        Destination::Permanent,
    );
    assert_eq!(
        host.values(hosts),
        everywhere(vec![json!("a.example"), json!("b.example")])
    );
    host.set(
        "web.allowed_hosts",
        "a.example\nb.example",
        Destination::Permanent,
    );
    assert_eq!(
        host.values(hosts),
        everywhere(vec![json!("a.example"), json!("b.example")])
    );
    let edit = host.set("web.allowed_hosts", " \n", Destination::Permanent);
    assert_eq!(edit.patches, [patch(hosts, None)]);
    assert_eq!(host.values(hosts), [None, None, None]);

    assert!(host.draft("web.port").set_list(&["1"]).is_err());
    assert!(host.draft("ui").set_list(&[]).is_err());
    assert!(host.draft("ui").unset().is_err());
    assert!(host.draft("ui").set_scalar("x").is_err());
}

#[test]
fn plugin_options_have_the_form_of_the_host_below_an_existing_alias() {
    for destination in BOTH {
        let mut host = Host::new(vec![status_bar(vec![])]);
        let edit = host.set("plugins.status-bar.classic", "Enabled", destination.clone());
        let classic = "plugins/status-bar/classic";
        assert_eq!(edit.patches, [set(classic, vec![json!(true)])]);
        host.set("plugins.status-bar.rows", "2", destination.clone());
        assert_eq!(
            host.values("plugins/status-bar/rows")[1],
            Some(vec![json!("2")])
        );
        // The alias keeps its location.
        let state = host.inspect();
        let alias = leaf(&state.clients["2"], &parts("plugins/status-bar")).unwrap();
        assert_eq!(alias.unwrap().properties["location"], "yinz:status-bar");
        // A name that looks like a switch comes back as one.
        let edit = host.set("plugins.status-bar.title", "false", destination.clone());
        let title = "plugins/status-bar/title";
        assert_eq!(edit.patches, [set(title, vec![json!(false)])]);
        // The stored value is the same one.
        let mut draft = host.draft("plugins.status-bar.classic");
        draft.set_scalar("Enabled").unwrap();
        assert!(draft.edit(destination).unwrap().is_none());
    }
    // Without the alias, the host would create one that has no location.
    let mut host = Host::new(vec![section("plugins", vec![])]);
    let refuse = |host: &Host, destination: Destination| {
        let mut draft = host.draft("plugins.status-bar.classic");
        draft.set_scalar("Enabled").unwrap();
        let error = draft.commit(destination).unwrap_err().to_string();
        assert!(error.contains("has no \"status-bar\""), "{error}");
    };
    refuse(&host, Destination::Session);
    refuse(&host, Destination::Permanent);
    // Only the session has it.
    let alias = status_bar(vec![]).children.remove(0);
    host.session = vec![patch("plugins/status-bar", Some(alias))];
    refuse(&host, Destination::Permanent);
    let mut draft = host.draft("plugins.status-bar.classic");
    draft.set_scalar("Enabled").unwrap();
    host.write(&draft, Destination::Session);
}

#[test]
fn a_save_that_another_file_decides_is_refused_for_values_and_removals() {
    let mut host = Host::new(vec![]);
    host.later = vec![set("terminal/font_size", vec![json!(10)])];
    let mut value = host.draft("terminal.font_size");
    value.set_scalar("13.3").unwrap();
    let mut removal = host.draft("terminal.font_size");
    removal.unset().unwrap();
    for draft in [value, removal] {
        let result = host.try_commit(&draft, Destination::Permanent);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Nothing was saved"), "{error}");
        assert!(error.contains("terminal.font_size"), "{error}");
    }
    // The value that the other file has is there already.
    let mut draft = host.draft("terminal.font_size");
    draft.set_scalar("10.0").unwrap();
    host.write(&draft, Destination::Permanent);
}

/// The host can spell a value in its own way. A session cannot show how for a saved setting.
#[test]
fn a_saved_value_that_the_host_spells_in_another_way_is_accepted() {
    let host = Host::new(vec![section(
        "web",
        vec![node("address", vec![json!("127.0.0.1")], vec![])],
    )]);
    let mut draft = host.draft("web.address");
    draft.set_scalar("0:0:0:0:0:0:0:1").unwrap();
    let respelled = |edit: &Edit| {
        let mut edit = edit.clone();
        for patch in &mut edit.patches {
            patch.node.as_mut().unwrap().arguments = vec![json!("::1")];
        }
        host.clone().apply(&edit).unwrap()
    };
    let pending = draft.commit(Destination::Permanent).unwrap();
    let commit = settled(draft.snapshot(), pending, |_, edit| respelled(edit)).unwrap();
    assert_eq!(commit.replaces(), []);
}

fn newer_values(draft: &Draft, destination: &Destination) -> Vec<(Layer, Vec<Value>, Vec<Value>)> {
    let arguments = |nodes: &[Node]| {
        nodes
            .iter()
            .flat_map(|node| node.arguments.clone())
            .collect()
    };
    let newer = draft.newer(destination).unwrap().into_iter();
    newer
        .map(|newer| (newer.layer, arguments(&newer.opened), arguments(&newer.now)))
        .collect()
}

#[test]
fn a_rebased_setting_tells_whether_its_own_value_changed() {
    let block = section("terminal", vec![node("font_size", vec![json!(12)], vec![])]);
    let permanent = Destination::Permanent;
    let mut host = Host::new(vec![block]);
    let mut draft = host.draft("terminal.font_size");
    draft.set_scalar("14").unwrap();
    // Someone changed a neighbor. The form can continue.
    host.set("terminal.line_height", "1.2", permanent.clone());
    let rebased = draft.rebase(Rc::new(host.inspect())).unwrap();
    assert_eq!(rebased.newer(&permanent).unwrap(), []);
    assert_eq!(rebased.root().unwrap().node().arguments, [json!(14)]);
    let commit = host.try_commit(&rebased, permanent.clone()).unwrap();
    assert_eq!(commit.replaces(), []);

    // Someone else saved another value.
    host.set("terminal.font_size", "13.3", permanent.clone());
    let rebased = draft.rebase(Rc::new(host.inspect())).unwrap();
    let client = Layer::Client("1".into());
    let change = (vec![json!(12)], vec![json!(13.3)]);
    assert_eq!(
        newer_values(&rebased, &permanent),
        [
            (client, change.0.clone(), change.1.clone()),
            (Layer::Saved, change.0, change.1)
        ]
    );
    let path = parts("terminal/font_size");
    assert_eq!(rebased.newer(&permanent).unwrap()[0].path, path);
    let commit = host.try_commit(&rebased, permanent.clone()).unwrap();
    assert!(!commit.replaces().is_empty());
    // The user has now seen it.
    let accepted = rebased.accept();
    assert_eq!(accepted.newer(&permanent).unwrap(), []);
    assert!(accepted.sets_value());
    host.write(&accepted, permanent.clone());
    assert_eq!(
        host.values("terminal/font_size"),
        everywhere(vec![json!(14)])
    );

    // The same value from someone else needs no question.
    let rebased = draft.rebase(Rc::new(host.inspect())).unwrap();
    assert_eq!(rebased.newer(&permanent).unwrap(), []);
}

#[test]
fn a_rebased_removal_or_reset_of_a_setting_reports_a_newer_value() {
    let corners = "ui/pane_frames/rounded_corners";
    let mut host = Host::new(vec![]);
    host.set("ui.rounded_corners", "Disabled", Destination::Session);
    let mut removal = host.draft("ui.rounded_corners");
    removal.unset().unwrap();
    let reset = host.draft("ui.rounded_corners");
    let reset = reset.reset_only(reset.root().unwrap().id()).unwrap();
    host.set("ui.rounded_corners", "Enabled", Destination::Session);
    for draft in [&removal, &reset] {
        let rebased = draft.rebase(Rc::new(host.inspect())).unwrap();
        let client = Layer::Client("1".into());
        let expected = [(client, vec![json!(false)], vec![json!(true)])];
        // Only the session changed.
        for destination in BOTH {
            assert_eq!(newer_values(&rebased, &destination), expected);
        }
        host.clone().write(&rebased.accept(), Destination::Session);
    }
    // Someone else removed it already.
    let mut host = host.clone();
    let shown = host.draft("ui.rounded_corners");
    let edit = shown.reset_only(shown.root().unwrap().id()).unwrap();
    host.write(&edit, Destination::Session);
    let rebased = removal.rebase(Rc::new(host.inspect())).unwrap();
    assert_eq!(rebased.newer(&Destination::Session).unwrap(), []);
    assert_eq!(host.values(corners), [None, None, None]);
}
