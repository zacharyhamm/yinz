use super::*;
use yinz_errors::prelude::{anyhow, bail};
use yinz_plugin_sdk::{
    palette::{Action, Command, Context, Field, InputOptions, Message, Reply, Scope, View},
    testing::{parent, Harness},
    types::{
        data::{
            LayoutDiagnostic, LayoutWithError, PaneId, PaneMetadata, SessionInfo,
            SessionListSnapshot, TabMetadata,
        },
        internal_ids::TerminalId,
    },
    Actor, PluginCommand as C, TypedReply as T,
};

const KDL: &str = "layout { pane; }";
const GONE: &str = "Layout no longer exists";
const UNAVAILABLE: &str = "Palette callback is no longer available";
const INCOMPLETE: &str = "Host did not complete the operation";

fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

fn tab(name: Option<&str>) -> TabMetadata {
    let pane = |name: Option<&str>, builtin| PaneMetadata {
        name: name.map(String::from),
        is_plugin: builtin,
        is_builtin_plugin: builtin,
    };
    TabMetadata {
        name: name.map(String::from),
        panes: vec![
            pane(Some("Editor"), false),
            pane(None, false),
            pane(Some("bar"), true),
        ],
    }
}

fn metadata(tabs: usize) -> LayoutMetadata {
    LayoutMetadata {
        tabs: vec![tab(Some("Work")); tabs],
        creation_time: "12".into(),
        update_time: "34".into(),
    }
}

fn file(name: &str, tabs: usize) -> LayoutInfo {
    LayoutInfo::File(name.into(), metadata(tabs))
}

fn syntax_error() -> LayoutParsingError {
    LayoutParsingError::KdlError {
        kdl_error: Box::new(LayoutDiagnostic {
            error_message: "bad node".into(),
            offset: None,
            len: None,
            help_message: None,
        }),
        file_name: "broken.kdl".into(),
        source_code: "oops".into(),
    }
}

fn broken(name: &str) -> LayoutWithError {
    LayoutWithError {
        layout_name: name.into(),
        error: syntax_error(),
    }
}

fn format_error(error: LayoutParsingError) -> Formatted<String> {
    Ok(match error {
        LayoutParsingError::KdlError { file_name, .. } => format!("KDL error in {file_name}"),
        LayoutParsingError::SyntaxError => "syntax".into(),
    })
}

fn format_source(source: &str) -> Formatted<String> {
    Ok(format!("diagnostic for {source}"))
}

fn action(id: &str, label: &str, description: &str) -> Action {
    Action {
        id: id.into(),
        label: label.into(),
        description: description.into(),
        aliases: vec![],
        cells: None,
        status: false,
        resolves: None,
        handle: String::new(),
    }
}

fn plain(entries: &[(&str, &str)]) -> Vec<Action> {
    entries
        .iter()
        .map(|(id, label)| action(id, label, ""))
        .collect()
}

fn manage(title: &str, description: &str, invalid: bool, file: bool) -> Reply {
    let mut entries = vec![];
    if !invalid {
        entries.extend([
            ("open", "Open layout in new tabs"),
            ("apply", "Apply layout…"),
        ]);
    }
    entries.push(if invalid {
        ("details", "Layout diagnostics…")
    } else {
        ("details", "Layout details…")
    });
    if file {
        entries.extend([
            ("edit", "Edit layout in editor"),
            ("rename", "Rename layout…"),
            ("delete", "Delete layout…"),
        ]);
    }
    Reply::View {
        view: View::Actions {
            title: title.into(),
            description: description.into(),
            actions: plain(&entries),
            columns: vec![],
            source: None,
            initial_query: String::new(),
        },
    }
}

fn list(query: &str) -> Reply {
    Reply::View {
        view: View::Actions {
            title: "Layouts".into(),
            description: String::new(),
            actions: vec![],
            columns: vec![],
            source: Some(String::new()),
            initial_query: query.into(),
        },
    }
}

fn form(
    title: &str,
    description: &str,
    fields: Vec<Field>,
    submit: &str,
    actions: &[(&str, &str)],
    confirmation: bool,
) -> Reply {
    Reply::View {
        view: View::Form {
            title: title.into(),
            description: description.into(),
            fields,
            submit_label: submit.into(),
            handle: String::new(),
            actions: plain(actions),
            confirmation,
        },
    }
}

fn name_field(label: &str, value: &str) -> Field {
    Field::Text {
        id: "name".into(),
        label: label.into(),
        initial_value: value.into(),
    }
}

fn choice_field(id: &str, label: &str, options: &[&str], value: &str) -> Field {
    Field::Choice {
        id: id.into(),
        label: label.into(),
        options: options.iter().copied().map(String::from).collect(),
        initial_value: Some(value.into()),
    }
}

fn apply_form(title: &str, target: &str) -> Reply {
    form(
        &format!("Apply layout: {title}"),
        "Replaces the selected tabs' layout. Panes you do not retain will close, stopping their processes.",
        vec![
            choice_field(
                "retain",
                "Retain existing panes",
                &["None", "Terminals", "Plugins", "Both"],
                "None",
            ),
            choice_field("target", "Target", &["Current tab", "All tabs"], target),
        ],
        "Apply layout",
        &[],
        true,
    )
}

fn delete_form(title: &str) -> Reply {
    form(
        &format!("Delete layout: {title}"),
        "Permanently removes this saved layout file. Running tabs and panes keep running.",
        vec![],
        "Delete layout",
        &[],
        true,
    )
}

fn rename_form(name: &str) -> Reply {
    form(
        "Rename layout",
        "",
        vec![name_field("Name", name)],
        "Rename",
        &[],
        false,
    )
}

fn save_form(name: &str, target: &str, preview: &LayoutMetadata) -> Reply {
    form(
        "Save session as layout",
        &format!(
            "Save captures the selected tabs' current state.  \nPreview:  \n{}",
            metadata_text(preview)
        ),
        vec![
            name_field("Name (optional)", name),
            choice_field("target", "Save", &["All tabs", "Current tab"], target),
        ],
        "Save layout",
        &[("refresh", "Refresh layout preview")],
        false,
    )
}

fn import_form(name: &str, source: &str) -> Reply {
    form(
        "Import layout",
        "",
        vec![
            name_field("Name (optional)", name),
            Field::Input {
                id: "layout".into(),
                label: "Layout KDL".into(),
                initial_value: source.into(),
                options: InputOptions {
                    kind: "multiline".into(),
                    help: "Paste a layout. Shift+Enter inserts a newline.".into(),
                    ..Default::default()
                },
            },
        ],
        "Preview layout",
        &[],
        false,
    )
}

fn preview_form(name: &str, preview: &LayoutMetadata) -> Reply {
    form(
        "Save imported layout",
        &metadata_text(preview),
        vec![name_field("Name (optional)", name)],
        "Save layout",
        &[("edit", "Edit layout KDL…")],
        false,
    )
}

fn text_view(title: &str, text: &str) -> Reply {
    Reply::View {
        view: View::Text {
            title: title.into(),
            text: text.into(),
        },
    }
}

fn done(notification: &str) -> Reply {
    Reply::Complete {
        notification: notification.into(),
        view: None,
    }
}

fn dump_command(tab: Option<usize>) -> C {
    C::DumpSessionLayout {
        tab_index: tab.map(TabId::new),
    }
}

fn dumped(layout: &str, metadata: Option<LayoutMetadata>) -> T {
    T::DumpSessionLayout(DumpSessionLayout {
        layout: layout.into(),
        metadata,
    })
}

fn save_command(name: &str, source: &str) -> C {
    C::SaveLayout {
        layout_name: name.into(),
        layout_kdl: source.into(),
        overwrite: false,
    }
}

fn rename_command(old: &str, new: &str) -> C {
    C::RenameLayout {
        old_layout_name: old.into(),
        new_layout_name: new.into(),
    }
}

fn delete_command(name: &str) -> C {
    C::DeleteLayout {
        layout_name: name.into(),
    }
}

fn values(entries: &[(&str, &str)]) -> Values {
    entries
        .iter()
        .map(|(id, value)| ((*id).into(), (*value).into()))
        .collect()
}

/// The handle of a named action, of the nested source, or of the form's submission.
fn handle(reply: &Reply, id: &str) -> String {
    let (actions, other) = match reply {
        Reply::Actions { actions } => (actions, None),
        Reply::View {
            view: View::Actions {
                actions, source, ..
            },
        } => (actions, source.clone()),
        Reply::View {
            view: View::Form {
                actions, handle, ..
            },
        } => (actions, Some(handle.clone())),
        _ => panic!("no handles in {reply:?}"),
    };
    if id.is_empty() {
        return other.unwrap();
    }
    let found = actions.iter().find(|action| action.id == id);
    found
        .unwrap_or_else(|| panic!("no {id} in {reply:?}"))
        .handle
        .clone()
}

fn id(name: &str) -> String {
    serde_json::json!([false, name]).to_string()
}

/// Predicts every reply exactly. The SDK numbers handles in the order it stages them.
struct Test {
    harness: Harness<LayoutPalette>,
    next: usize,
    actor: Actor,
    tab: u64,
    opening: u64,
}

impl Test {
    fn start() -> Self {
        Self::with(LayoutPalette::new(format_error, format_source))
    }

    fn with(plugin: LayoutPalette) -> Self {
        let mut harness = Harness::start(plugin, parent()).unwrap();
        for event in [EventType::AvailableLayoutInfo, EventType::BeforeClose] {
            harness
                .expect(C::Subscribe([event].into()), T::Unit(()))
                .unwrap();
        }
        let register = Command::Register {
            id: "layouts".into(),
            title: "Layouts".into(),
            registration: "palette:1".into(),
            static_actions: true,
        };
        harness
            .expect(C::CommandPalette(register), T::Unit(()))
            .unwrap();
        let registration = harness.register_provider(actor(1), "layouts").unwrap();
        assert_eq!(registration, "palette:1");
        Self {
            harness,
            next: 2,
            actor: actor(1),
            tab: 7,
            opening: 1,
        }
    }

    /// One builtin, one single-tab file and one invalid file.
    fn stocked() -> Self {
        let mut test = Self::start();
        test.layouts(
            vec![LayoutInfo::BuiltIn("compact".into()), file("work", 1)],
            vec![broken("broken")],
        );
        test
    }

    fn client(&mut self, id: u32, tab: u64) {
        self.actor = actor(id);
        self.tab = tab;
    }

    fn scope(&self) -> Scope {
        Scope {
            registration: "palette:1".into(),
            opening: self.opening,
            view: 1,
            revision: 1,
        }
    }

    fn context(&self) -> Context {
        Context {
            client_id: self.actor.id,
            pane_id: PaneId::Terminal(TerminalId::new(4)),
            tab_id: self.tab,
            current_project: None,
            timezone: None,
            viewport: None,
        }
    }

    fn layouts(&mut self, valid: Vec<LayoutInfo>, invalid: Vec<LayoutWithError>) {
        let event = Event::AvailableLayoutInfo(valid, invalid);
        let turn = self.harness.update(self.actor.clone(), event).unwrap();
        assert!(!turn.render_requested);
        self.harness.verify().unwrap();
    }

    fn host(&mut self, command: C, reply: T) {
        self.harness.expect(command, reply).unwrap();
    }

    fn refuse(&mut self, command: C, reason: &str) {
        let command = yinz_plugin_sdk::protocol::encode_command(command).unwrap();
        self.harness.expect_raw(command, Err(reason.into()));
    }

    fn token(&mut self) -> String {
        self.next += 1;
        format!("palette:{}", self.next - 1)
    }

    fn expect_reply(&mut self, mut reply: Reply) -> Reply {
        match &mut reply {
            Reply::Actions { actions } => {
                for action in actions {
                    action.handle = self.token();
                }
            },
            Reply::View {
                view: View::Actions {
                    actions, source, ..
                },
            } => {
                for action in actions {
                    action.handle = self.token();
                }
                if let Some(source) = source {
                    *source = self.token();
                }
            },
            Reply::View {
                view: View::Form {
                    actions, handle, ..
                },
            } => {
                for action in actions {
                    action.handle = self.token();
                }
                *handle = self.token();
            },
            _ => {},
        }
        self.expect_result(Ok(reply.clone()));
        reply
    }

    fn expect_result(&mut self, result: Result<Reply, String>) {
        let scope = self.scope();
        self.host(
            C::CommandPalette(Command::Reply { scope, result }),
            T::Unit(()),
        );
    }

    /// Every command since `start` ran as the acting client, and the script is exhausted.
    fn finish(&self, start: usize) {
        self.harness.verify().unwrap();
        for command in &self.harness.commands()[start..] {
            assert_eq!(command.call.actor, Some(Some(self.actor.clone())));
        }
    }

    fn send(&mut self, handle: String, values: Option<Values>) {
        let start = self.harness.commands().len();
        let (actor, scope, context) = (self.actor.clone(), self.scope(), self.context());
        self.harness
            .execute(actor, scope, context, handle, values)
            .unwrap();
        self.finish(start);
    }

    fn run(&mut self, from: &Reply, id: &str, with: &[(&str, &str)], expected: Reply) -> Reply {
        let reply = self.expect_reply(expected);
        let with = (!with.is_empty()).then(|| values(with));
        self.send(handle(from, id), with);
        reply
    }

    fn fails(&mut self, from: &Reply, id: &str, with: &[(&str, &str)], reason: &str) {
        self.expect_result(Err(reason.into()));
        self.send(handle(from, id), Some(values(with)));
    }

    fn find(&mut self, source: Option<String>, query: &str, expected: Vec<Action>) -> Reply {
        let reply = self.expect_reply(Reply::Actions { actions: expected });
        let start = self.harness.commands().len();
        let (actor, scope, context) = (self.actor.clone(), self.scope(), self.context());
        self.harness
            .discover(actor, scope, context, query, source)
            .unwrap();
        self.finish(start);
        reply
    }

    fn roots(&mut self) -> Reply {
        let mut roots = plain(&[
            ("layouts", "Layouts…"),
            ("save-layout", "Save session as layout…"),
            ("import-layout", "Import layout…"),
        ]);
        roots[0].aliases = [
            "layout manager",
            "open layout",
            "apply layout",
            "edit layout",
            "rename layout",
            "delete layout",
        ]
        .map(String::from)
        .into();
        self.find(None, "", roots)
    }

    /// Open Layouts… and expect exactly these entries for the query.
    fn search(&mut self, query: &str, expected: Vec<Action>) -> Reply {
        let roots = self.roots();
        let view = self.run(&roots, "layouts", &[], list(""));
        self.find(Some(handle(&view, "")), query, expected)
    }

    fn listed(&mut self, entries: &[(&str, &str)]) -> Reply {
        let entries = entries
            .iter()
            .map(|(name, summary)| action(&id(name), name, summary))
            .collect();
        self.search("", entries)
    }

    /// Open the management view of a one-tab file that is the only search result.
    fn file_view(&mut self, name: &str) -> Reply {
        let label = escape_literal(name);
        let found = self.search(name, vec![action(&id(name), &label, "Custom · 1 tabs")]);
        let view = manage(&label, &metadata_text(&metadata(1)), false, true);
        self.run(&found, &id(name), &[], view)
    }
}

#[test]
fn listing_shows_valid_invalid_and_builtin_layouts_with_their_actions() {
    let mut t = Test::stocked();
    let builtin = serde_json::json!([true, "compact"]).to_string();
    let found = t.search(
        "",
        vec![
            action(
                &id("broken"),
                "broken",
                "Invalid layout — view diagnostics or edit",
            ),
            action(&builtin, "compact", "Built-in"),
            action(&id("work"), "work", "Custom · 1 tabs"),
        ],
    );
    let details = metadata_text(&metadata(1));
    for expected in [
        r"Created\: 12",
        r"Updated\: 34",
        r"Tab\: Work",
        "Editor",
        "Terminal",
        r"bar \(built\-in plugin\)",
    ] {
        assert!(details.contains(expected), "{details}");
    }
    let view = t.run(
        &found,
        &id("work"),
        &[],
        manage("work", &details, false, true),
    );
    t.run(&view, "details", &[], text_view("Layout details", &details));

    let diagnostic = r"KDL error in broken\.kdl";
    let view = t.run(
        &found,
        &id("broken"),
        &[],
        manage("broken", diagnostic, true, true),
    );
    t.run(
        &view,
        "details",
        &[],
        text_view("Layout details", diagnostic),
    );

    let note = "Built-in layout. Save your session as a custom layout to edit or share it.";
    let view = t.run(&found, &builtin, &[], manage("compact", note, false, false));
    t.run(&view, "details", &[], text_view("Layout details", note));
}

#[test]
fn failed_diagnostics_fall_back_to_the_parser_message() {
    let mut t = Test::with(LayoutPalette::new(
        |_| Err(anyhow!("render failed")),
        |_| bail!("render failed"),
    ));
    t.layouts(vec![], vec![broken("broken")]);
    let summary = "Invalid layout — view diagnostics or edit";
    let found = t.listed(&[("broken", summary)]);
    t.run(
        &found,
        &id("broken"),
        &[],
        manage("broken", "bad node", true, true),
    );
    let roots = t.roots();
    let import = t.run(&roots, "import-layout", &[], import_form("", ""));
    t.refuse(C::ParseLayout("bad".into()), "unexpected node");
    t.run(
        &import,
        "",
        &[("layout", "bad")],
        text_view("Invalid layout", "unexpected node&#10;"),
    );
}

#[test]
fn unprintable_names_get_visible_labels_and_keep_their_file_identity() {
    let names = ["   ", "\t\n", "\u{1b}", "\u{7f}", "\u{9b}", "\r"];
    for name in names {
        let mut t = Test::start();
        let invalid = name == "\r";
        if invalid {
            t.layouts(vec![], vec![broken(name)]);
        } else {
            t.layouts(vec![file(name, 1)], vec![]);
        }
        let id = layout_id(false, name);
        assert!(!id.chars().any(char::is_control), "{id:?}");
        assert_eq!(
            serde_json::from_str::<(bool, String)>(&id).unwrap(),
            (false, name.into())
        );
        let label = escape_literal(&format!(
            "Unnamed layout {}",
            &id["[false,".len()..id.len() - 1]
        ));
        let summary = if invalid {
            "Invalid layout — view diagnostics or edit"
        } else {
            "Custom · 1 tabs"
        };
        let found = t.search("Unnamed layout", vec![action(&id, &label, summary)]);
        let details = if invalid {
            r"KDL error in broken\.kdl".into()
        } else {
            metadata_text(&metadata(1))
        };
        let view = t.run(&found, &id, &[], manage(&label, &details, invalid, true));
        t.host(
            C::EditLayout {
                layout_name: name.into(),
                context: BTreeMap::new(),
            },
            T::Boolean(true),
        );
        t.run(&view, "edit", &[], done("Layout editor opened"));
        let deletion = t.run(&view, "delete", &[], delete_form(&label));
        if invalid {
            t.refuse(delete_command(name), "Invalid layout name");
            t.fails(&deletion, "", &[], "Invalid layout name");
        } else {
            t.run(&view, "apply", &[], apply_form(&label, "Current tab"));
        }
    }
}

#[test]
fn only_display_text_is_truncated() {
    let huge = "🔔 [value]\\\n".repeat(30_000);
    let mut large = metadata(1);
    large.tabs[0].name = Some(huge.clone());
    let shown = metadata_text(&large);
    // Newlines grow the most when escaped.
    let newlines = detail_text(&"\n".repeat(DETAIL_CHARS + 1));
    assert!(newlines.contains("Details truncated"));
    for text in [&shown, &newlines] {
        let reply = text_view("Layout details", text);
        assert!(text.contains("Details truncated"));
        reply.validate().unwrap();
    }
    assert!(!detail_text(&"x".repeat(DETAIL_CHARS)).contains("truncated"));

    let mut t = Test::start();
    t.layouts(
        vec![LayoutInfo::File("large".into(), large.clone())],
        vec![],
    );
    let found = t.listed(&[("large", "Custom · 1 tabs")]);
    let view = t.run(
        &found,
        &id("large"),
        &[],
        manage("large", &shown, false, true),
    );
    t.run(&view, "details", &[], text_view("Layout details", &shown));

    let source = format!("{KDL}\r\n// {}", "🔔 [value]\\ ".repeat(3_000));
    let roots = t.roots();
    t.host(dump_command(None), dumped(&source, Some(large.clone())));
    let save = t.run(
        &roots,
        "save-layout",
        &[],
        save_form("", "All tabs", &large),
    );
    t.host(dump_command(None), dumped(&source, Some(large.clone())));
    t.host(save_command("session-copy", &source), T::Boolean(true));
    t.run(&save, "", &[("name", "session-copy")], done("Layout saved"));

    let import = t.run(&roots, "import-layout", &[], import_form("", ""));
    t.host(
        C::ParseLayout(source.clone()),
        T::LayoutMetadata(large.clone()),
    );
    let preview = t.run(
        &import,
        "",
        &[("layout", &source)],
        preview_form("", &large),
    );
    t.host(save_command("import-copy", &source), T::Boolean(true));
    t.run(
        &preview,
        "",
        &[("name", "import-copy")],
        done("Layout saved"),
    );

    t.refuse(C::ParseLayout("oops".into()), &huge);
    let diagnostic = detail_text(&format!("{}\ndiagnostic for oops", huge.trim()));
    t.run(
        &import,
        "",
        &[("layout", "oops")],
        text_view("Invalid layout", &diagnostic),
    );
}

#[test]
fn opening_names_the_tab_only_for_single_tab_layouts() {
    let builtin = LayoutInfo::BuiltIn("compact".into());
    for (info, tabs, rename) in [
        (file("work", 1), vec![8], true),
        (builtin, vec![8], true),
        (file("work", 2), vec![8, 9], false),
        (file("work", 1), vec![], false),
    ] {
        let mut t = Test::start();
        t.layouts(vec![info.clone()], vec![]);
        let layout = Layout::valid(info.clone());
        let found = t.search(
            "",
            vec![action(&layout.id, &layout.name, &layout.summary())],
        );
        let details = t.harness.plugin().details(&layout);
        let view = manage(&layout.name, &details, false, layout.file.is_some());
        let view = t.run(&found, &layout.id, &[], view);
        let tabs = tabs.into_iter().map(TabId::new).collect();
        t.host(C::NewTabsWithLayoutInfo(info), T::TabIds(tabs));
        if rename {
            t.host(
                C::RenameTabWithId(TabId::new(8), layout.name.clone()),
                T::Unit(()),
            );
        }
        t.run(&view, "open", &[], done("Layout opened"));
    }
}

#[test]
fn applying_offers_every_retention_and_scope_only_after_confirmation() {
    let mut t = Test::start();
    t.layouts(vec![file("multi", 2), file("work", 1)], vec![]);
    let found = t.listed(&[("multi", "Custom · 2 tabs"), ("work", "Custom · 1 tabs")]);
    let multi = manage("multi", &metadata_text(&metadata(2)), false, true);
    let multi = t.run(&found, &id("multi"), &[], multi);
    t.run(&multi, "apply", &[], apply_form("multi", "All tabs"));
    let view = t.file_view("work");
    let form = t.run(&view, "apply", &[], apply_form("work", "Current tab"));
    for (retain, target, terminals, plugins, current) in [
        ("None", "All tabs", false, false, false),
        ("Terminals", "Current tab", true, false, true),
        ("Plugins", "All tabs", false, true, false),
        ("Both", "Current tab", true, true, true),
    ] {
        t.host(
            C::OverrideLayout(
                file("work", 1),
                terminals,
                plugins,
                current,
                BTreeMap::new(),
            ),
            T::Unit(()),
        );
        t.run(
            &form,
            "",
            &[("retain", retain), ("target", target)],
            done("Layout application requested"),
        );
    }
}

#[test]
fn renaming_keeps_the_layout_after_failures_and_moves_its_identity_on_success() {
    let mut t = Test::stocked();
    let view = t.file_view("work");
    let form = t.run(&view, "rename", &[], rename_form("work"));
    t.fails(&form, "", &[("name", " \t")], "Layout name cannot be empty");
    let taken = "Layout 'taken' already exists";
    t.refuse(rename_command("work", "taken"), taken);
    t.fails(&form, "", &[("name", "taken")], taken);
    t.host(rename_command("work", "taken"), T::Boolean(false));
    t.fails(&form, "", &[("name", "taken")], INCOMPLETE);
    t.file_view("work");

    t.host(rename_command("work", "renamed"), T::Boolean(true));
    t.run(&form, "", &[("name", "renamed")], done("Layout renamed"));
    t.file_view("renamed");
    t.search("work", vec![]);
    t.fails(&form, "", &[("name", "again")], GONE);
    t.fails(&view, "open", &[], GONE);

    let summary = "Invalid layout — view diagnostics or edit";
    let found = t.search("broken", vec![action(&id("broken"), "broken", summary)]);
    let diagnostic = r"KDL error in broken\.kdl";
    let view = manage("broken", diagnostic, true, true);
    let view = t.run(&found, &id("broken"), &[], view);
    let form = t.run(&view, "rename", &[], rename_form("broken"));
    t.host(rename_command("broken", "fixme"), T::Boolean(true));
    t.run(&form, "", &[("name", "fixme")], done("Layout renamed"));
    let found = t.search("fixme", vec![action(&id("fixme"), "fixme", summary)]);
    let view = manage("fixme", diagnostic, true, true);
    t.run(&found, &id("fixme"), &[], view);
}

#[test]
fn deleting_waits_for_confirmation_and_happens_once() {
    let mut t = Test::stocked();
    let view = t.file_view("work");
    let form = t.run(&view, "delete", &[], delete_form("work"));
    t.refuse(delete_command("work"), "read-only file system");
    t.fails(&form, "", &[], "read-only file system");
    t.host(delete_command("work"), T::Boolean(false));
    t.fails(&form, "", &[], INCOMPLETE);
    t.file_view("work");
    t.host(delete_command("work"), T::Boolean(true));
    t.run(&form, "", &[], done("Layout deleted"));
    t.search("work", vec![]);
    t.fails(&form, "", &[], GONE);
}

#[test]
fn saving_captures_the_selected_tabs_again_and_reports_failures() {
    let mut t = Test::stocked();
    let roots = t.roots();
    t.host(dump_command(None), dumped(KDL, Some(metadata(2))));
    let form = t.run(
        &roots,
        "save-layout",
        &[],
        save_form("", "All tabs", &metadata(2)),
    );
    t.host(dump_command(Some(7)), dumped(KDL, Some(metadata(1))));
    let kept = [("name", "kept"), ("target", "Current tab")];
    let form = t.run(
        &form,
        "refresh",
        &kept,
        save_form("kept", "Current tab", &metadata(1)),
    );

    let changed = "layout { pane; pane; }";
    let capture = |t: &mut Test| {
        t.host(dump_command(Some(7)), dumped(changed, Some(metadata(1))));
    };
    for name in ["   ", "\t\n"] {
        capture(&mut t);
        let with = [("name", name), ("target", "Current tab")];
        t.fails(&form, "", &with, "Layout name cannot be only whitespace");
    }
    let exists = "Layout file 'kept' already exists. Use overwrite flag to replace it.";
    capture(&mut t);
    t.refuse(save_command("kept", changed), exists);
    t.fails(&form, "", &kept, exists);
    capture(&mut t);
    t.host(save_command("kept", changed), T::Boolean(false));
    t.fails(&form, "", &kept, INCOMPLETE);
    t.search("kept", vec![]);

    capture(&mut t);
    t.host(C::GenerateRandomName, T::String("generated".into()));
    t.host(save_command("generated", changed), T::Boolean(true));
    t.run(
        &form,
        "",
        &[("name", ""), ("target", "Current tab")],
        done("Layout saved"),
    );
    t.file_view("generated");

    let missing = "Failed to retrieve session layout metadata";
    t.host(dump_command(None), dumped("layout {}", None));
    t.fails(&roots, "save-layout", &[], missing);
    t.refuse(dump_command(None), "Timeout waiting for session layout");
    t.fails(
        &roots,
        "save-layout",
        &[],
        "Timeout waiting for session layout",
    );
}

#[test]
fn importing_previews_before_saving_the_pasted_source() {
    let mut t = Test::stocked();
    let roots = t.roots();
    let form = t.run(&roots, "import-layout", &[], import_form("", ""));
    t.fails(
        &form,
        "",
        &[("layout", " \n")],
        "Please paste a layout first",
    );
    let invalid = "layout { pane size=oops; }";
    t.refuse(C::ParseLayout(invalid.into()), " invalid KDL\n");
    let diagnostic = detail_text(&format!("invalid KDL\ndiagnostic for {invalid}"));
    t.run(
        &form,
        "",
        &[("layout", invalid)],
        text_view("Invalid layout", &diagnostic),
    );

    let source = "  layout {\r\n\tpane; // 雪\n}\n\n";
    t.host(
        C::ParseLayout(source.into()),
        T::LayoutMetadata(metadata(1)),
    );
    let preview = t.run(
        &form,
        "",
        &[("layout", source), ("name", "work")],
        preview_form("work", &metadata(1)),
    );
    t.fails(
        &preview,
        "",
        &[("name", " ")],
        "Layout name cannot be only whitespace",
    );
    let exists = "Layout file 'work' already exists. Use overwrite flag to replace it.";
    t.refuse(save_command("work", source), exists);
    t.fails(&preview, "", &[("name", "work")], exists);
    t.host(C::GenerateRandomName, T::String("generated".into()));
    t.host(save_command("generated", source), T::Boolean(true));
    t.run(&preview, "", &[("name", "")], done("Layout saved"));
    t.file_view("generated");
}

#[test]
fn editing_an_import_returns_to_its_draft() {
    let mut t = Test::stocked();
    let roots = t.roots();
    let form = t.run(&roots, "import-layout", &[], import_form("", ""));
    t.host(C::ParseLayout(KDL.into()), T::LayoutMetadata(metadata(1)));
    let preview = t.run(
        &form,
        "",
        &[("layout", KDL)],
        preview_form("", &metadata(1)),
    );
    t.run(
        &preview,
        "edit",
        &[("name", "kept")],
        import_form("kept", KDL),
    );
}

#[test]
fn search_covers_every_layout_before_paging() {
    let mut t = Test::start();
    let names: Vec<_> = (100..305).map(|i| format!("layout-{i}")).collect();
    let all = |t: &mut Test, count: usize| {
        let infos = names[..count].iter().rev().map(|name| file(name, 1));
        t.layouts(infos.collect(), vec![]);
    };
    let entries = |range: std::ops::Range<usize>| -> Vec<_> {
        names[range]
            .iter()
            .map(|name| action(&id(name), &escape_literal(name), "Custom · 1 tabs"))
            .collect()
    };
    let previous = || action("page:previous", "Previous layouts…", "");
    let next = || action("page:next", "More layouts…", "");
    all(&mut t, 205);
    let mut first = entries(0..98);
    first.push(next());
    let found = t.search("", first.clone());
    let second = t.run(&found, "page:next", &[], list(""));
    let mut middle = entries(98..196);
    middle.extend([previous(), next()]);
    let found = t.find(Some(handle(&second, "")), "", middle);
    let third = t.run(&found, "page:next", &[], list(""));
    let mut last = entries(196..205);
    last.push(previous());
    let found = t.find(Some(handle(&third, "")), "", last);
    let back = t.run(&found, "page:previous", &[], list(""));
    // A new query restarts at its first page, from any page.
    t.find(Some(handle(&back, "")), "LYT304", entries(204..205));
    // A page keeps its query.
    let found = t.find(Some(handle(&third, "")), "layout", first);
    let filtered = t.run(&found, "page:next", &[], list("layout"));
    // A shrunken inventory shows the last page that remains.
    all(&mut t, 99);
    let mut last = entries(98..99);
    last.push(previous());
    t.find(Some(handle(&filtered, "")), "layout", last);
    t.layouts(vec![], vec![]);
    t.find(Some(handle(&third, "")), "", vec![]);
}

#[test]
fn files_sharing_a_name_are_listed_once() {
    let mut t = Test::start();
    t.layouts(vec![file("work", 1), file("work", 2)], vec![broken("work")]);
    t.file_view("work");
}

#[test]
fn targets_changed_while_a_view_is_open_are_checked_again() {
    let open = |t: &mut Test| {
        t.layouts(vec![file("work", 1)], vec![]);
        let view = t.file_view("work");
        let apply = t.run(&view, "apply", &[], apply_form("work", "Current tab"));
        let rename = t.run(&view, "rename", &[], rename_form("work"));
        let delete = t.run(&view, "delete", &[], delete_form("work"));
        (view, apply, rename, delete)
    };
    let mut t = Test::start();
    // Removed and renamed files look the same to a stale view.
    for left in [vec![], vec![file("moved", 1)]] {
        let (view, apply, rename, delete) = open(&mut t);
        t.layouts(left, vec![]);
        for action in ["open", "apply", "details", "edit", "rename", "delete"] {
            t.fails(&view, action, &[], GONE);
        }
        t.fails(&apply, "", &[("target", "Current tab")], GONE);
        t.fails(&rename, "", &[("name", "new")], GONE);
        t.fails(&delete, "", &[], GONE);
    }

    let (view, apply, ..) = open(&mut t);
    t.layouts(vec![], vec![broken("work")]);
    let refusal = "Fix this layout's errors before opening or applying it";
    t.fails(&view, "open", &[], refusal);
    t.fails(&view, "apply", &[], refusal);
    t.fails(&apply, "", &[("target", "All tabs")], refusal);

    let (view, apply, rename, _) = open(&mut t);
    t.layouts(vec![file("work", 2)], vec![]);
    t.host(
        C::OverrideLayout(file("work", 2), false, false, false, BTreeMap::new()),
        T::Unit(()),
    );
    t.run(
        &apply,
        "",
        &[("target", "All tabs")],
        done("Layout application requested"),
    );
    let tabs = vec![TabId::new(8), TabId::new(9)];
    t.host(C::NewTabsWithLayoutInfo(file("work", 2)), T::TabIds(tabs));
    t.run(&view, "open", &[], done("Layout opened"));
    t.host(rename_command("work", "new"), T::Boolean(true));
    t.run(&rename, "", &[("name", "new")], done("Layout renamed"));
    t.listed(&[("new", "Custom · 2 tabs")]);
}

#[test]
fn cancelled_views_cannot_run_their_actions() {
    for message in [
        None,
        Some(Message::Dismiss { opening: 1 }),
        Some(Message::Disconnect),
    ] {
        let mut t = Test::stocked();
        let view = t.file_view("work");
        let form = t.run(&view, "delete", &[], delete_form("work"));
        let message = message.unwrap_or_else(|| Message::Release {
            handles: view.handles().into_iter().chain(form.handles()).collect(),
        });
        t.harness.palette(t.actor.clone(), message).unwrap();
        t.harness.verify().unwrap();
        t.fails(&form, "", &[], UNAVAILABLE);
        t.fails(&view, "open", &[], UNAVAILABLE);
        t.file_view("work");
    }
}

#[test]
fn clients_share_the_inventory_and_act_as_themselves() {
    let mut t = Test::stocked();
    let first = t.file_view("work");
    let first = t.run(&first, "delete", &[], delete_form("work"));
    t.client(2, 11);
    let roots = t.roots();
    t.host(dump_command(Some(11)), dumped(KDL, Some(metadata(1))));
    let current = [("target", "Current tab")];
    let form = t.run(
        &roots,
        "save-layout",
        &current,
        save_form("", "Current tab", &metadata(1)),
    );
    t.host(dump_command(Some(11)), dumped(KDL, Some(metadata(1))));
    t.host(save_command("second", KDL), T::Boolean(true));
    t.run(
        &form,
        "",
        &[("name", "second"), ("target", "Current tab")],
        done("Layout saved"),
    );
    // One client's handles never work for another.
    t.fails(&first, "", &[], UNAVAILABLE);
    let second = t.file_view("work");
    let second = t.run(&second, "delete", &[], delete_form("work"));

    t.client(1, 7);
    t.file_view("second");
    t.host(delete_command("work"), T::Boolean(true));
    t.run(&first, "", &[], done("Layout deleted"));
    t.client(2, 11);
    t.fails(&second, "", &[], GONE);
}

fn session(current: bool, layouts: Vec<LayoutInfo>) -> SessionInfo {
    SessionInfo {
        is_current_session: current,
        available_layouts: layouts,
        ..Default::default()
    }
}

fn sessions(live_sessions: Vec<SessionInfo>) -> T {
    T::SessionList(SessionListSnapshot {
        live_sessions,
        resurrectable_sessions: vec![],
    })
}

#[test]
fn layouts_come_from_the_current_session_before_the_first_event() {
    let mut t = Test::start();
    let live = || {
        sessions(vec![
            session(false, vec![file("other", 1)]),
            session(true, vec![file("work", 1)]),
        ])
    };
    let roots = t.roots();
    let view = t.run(&roots, "layouts", &[], list(""));
    let source = handle(&view, "");
    t.host(C::GetSessionList, live());
    let entry = || vec![action(&id("work"), "work", "Custom · 1 tabs")];
    let found = t.find(Some(source.clone()), "", entry());
    t.host(C::GetSessionList, live());
    let view = manage("work", &metadata_text(&metadata(1)), false, true);
    let view = t.run(&found, &id("work"), &[], view);
    t.host(C::GetSessionList, live());
    let form = t.run(&view, "delete", &[], delete_form("work"));
    // A successful change needs no second read, and later reads use its result.
    t.host(C::GetSessionList, live());
    t.host(delete_command("work"), T::Boolean(true));
    t.run(&form, "", &[], done("Layout deleted"));
    t.find(Some(source.clone()), "", vec![]);
    t.layouts(vec![file("work", 1)], vec![]);
    t.find(Some(source), "", entry());
}

#[test]
fn missing_current_session_is_reported_without_losing_a_save() {
    let mut t = Test::start();
    let gone = "Current session is no longer available";
    let roots = t.roots();
    let view = t.run(&roots, "layouts", &[], list(""));
    t.host(C::GetSessionList, sessions(vec![session(false, vec![])]));
    t.expect_result(Err(gone.into()));
    let (actor, scope, context) = (t.actor.clone(), t.scope(), t.context());
    t.harness
        .discover(actor, scope, context, "", Some(handle(&view, "")))
        .unwrap();
    t.harness.verify().unwrap();

    t.host(dump_command(None), dumped(KDL, Some(metadata(1))));
    let form = t.run(
        &roots,
        "save-layout",
        &[],
        save_form("", "All tabs", &metadata(1)),
    );
    t.host(dump_command(None), dumped(KDL, Some(metadata(1))));
    t.host(save_command("kept", KDL), T::Boolean(true));
    t.host(C::GetSessionList, sessions(vec![]));
    t.run(&form, "", &[("name", "kept")], done("Layout saved"));
    let turn = t.harness.terminals().last().unwrap();
    assert_eq!(
        turn.diagnostics,
        yinz_plugin_sdk::v1::Port::Text(format!("{gone}\n"))
    );
}
