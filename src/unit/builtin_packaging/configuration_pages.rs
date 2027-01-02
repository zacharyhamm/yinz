//! The configuration pages over the real editor, as a user goes through them.

use super::{
    values::{inputs, NO_BINDINGS, SHIPPED},
    *,
};
use std::collections::BTreeSet;
use yinz_builtins::{
    configuration_drafts::{Inspection, Origin, State},
    configuration_palette::ConfigurationPalette,
};
use yinz_plugin_sdk::{
    palette::{Action, Command, Field, Message, Reply, Scope, Values, View},
    testing::{parent, Harness},
    Actor, PluginCommand,
};
use yinz_types::configuration::{CATEGORIES, OTHER};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
pub(super) const SESSION: &str = "Apply to this session";
const PERMANENT: &str = "Save permanently";

/// One opening of the palette.
pub(super) struct Pages {
    pub(super) host: Rc<RefCell<Host>>,
    /// The edits that were not previews.
    edits: Rc<RefCell<Vec<Edit>>>,
    harness: Harness<ConfigurationPalette>,
    /// The open views with their IDs. The last one is on screen.
    pub(super) open: Vec<(u64, View)>,
    revision: u64,
    /// What the last write said.
    notice: String,
}

impl Pages {
    pub(super) fn new(host: Host) -> Self {
        let host = Rc::new(RefCell::new(host));
        let edits = Rc::new(RefCell::new(vec![]));
        let mut harness = Harness::start(ConfigurationPalette, parent()).unwrap();
        let (answering, written) = (host.clone(), edits.clone());
        // Tests drain the edit log between writes. The revision must keep advancing.
        let version = std::cell::Cell::new(0);
        harness.respond_with(move |command| {
            let revision = || format!("revision {}", version.get());
            let current = |state: ConfigurationSnapshot| ConfigurationSnapshot {
                revision: revision(),
                ..state
            };
            let state =
                |theme: Option<&str>| Ok(json!(current(answering.borrow().inspect_theme(theme))));
            match command {
                PluginCommand::GetConfigurationRevision => Ok(json!(revision())),
                PluginCommand::InspectConfiguration(theme) => state(theme.as_deref()),
                PluginCommand::EditConfiguration(edit) => {
                    let (_, after, _) = answering.borrow().try_stage(edit)?;
                    if edit.preview {
                        return Ok(json!(current(after)));
                    }
                    answering.borrow_mut().write(edit);
                    version.set(version.get() + 1);
                    written.borrow_mut().push(edit.clone());
                    state(None)
                },
                _ => Ok(Value::Null),
            }
        });
        let loaded = harness.load(CLIENT, BTreeMap::new(), false).unwrap();
        loaded.value.unwrap();
        let mut pages = Self {
            host,
            edits,
            harness,
            open: vec![],
            revision: 0,
            notice: String::new(),
        };
        let root = pages.discover(0, None, "");
        assert_eq!(root.len(), 1);
        pages.execute(0, &root[0].handle, None).unwrap();
        pages
    }

    fn send(&mut self, view: u64, message: impl FnOnce(Scope) -> Message) -> Result<Reply, String> {
        self.revision += 1;
        let scope = Scope {
            registration: "palette:1".into(),
            opening: 1,
            view,
            revision: self.revision,
        };
        let sent = self.harness.palette(CLIENT, message(scope)).unwrap();
        sent.value.unwrap();
        let last = self.harness.commands().last().unwrap().decoded.clone();
        let Some(PluginCommand::CommandPalette(Command::Reply { result, .. })) = last else {
            panic!("no reply: {last:?}");
        };
        result
    }

    fn discover(&mut self, view: u64, source: Option<String>, query: &str) -> Vec<Action> {
        let reply = self.send(view, |scope| Message::Discover {
            scope,
            context: context(),
            query: query.into(),
            source,
        });
        match reply {
            Ok(Reply::Actions { actions }) => actions,
            reply => panic!("{reply:?}"),
        }
    }

    fn execute(&mut self, view: u64, handle: &str, values: Option<Values>) -> Result<(), String> {
        let reply = self.send(view, |scope| Message::Execute {
            scope,
            context: context(),
            handle: handle.into(),
            values,
        });
        let opened = match reply? {
            Reply::View { view } => Some(view),
            Reply::Return {
                to,
                notification,
                view,
            } => {
                self.open.retain(|(id, _)| *id <= to);
                assert_eq!(self.top(), to);
                self.notice = notification;
                view
            },
            reply => panic!("{reply:?}"),
        };
        // The host numbers views as they open. A closed one does not give its number back.
        self.open.extend(opened.map(|view| (self.revision, view)));
        Ok(())
    }

    fn top(&self) -> u64 {
        self.open.last().map_or(0, |(id, _)| *id)
    }

    fn view(&self) -> &View {
        &self.open.last().unwrap().1
    }

    /// The rows of the list on screen.
    pub(super) fn search(&mut self, query: &str) -> Vec<Action> {
        let View::Actions { source, .. } = self.view() else {
            panic!("{:?}", self.view());
        };
        let source = source.clone();
        self.discover(self.top(), source, query)
    }

    pub(super) fn choose(&mut self, action: &Action) {
        self.execute(self.top(), &action.handle, None).unwrap();
    }

    /// Search the home page and open the result with this ID.
    pub(super) fn find(&mut self, query: &str, id: &str) {
        self.open.truncate(1);
        let found = self.search(query);
        let action = found.iter().find(|action| action.id == id);
        let action = action.unwrap_or_else(|| panic!("no {id} for {query}"));
        self.choose(action);
    }

    pub(super) fn form(&self) -> Form {
        match self.view().clone() {
            View::Form {
                title,
                description,
                fields,
                submit_label,
                handle,
                actions,
                confirmation,
            } => Form {
                title: plain(&title),
                description: plain(&description),
                fields,
                submit_label,
                handle,
                actions,
                confirmation,
            },
            view => panic!("{view:?}"),
        }
    }

    /// Press one of the buttons that write the form.
    pub(super) fn press(&mut self, button: &str, values: Values) {
        let form = self.form();
        let handle = match &form.submit_label {
            label if label == button => &form.handle,
            _ => &form.button(button).handle,
        };
        self.execute(self.top(), handle, Some(values)).unwrap();
    }

    pub(super) fn edits(&self) -> Vec<Edit> {
        self.edits.take()
    }
}

pub(super) struct Form {
    pub(super) title: String,
    pub(super) description: String,
    pub(super) fields: Vec<Field>,
    submit_label: String,
    handle: String,
    actions: Vec<Action>,
    confirmation: bool,
}

impl Form {
    fn button(&self, label: &str) -> &Action {
        let action = self.actions.iter().find(|action| action.label == label);
        action.unwrap_or_else(|| panic!("no {label} in {}", self.title))
    }

    /// The places that this form can write to.
    fn places(&self) -> Vec<&'static str> {
        let labels = self.actions.iter().map(|action| action.label.as_str());
        let labels: Vec<_> = labels.chain([self.submit_label.as_str()]).collect();
        let mut places = vec![SESSION, PERMANENT];
        places.retain(|place| labels.contains(place));
        places
    }

    /// What it sends when the user changes nothing.
    fn unchanged(&self) -> Values {
        let fields = self.fields.iter();
        fields
            .map(|field| (field.id().to_owned(), initial(field)))
            .collect()
    }

    fn value(&self) -> String {
        initial(&self.fields[0])
    }
}

pub(super) fn initial(field: &Field) -> String {
    match field {
        Field::Input { initial_value, .. }
        | Field::Text { initial_value, .. }
        | Field::Directory { initial_value, .. } => initial_value.clone(),
        Field::Choice { initial_value, .. } => initial_value.clone().unwrap(),
    }
}

fn context() -> yinz_plugin_sdk::palette::Context {
    serde_json::from_value(
        json!({"clientId": 1, "paneId": {"Terminal": 4}, "tabId": 7, "currentProject": null}),
    )
    .unwrap()
}

/// Text without the escapes that keep it from being read as Markdown.
fn plain(text: &str) -> String {
    text.replace("&#10;", "\n").replace('\\', "")
}

fn cells(action: &Action) -> Vec<String> {
    let cells = action.cells.iter().flatten();
    cells.map(|cell| plain(cell)).collect()
}

/// A configuration with an entry in every section.
fn full() -> Host {
    let config = r#"
env { EDITOR "vim"; }
plugin_runners { deno "deno" "run"; }
overlay_tab_plugins { "yinz:configuration" label="Settings"; }
plugin_text_sizes { "yinz:strider" "80%"; }
"#;
    Host::new(config, "")
}

#[test]
fn configuration_pages_lead_to_every_setting_and_section() {
    let mut pages = Pages::new(full());
    let state = pages.host.borrow().inspect();
    let mut listed = BTreeMap::new();
    for category in pages.search("") {
        let row = cells(&category);
        let about = CATEGORIES.iter().find(|(name, _)| *name == row[0]);
        assert_eq!(about.map(|(_, about)| *about), Some(row[3].as_str()));
        pages.choose(&category);
        let mut names = BTreeSet::new();
        for action in pages.search("") {
            let row = cells(&action);
            // Without a change there is nothing to say about hundreds of themes.
            assert_eq!(row[1].is_empty(), action.id == "themes", "{row:?}");
            assert!(row[3].ends_with('.'), "{row:?} has no explanation");
            assert!(names.insert(row[0].clone()), "{row:?} is there twice");
            let earlier = listed.insert(action.id, row);
            assert_eq!(earlier, None);
        }
        pages.open.pop();
    }
    let settings = state.catalog.iter();
    let settings = settings.filter(|setting| setting.category != OTHER);
    let settings = settings.map(|setting| setting.name.clone());
    let expected: BTreeSet<_> = settings.chain(state.sections.clone()).collect();
    assert_eq!(listed.keys().cloned().collect::<BTreeSet<_>>(), expected);

    // Its name finds each, also those that a category lists only while they are set.
    let other = state.catalog.iter();
    let other = other.filter(|setting| setting.category == OTHER);
    let other = other.map(|setting| (setting.name.clone(), setting.label.clone()));
    let labels = listed.into_iter().map(|(id, row)| (id, row[0].clone()));
    for (id, label) in labels.chain(other) {
        let found = pages.search(&label);
        let index = found.iter().position(|action| action.id == id);
        let index = index.unwrap_or_else(|| panic!("no {id} for {label}"));
        let earlier = &found[..index];
        assert!(
            earlier.iter().all(|action| plain(&action.label) == label),
            "{label} comes after {earlier:?}"
        );
    }
}

#[test]
fn configuration_search_explains_every_entry_of_a_section() {
    let mut pages = Pages::new(full());
    for query in [
        "plugin",
        "background",
        "hook",
        "menu item",
        "input mode",
        "alt",
    ] {
        let found = pages.search(query);
        assert!(found.len() > 1, "{query}");
        for action in found.iter().filter(|action| !action.status) {
            let row = cells(action);
            // Hundreds of themes would all say the same.
            let theme = row[0].starts_with("Theme: ");
            assert!(theme || !row[3].is_empty(), "{row:?} has no explanation");
        }
    }
}

/// A new part of the configuration needs a page or a reason here.
#[test]
fn configuration_pages_cover_every_block_of_a_file() {
    let state = Host::new("", "").inspect();
    let reachable = |name: &str| {
        let mut paths = state.catalog.iter().map(ConfigurationSetting::full_path);
        state.sections.iter().any(|section| section == name) || paths.any(|path| path[0] == name)
    };
    let model = serde_json::to_value(Config::default()).unwrap();
    let options = model["options"].as_object().unwrap().keys();
    let blocks = model.as_object().unwrap().keys().chain(options);
    for block in blocks {
        let block = match block.as_str() {
            // Its values are nodes of their own.
            "options" => continue,
            // A property of `load_plugins`.
            "background_plugins_cleared" => continue,
            // The palette has pages of its own for macros.
            "macros" => continue,
            "background_plugins" => "load_plugins",
            block => block,
        };
        assert!(reachable(block), "{block}");
    }
    // The shipped file names the rest in comments.
    let shipped = std::str::from_utf8(yinz_config::assets::DEFAULT_CONFIG).unwrap();
    let document: kdl::KdlDocument = shipped.parse().unwrap();
    for node in document.nodes() {
        assert!(reachable(node.name().value()), "{node}");
    }
    // These pages write it, so it is not a setting.
    assert!(!reachable(editor::EDITS_BLOCK));
}

#[test]
fn configuration_pages_find_every_binding_of_the_default_configuration() {
    let mut pages = Pages::new(Host::new("", ""));
    let state = pages.host.borrow().inspect();
    let modes = state.clients["1"].iter();
    let modes = modes.filter(|node| node.name == "keybinds");
    let modes: Vec<_> = modes.flat_map(|node| &node.children).collect();
    let bindings: usize = modes.iter().map(|mode| mode.children.len()).sum();
    assert!(bindings > 100, "expected the full default keybinding tree");
    let all = pages.search("keybinding");
    assert_eq!(all.len(), 100);
    let more = all.last().unwrap();
    assert!(more.status);
    assert!(plain(&more.label).starts_with("Showing 99 of "), "{more:?}");
    let quit = pages.search("keybinding quit");
    assert!(!quit.is_empty() && quit.len() < 100);
    // The last ones can be found, although the list stops before them.
    let last = pages.search(&format!("keybinding {}", modes.last().unwrap().name));
    assert!(!last.is_empty());
}

/// Every page of a section opens, and submits without a change write nothing.
mod configuration_section_pages_write_nothing_without_a_change {
    use super::*;

    macro_rules! sections {
        ($($name:ident)*) => {
            const TESTED: &[&str] = &[$(stringify!($name)),*];
            $(
                #[test]
                fn $name() {
                    check(stringify!($name));
                }
            )*
        };
    }
    sections!(keybinds context_menu env plugins load_plugins overlay_tab_plugins
        plugin_text_sizes hooks plugin_runners);

    fn check(section: &str) {
        let mut pages = Pages::new(full());
        pages.find(section, section);
        let View::Actions { description, .. } = pages.view() else {
            panic!("{:?}", pages.view());
        };
        assert!(description.ends_with('.'), "{section} has no explanation");
        assert!(visit(&mut pages) > 0, "{section} has no form");
    }

    #[test]
    fn every_section_has_a_test() {
        let mut sections = editor::SECTIONS.to_vec();
        // The pages of a theme read its colors, so they have tests of their own.
        sections.retain(|section| *section != "themes");
        let tested: BTreeSet<_> = TESTED.iter().copied().collect();
        assert_eq!(sections.into_iter().collect::<BTreeSet<_>>(), tested);
    }
}

/// Submit the forms below the list on screen, without a change. Returns how many there are.
fn visit(pages: &mut Pages) -> usize {
    let rows = pages.search("").into_iter();
    let rows = rows.filter(|row| row.cells.is_some());
    let mut forms = 0;
    // Lists of bindings are long, and all of their pages are made the same way.
    for row in rows.take(5) {
        let depth = pages.open.len();
        pages.choose(&row);
        if matches!(pages.view(), View::Actions { .. }) {
            forms += visit(pages);
        } else {
            let form = pages.form();
            assert!(!form.description.is_empty(), "{}", form.title);
            let page = pages.open.clone();
            for place in form.places() {
                pages.press(place, form.unchanged());
                assert_eq!(pages.notice, "No change", "{} {place}", form.title);
                pages.open.clone_from(&page);
            }
            forms += 1;
        }
        pages.open.truncate(depth);
    }
    assert_eq!(pages.edits(), []);
    forms
}

/// The page of a setting shows what it writes. Each takes several edits, so this is split to run
/// in parallel.
mod configuration_setting_pages_write_what_they_show {
    use super::*;

    const PARTS: usize = 48;

    macro_rules! parts {
        ($($name:ident $index:literal)*) => {
            const TESTED: &[usize] = &[$($index),*];
            $(
                #[test]
                fn $name() {
                    check($index);
                }
            )*
        };
    }
    parts!(
        part_01 0 part_02 1 part_03 2 part_04 3 part_05 4 part_06 5 part_07 6 part_08 7
        part_09 8 part_10 9 part_11 10 part_12 11 part_13 12 part_14 13 part_15 14 part_16 15
        part_17 16 part_18 17 part_19 18 part_20 19 part_21 20 part_22 21 part_23 22 part_24 23
        part_25 24 part_26 25 part_27 26 part_28 27 part_29 28 part_30 29 part_31 30 part_32 31
        part_33 32 part_34 33 part_35 34 part_36 35 part_37 36 part_38 37 part_39 38 part_40 39
        part_41 40 part_42 41 part_43 42 part_44 43 part_45 44 part_46 45 part_47 46 part_48 47
    );

    fn check(part: usize) {
        let mut pages = Pages::new(Host::new(NO_BINDINGS, ""));
        let state = pages.host.borrow().inspect();
        for setting in state.catalog.iter().skip(part).step_by(PARTS) {
            let places = check_defaults(&mut pages, setting);
            check_writes(&mut pages, setting, &state, places);
        }
    }

    #[test]
    fn every_part_has_a_test() {
        assert_eq!(TESTED, Vec::from_iter(0..PARTS));
    }
}

/// Either of the two settings for pane frames can turn them off, which is then what the other one
/// does without a value. The list and the page say the same.
#[test]
fn configuration_frame_settings_show_the_default_that_applies() {
    let frames = ("pane_frames", "Pane frames");
    let style = ("pane_frame_style", "Frame style");
    for (config, (name, label), default, why) in [
        ("", frames, "Enabled", ""),
        ("", style, "titles", ""),
        (
            "pane_frame_style \"none\"",
            frames,
            "Disabled",
            "The default is Disabled while Frame style is none.",
        ),
        (
            "pane_frames false",
            style,
            "none",
            "The default is none while Pane frames is Disabled.",
        ),
    ] {
        let mut pages = Pages::new(Host::new(config, ""));
        let rows = pages.search(name);
        let row = rows.iter().find(|row| row.id == name).unwrap();
        assert_eq!(cells(row)[..3], [label, default, "Default"], "{config}");
        pages.choose(row);
        let form = pages.form();
        assert_eq!(form.value(), format!("Default ({default})"));
        assert!(form.description.contains(why), "{}", form.description);
        assert_eq!(why.is_empty(), !form.description.contains("The default is"));

        // Back to the default from a value of its own.
        let other = match (name, default) {
            ("pane_frame_style", _) => "full",
            (_, "Enabled") => "Disabled",
            _ => "Enabled",
        };
        pages.press(SESSION, Values::from([("value".into(), other.into())]));
        pages.find(name, name);
        let default_line = format!("Default: {default}");
        assert!(pages.form().description.contains(&default_line));
        let value = format!("Default ({default})");
        pages.press(SESSION, Values::from([("value".into(), value)]));
        assert_eq!(
            pages.notice,
            format!("{label}: {default}, the default (this session)")
        );
    }
}

/// Open the entry of a section by the IDs of its rows.
fn open_entry(pages: &mut Pages, section: &str, rows: &[&str]) {
    pages.find(section, section);
    for id in rows {
        let found = pages.search("");
        let row = found.iter().find(|row| row.id == *id);
        pages.choose(row.unwrap_or_else(|| panic!("no {id} in {section}")));
    }
}

/// Press a button of the form on screen, with this field changed.
fn press_with(pages: &mut Pages, button: &str, change: Option<(&str, &str)>) {
    let mut values = pages.form().unchanged();
    if let Some((field, value)) = change {
        let old = values.insert(field.into(), value.into());
        assert!(old.is_some(), "no field {field}");
    }
    pages.press(button, values);
}

#[test]
fn configuration_pages_save_a_renamed_key_in_place_of_the_old_one() {
    let keys = ["bind:[\"Alt f\"]", "bind:[\"Ctrl y\"]"];
    check_rename("keybinds", &["normal"], keys, "key", ["Alt f", "Ctrl y"]);
}

#[test]
fn configuration_pages_save_a_renamed_plugin_in_place_of_the_old_one() {
    let plugins = ["plugin:foo", "plugin:bar"];
    check_rename("plugins", &[], plugins, "name", ["foo", "bar"]);
}

/// The shipped configuration runs `yinz:link`, and a file adds it with options of its own.
#[test]
fn configuration_pages_change_one_of_two_entries_for_a_background_plugin() {
    let config = r#"load_plugins { "yinz:link" { example "x"; }; }"#;
    let mut pages = Pages::new(Host::new(config, ""));
    let links = |nodes: &[Node]| -> Vec<Vec<Value>> {
        let list = nodes.iter().find(|node| node.name == "load_plugins");
        let entries = list.unwrap().children.iter();
        let links = entries.filter(|entry| entry.name == "yinz:link");
        links
            .map(|link| {
                let options = link.children.iter();
                options.map(|option| option.arguments[0].clone()).collect()
            })
            .collect()
    };
    let both = |value: &str| vec![vec![], vec![json!(value)]];
    let before = pages.host.borrow().inspect();
    assert_eq!(links(&before.saved), both("x"));

    pages.find("load_plugins", "load_plugins");
    let found = pages.search("");
    let rows: Vec<_> = found.iter().filter(|row| row.cells.is_some()).collect();
    let ids: BTreeSet<_> = rows.iter().map(|row| &row.id).collect();
    assert_eq!(ids.len(), rows.len());
    let names: Vec<_> = rows.iter().map(|row| cells(row)[0].clone()).collect();
    assert!(names.contains(&"link (no options)".into()), "{names:?}");
    assert!(names.contains(&"link (example x)".into()), "{names:?}");

    open_entry(&mut pages, "load_plugins", &["plugin:2:yinz:link"]);
    press_with(&mut pages, SESSION, Some(("options", "example y")));
    let session = pages.host.borrow().inspect();
    assert_eq!(session.saved, before.saved);
    for nodes in session.clients.values() {
        assert_eq!(links(nodes), both("y"));
    }

    open_entry(&mut pages, "load_plugins", &["plugin:2:yinz:link"]);
    press_with(&mut pages, PERMANENT, None);
    let question = pages.form();
    assert!(question.confirmation);
    assert_eq!(
        question.title,
        "link is saved with other options. Replace them?"
    );
    assert_eq!(question.description, "Saved: example x");
    pages.press(&question.submit_label, Values::new());
    let after = pages.host.borrow().inspect();
    assert_eq!(links(&after.saved), both("y"));
    assert_eq!(after.clients, session.clients);
}

/// Such an entry has no path of its own, so the editor writes the whole section for it. Each place
/// takes many pages, so it has a test of its own.
#[test]
fn configuration_pages_bring_back_one_of_two_entries_for_a_background_plugin_in_the_session() {
    check_background_restore(SESSION, "Undo session change");
}

#[test]
fn configuration_pages_bring_back_one_of_two_saved_entries_for_a_background_plugin() {
    check_background_restore(PERMANENT, "Forget saved change");
}

/// The rows for removed entries on the page of the background plugins.
fn removed_background(pages: &mut Pages) -> Vec<String> {
    pages.find("load_plugins", "load_plugins");
    let rows = pages.search("removed").into_iter();
    let rows = rows.filter(|row| row.id.starts_with("removed:"));
    rows.map(|row| row.id).collect()
}

/// What each client and the saved configuration hold.
fn layers(pages: &Pages) -> Vec<Vec<Node>> {
    // The order of these entries has no meaning.
    let ordered = |nodes: &Vec<Node>| {
        let mut nodes = sorted(nodes);
        let list = nodes.iter_mut().find(|node| node.name == "load_plugins");
        let entries = &mut list.unwrap().children;
        entries.sort_by_key(|entry| json!(entry).to_string());
        nodes
    };
    let state = pages.host.borrow().inspect();
    state
        .clients
        .values()
        .chain([&state.saved])
        .map(ordered)
        .collect()
}

fn check_background_restore(destination: &str, take_back: &str) {
    let config = format!(r#"{NO_BINDINGS}; load_plugins {{ "yinz:link" {{ example "x"; }}; }}"#);
    let store = "removed:project-store";
    let link = "removed:yinz:link";
    let mut pages = Pages::new(Host::new(&config, ""));
    let before = layers(&pages);
    for row in ["plugin:project-store", "plugin:2:yinz:link"] {
        open_entry(&mut pages, "load_plugins", &[row]);
        press_with(&mut pages, "Remove background plugin…", None);
        press_with(&mut pages, destination, None);
    }
    let mut rows = removed_background(&mut pages);
    rows.sort();
    assert_eq!(rows, [store, link]);
    open_entry(&mut pages, "load_plugins", &[link]);
    press_with(&mut pages, "Restore", None);
    assert!(pages.notice.contains("link (example x) restored"));
    assert_eq!(removed_background(&mut pages), [store]);

    open_entry(&mut pages, "load_plugins", &["plugin:2:yinz:link"]);
    press_with(&mut pages, destination, Some(("options", "example y")));
    assert_eq!(removed_background(&mut pages), [store]);
    open_entry(&mut pages, "load_plugins", &["plugin:2:yinz:link"]);
    press_with(&mut pages, take_back, None);
    assert_eq!(removed_background(&mut pages), [store]);
    open_entry(&mut pages, "load_plugins", &[store]);
    press_with(&mut pages, "Restore", None);
    assert_eq!(removed_background(&mut pages), [""; 0]);
    assert_eq!(layers(&pages), before);
    let state = pages.host.borrow().inspect();
    assert_eq!(state.overrides, []);
    assert_eq!(state.managed, [[""; 0]; 0]);
}

/// The editor sorts the entries and their options, so their place does not tell what they were.
#[test]
fn configuration_pages_keep_an_added_background_entry_apart_from_a_removed_one() {
    let file = "file:///x/plugin.kdl";
    let config = format!(
        r#"{NO_BINDINGS}; load_plugins {{ "{file}" {{ a "1"; b "1"; }}; "{file}" {{ a "2"; b "2"; }}; }}"#
    );
    let mut pages = Pages::new(Host::new(&config, ""));
    let [first, second] = ["", "2:"].map(|place| format!("plugin:{place}{file}"));
    let removed = format!("removed:{file}");
    open_entry(&mut pages, "load_plugins", &[&first]);
    press_with(&mut pages, "Remove background plugin…", None);
    press_with(&mut pages, SESSION, None);
    open_entry(&mut pages, "load_plugins", &["add", "file"]);
    press_with(&mut pages, "Continue", Some(("file", "/x/plugin.kdl")));
    press_with(&mut pages, SESSION, Some(("options", "b 3\na 3")));
    assert_eq!(removed_background(&mut pages), [removed.as_str()]);

    // The options of the entry that was added can change without a mix-up.
    open_entry(&mut pages, "load_plugins", &[&second]);
    let only = "Only this session has it. It is not saved.";
    assert!(pages.form().description.contains(only));
    press_with(&mut pages, SESSION, Some(("options", "b 4\na 4")));
    assert_eq!(removed_background(&mut pages), [removed.as_str()]);
    open_entry(&mut pages, "load_plugins", &[&second]);
    press_with(&mut pages, "Undo session change", None);
    let still = "Still removed: x (a 1; b 1)";
    assert!(pages.notice.contains(still), "{}", pages.notice);
    open_entry(&mut pages, "load_plugins", &[&removed]);
    press_with(&mut pages, "Restore", None);
    assert_eq!(removed_background(&mut pages), [""; 0]);
    assert_eq!(pages.host.borrow().inspect().overrides, []);
}

/// The saved configuration and the session differ from the layer below by a change of their own.
#[test]
fn configuration_pages_know_a_saved_background_entry_that_got_its_old_options_back() {
    let file = "file:///x/plugin.kdl";
    let config = format!(
        r#"{NO_BINDINGS}; load_plugins {{ "{file}" {{ a "1"; b "1"; }}; "{file}" {{ a "2"; b "2"; }}; }}"#
    );
    let mut pages = Pages::new(Host::new(&config, ""));
    let before = layers(&pages);
    let [first, second] = ["", "2:"].map(|place| format!("plugin:{place}{file}"));
    open_entry(&mut pages, "load_plugins", &[&first]);
    press_with(&mut pages, PERMANENT, Some(("options", "b 3\na 3")));
    let changed = layers(&pages);
    // The editor sorts the entries, so the changed one is the second now.
    open_entry(&mut pages, "load_plugins", &[&second]);
    press_with(&mut pages, SESSION, Some(("options", "b 1\na 1")));
    assert_eq!(removed_background(&mut pages), [""; 0]);
    open_entry(&mut pages, "load_plugins", &[&first]);
    let description = pages.form().description.clone();
    assert!(description.contains("Saved: { a 3; b 3 }"), "{description}");
    press_with(&mut pages, "Undo session change", None);
    assert!(!pages.notice.contains("Still removed"), "{}", pages.notice);
    assert_eq!(layers(&pages), changed);
    assert_eq!(pages.host.borrow().inspect().overrides, []);

    open_entry(&mut pages, "load_plugins", &[&second]);
    press_with(&mut pages, "Forget saved change", None);
    assert!(!pages.notice.contains("Still removed"), "{}", pages.notice);
    assert_eq!(layers(&pages), before);
    assert_eq!(pages.host.borrow().inspect().managed, [[""; 0]; 0]);
}

/// The session gets the saved list, with what it had removed.
#[test]
fn configuration_pages_name_a_background_entry_that_a_save_brings_back() {
    let file = "file:///x/plugin.kdl";
    let config = format!(
        r#"{NO_BINDINGS}; load_plugins {{ "{file}" {{ a "1"; }}; "{file}" {{ a "2"; }}; }}"#
    );
    let mut pages = Pages::new(Host::new(&config, ""));
    open_entry(&mut pages, "load_plugins", &[&format!("plugin:{file}")]);
    press_with(&mut pages, "Remove background plugin…", None);
    press_with(&mut pages, SESSION, None);
    open_entry(&mut pages, "load_plugins", &["add", "file"]);
    press_with(&mut pages, "Continue", Some(("file", "/x/plugin.kdl")));
    press_with(&mut pages, SESSION, Some(("options", "a 3")));
    open_entry(&mut pages, "load_plugins", &[&format!("plugin:2:{file}")]);
    press_with(&mut pages, PERMANENT, None);
    let question = pages.form();
    assert!(question.confirmation);
    let line = "client 1: { a 2 }; { a 3 } (after applying: { a 1 }; { a 2 }; { a 3 })";
    assert!(
        question.description.contains(line),
        "{}",
        question.description
    );
    pages.press(&question.submit_label, Values::new());
    assert_eq!(removed_background(&mut pages), [""; 0]);
    let list = |nodes: Vec<Node>| nodes.into_iter().find(|it| it.name == "load_plugins");
    let lists: Vec<_> = layers(&pages).into_iter().map(list).collect();
    assert!(lists.iter().all(|list| list == &lists[0]), "{lists:?}");
}

/// `yinz options` and `yinz action reconfigure` change a client without a file or a record.
#[test]
fn configuration_pages_show_values_that_only_the_session_has() {
    let start = r#"
theme "dracula"
visual_bell false
pane_frames false
notification_timeout 33
"#;
    let mut host = Host::new("", "");
    let base = host.saved();
    let client = Config::from_kdl(start, Some(base)).unwrap();
    host.clients.insert("1".into(), client);
    let mut pages = Pages::new(host);
    for (name, default, value) in [
        ("theme", None, "dracula"),
        ("visual_bell", Some("Enabled"), "Disabled"),
        ("pane_frames", Some("Enabled"), "Disabled"),
        ("notification_timeout", None, "33"),
    ] {
        pages.open.truncate(1);
        let found = pages.search(name);
        let row = found.iter().find(|row| row.id == name).unwrap();
        assert_eq!(cells(row)[1..3], [value, "Session"], "{name}");
        pages.find(name, name);
        let form = pages.form();
        let session = format!("This session: {value}");
        assert!(form.description.contains(&session), "{}", form.description);
        if let Some(default) = default {
            let line = format!("Default: {default} · {session}");
            assert!(form.description.contains(&line), "{}", form.description);
            press_with(
                &mut pages,
                SESSION,
                Some(("value", &format!("Default ({default})"))),
            );
            let state = pages.host.borrow().inspect();
            let found = Inspection::new(&state, "1");
            let setting = state.catalog.iter().find(|setting| setting.name == name);
            let setting = setting.unwrap();
            assert_eq!(found.setting(setting).text(setting), default, "{name}");
        }
    }
}

/// An entry that got a new name in the session, and is then saved, is there once: the saved
/// configuration and the session differ from before by the name only.
fn check_rename(section: &str, page: &[&str], rows: [&str; 2], field: &str, names: [&str; 2]) {
    let config = r#"
plugins { foo location="yinz:strider" { depth 2; }; }
keybinds clear-defaults=true {
    shared_except "locked" { bind "Alt f" "Alt g" { ToggleFloatingPanes; }; }
    normal { bind "a" { Copy; }; bind "Ctrl b" { Quit; SwitchToMode "locked"; }; }
}
"#;
    let mut pages = Pages::new(Host::new(config, ""));
    let before = pages.host.borrow().inspect();
    let at = |row: usize| [page, &rows[row..=row]].concat();
    let [removed, name] = names;
    open_entry(&mut pages, section, &at(0));
    press_with(&mut pages, SESSION, Some((field, name)));
    let session = pages.host.borrow().inspect();
    assert_eq!(session.saved, before.saved);

    open_entry(&mut pages, section, &at(1));
    press_with(&mut pages, PERMANENT, None);
    let end = format!("(saved). {removed} removed.");
    assert!(pages.notice.contains(&end), "{}", pages.notice);
    let after = pages.host.borrow().inspect();
    assert_eq!(after.overrides, []);
    for (client, nodes) in &after.clients {
        assert_eq!(sorted(nodes), sorted(&session.clients[client]));
    }
    let mut expected = before.saved.clone();
    let mut entries = &mut expected;
    for part in [&[section], page].concat() {
        let node = entries.iter_mut().find(|node| node.name == part);
        entries = &mut node.unwrap().children;
    }
    let mut entries = entries.iter_mut();
    let entry = match section {
        "keybinds" => entries.find(|node| node.arguments == [json!(removed)]),
        _ => entries.find(|node| node.name == removed),
    };
    let entry = entry.unwrap();
    match section {
        "keybinds" => entry.arguments = vec![json!(name)],
        _ => entry.name = name.into(),
    }
    assert_eq!(sorted(&after.saved), sorted(&expected));

    // Taking both back leaves everything as it was.
    open_entry(&mut pages, section, &at(1));
    press_with(&mut pages, "Forget saved change", None);
    let end = format!("(saved change forgotten). {removed} restored.");
    assert!(pages.notice.contains(&end), "{}", pages.notice);
    let end = pages.host.borrow().inspect();
    assert_eq!(end.saved, before.saved);
    assert_eq!(end.clients, before.clients);
    assert_eq!(end.managed, [[""; 0]; 0]);
}

/// An edit can move an entry to the end of its section.
fn sorted(nodes: &[Node]) -> Vec<Node> {
    let mut nodes = nodes.to_vec();
    for node in &mut nodes {
        if ["keybinds", "plugins", "themes"].contains(&&*node.name) {
            for mode in &mut node.children {
                mode.children.sort_by_key(editor::node_key);
            }
            node.children.sort_by_key(editor::node_key);
        }
    }
    nodes.sort_by_key(editor::node_key);
    nodes
}

/// The next session finds the theme that its setting names, with the colors of this one.
#[test]
fn configuration_pages_save_a_theme_of_the_session_with_the_setting_that_names_it() {
    let path = ["themes", "mine"].map(str::to_owned).to_vec();
    let theme = |state: &[Node]| editor::find_node(state, &path).cloned();
    let mut host = Host::new("", "");
    let nodes = editor::inspection_document(&host.saved(), Some("dracula"), false).unwrap();
    let source = ["themes", "dracula"].map(str::to_owned);
    let mine = Node {
        name: "mine".into(),
        ..editor::find_node(&nodes, &source).unwrap().clone()
    };
    host.overrides.push(Patch {
        path: path.clone(),
        node: Some(mine.clone()),
        reset: false,
    });
    let mut pages = Pages::new(host);
    let before = pages.host.borrow().inspect_theme(Some("mine"));
    assert_eq!(theme(&before.saved), None);
    pages.find("theme_dark", "theme_dark");
    press_with(&mut pages, PERMANENT, Some(("value", "mine")));
    assert_eq!(
        pages.notice,
        "Dark theme: mine (saved). The theme mine is saved too."
    );
    let after = pages.host.borrow().inspect_theme(Some("mine"));
    assert_eq!(after.overrides, []);
    assert_eq!(theme(&after.saved), Some(mine));
    assert_eq!(theme(&after.clients["1"]), theme(&before.clients["1"]));
    let others = |nodes: &[Node]| {
        let mut nodes = sorted(nodes);
        nodes.retain(|node| node.name != "theme_dark");
        for node in &mut nodes {
            node.children.retain(|child| child.name != "mine");
        }
        nodes
    };
    assert_eq!(others(&after.saved), others(&before.saved));
}

/// The page explains the setting, shows its default and writes nothing without a change.
/// Returns the places that it offers.
fn check_defaults(pages: &mut Pages, setting: &ConfigurationSetting) -> Vec<&'static str> {
    let name = &setting.name;
    pages.find(name, name);
    let form = pages.form();
    assert_eq!(form.title, setting.label);
    assert!(!form.confirmation);
    let explanation = plain(&setting.help);
    let lines: Vec<_> = form.description.lines().collect();
    assert_eq!(lines[0], explanation, "{name}");
    assert_eq!(form.description.matches(&explanation).count(), 1, "{name}");

    // An unset value is shown as the default, by its field or next to it.
    let default = setting.default.as_str();
    let choice = matches!(form.fields[0], Field::Choice { .. });
    if name == SHIPPED {
        assert!(form.description.contains(&format!("Default: {default}")));
    } else if choice {
        let shown = match default {
            "Not set" => default.to_owned(),
            default => format!("Default ({default})"),
        };
        assert_eq!(form.value(), shown, "{name}");
    } else {
        assert_eq!(form.value(), "", "{name}");
        assert!(!default.is_empty(), "{name}");
        assert!(
            form.description.contains(&format!("Default: {default}")),
            "{name}: {}",
            form.description
        );
    }
    let places = form.places();
    assert_eq!(places.contains(&SESSION), !setting.permanent_only());
    assert!(places.contains(&PERMANENT));
    let page = pages.open.clone();
    for place in &places {
        pages.press(place, form.unchanged());
        assert_eq!(pages.notice, "No change", "{name} {place}");
        pages.open.clone_from(&page);
    }
    assert_eq!(pages.edits(), [], "{name}");
    places
}

fn check_writes(
    pages: &mut Pages,
    setting: &ConfigurationSetting,
    state: &ConfigurationSnapshot,
    places: Vec<&'static str>,
) {
    let inputs = inputs(setting, state).into_iter();
    // No text stands for the default, and a session that has the value needs no edit for it.
    let now = Inspection::new(state, "1").setting(setting).text(setting);
    let inputs: Vec<_> = inputs
        .filter(|input| !input.trim().is_empty() && *input != now)
        .collect();
    // A switch has one other value for both places.
    for (place, input) in places.into_iter().zip(inputs.iter().cycle()) {
        write_and_reset(pages, setting, place, input);
    }
}

/// The host ends as it was.
fn write_and_reset(pages: &mut Pages, setting: &ConfigurationSetting, place: &str, input: &str) {
    let case = format!("{} {input:?} {place}", setting.name);
    let session = place == SESSION;
    let before = pages.host.borrow().inspect();
    let found = |state: &ConfigurationSnapshot, check: &dyn Fn(State<'_>)| {
        check(Inspection::new(state, "1").setting(setting));
    };
    pages.find(&setting.name, &setting.name);
    pages.press(place, Values::from([("value".into(), input.into())]));
    assert_eq!(pages.open.len(), 1, "{case}: {:?}", pages.view());
    assert!(
        plain(&pages.notice).starts_with(&format!("{}: ", setting.label)),
        "{case}: {}",
        pages.notice
    );
    let place_name = if session { "(this session)" } else { "(saved)" };
    assert!(
        pages.notice.contains(place_name),
        "{case}: {}",
        pages.notice
    );
    let [edit] = &pages.edits()[..] else {
        panic!("{case} took more than one write");
    };
    let paths: Vec<_> = edit.patches.iter().map(|patch| &patch.path).collect();
    assert_eq!(paths, [&setting.full_path()], "{case}");
    assert_eq!(edit.reset, [[""; 0]; 0], "{case}");
    let state = pages.host.borrow().inspect();
    if session {
        assert_eq!(state.saved, before.saved, "{case}");
        assert_eq!(state.managed, before.managed, "{case}");
    } else {
        assert_eq!(state.managed, [setting.full_path()], "{case}");
    }
    let origin = if session {
        Origin::Session
    } else {
        Origin::Saved
    };
    found(&state, &|found| assert_eq!(found.origin, origin, "{case}"));

    // The page shows it and does not write it again.
    pages.find(&setting.name, &setting.name);
    let form = pages.form();
    let page = pages.open.clone();
    pages.press(place, form.unchanged());
    assert_eq!(pages.notice, "No change", "{case}");
    pages.open = page;
    let label = if session { "This session" } else { "Saved" };
    assert!(
        form.description.contains(&format!("{label}: ")),
        "{case}: {}",
        form.description
    );
    let button = if session {
        "Undo session change"
    } else {
        "Forget saved change"
    };
    pages.press(button, Values::new());
    assert_eq!(pages.open.len(), 1, "{case}: {:?}", pages.view());
    let edits = pages.edits();
    assert_eq!(edits.len(), 1, "{case}");
    assert_eq!(edits[0].reset, [setting.full_path()], "{case}");
    let state = pages.host.borrow().inspect();
    assert_eq!(state.saved, before.saved, "{case}");
    assert_eq!(state.clients, before.clients, "{case}");
    assert_eq!(state.managed, before.managed, "{case}");
}
