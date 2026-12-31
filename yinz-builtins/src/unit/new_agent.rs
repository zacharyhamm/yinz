use super::*;
use yinz_plugin_sdk::{
    json,
    protocol::encode_command,
    testing::{parent, Harness},
    types::{
        agent::AgentState,
        data::{Mouse, PaneInfo, PaneInfoFocus, PaneInfoProcess, PipeSource},
        internal_ids::TabPosition,
        plugin_data::{DataRows, DataSchemaInfo, DataValue},
        position::{ColumnCount, RowCount},
    },
    ui::take_columns,
    v1::Value as Reply,
    Actor, Json,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
const PANE_REF: &str = "abcdef012345";
const SIZE: (usize, usize) = (30, 60);

fn plan(spec: &AgentSpawnSpec) -> Result<(CommandToRun, GitCheckout), String> {
    match spec.model.as_deref() {
        Some("unknown") => Err("unknown model\n".into()),
        _ => Ok((CommandToRun::default(), GitCheckout::Current)),
    }
}

fn beside(kind: &str, cwd: Option<PathBuf>, target: PaneTarget) -> Result<CommandToRun, String> {
    Ok(CommandToRun {
        path: kind.into(),
        cwd,
        target,
        ..Default::default()
    })
}

/// A running launcher. Every command it sends must be expected first, in order.
struct Modal {
    test: Harness<NewAgent>,
    /// SDK tasks started so far.
    serial: u64,
}

impl Drop for Modal {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.verify();
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Probe {
    Branches,
    Worktrees,
}

impl Modal {
    fn start(configuration: &[(&str, &str)], projects: &[(&str, &str, &str)]) -> Self {
        let mut modal = Self {
            test: Harness::start(NewAgent::new(plan, beside), parent()).unwrap(),
            serial: 0,
        };
        let has = |key| configuration.iter().any(|&(name, _)| name == key);
        let caller = has("caller_terminal_pane_ref");
        modal.unit(subscribe([EventType::AgentProvidersChanged]));
        modal.reply(
            PluginCommand::GetAgentProviders,
            TypedReply::AgentProviders(vec![]),
        );
        let duplicate = has(DUPLICATE);
        if !duplicate {
            modal.expect_projects(projects);
        }
        if caller {
            modal.unit(agents());
        }
        modal.unit(subscribe([
            EventType::Key,
            EventType::Mouse,
            EventType::TabUpdate,
            EventType::PastedText,
            EventType::Visible,
            EventType::PaneUpdate,
            EventType::ModeUpdate,
        ]));
        if !duplicate {
            if !caller {
                let cwd = configuration
                    .iter()
                    .find(|(name, _)| *name == "caller_cwd")
                    .map_or(".", |(_, cwd)| cwd);
                // The project holding the caller starts selected.
                let cwd = projects
                    .iter()
                    .map(|(_, root, _)| *root)
                    .find(|root| Path::new(cwd).starts_with(root))
                    .unwrap_or(cwd);
                modal.expect_probes(cwd, true);
            }
            modal.unit(PluginCommand::SetSelectable(true));
            let title = if caller { "fork agent" } else { "new agent" };
            modal.unit(PluginCommand::RenamePluginPane(
                PluginId::new(1),
                title.into(),
            ));
        }
        modal.load(configuration);
        if !duplicate {
            modal.draw();
        }
        modal
    }

    fn open() -> Self {
        Self::start(&[("caller_cwd", "/work")], &[])
    }

    /// A fork or duplicate of terminal 7.
    fn from_caller(mode: &str) -> Self {
        let caller = [
            (mode, "true"),
            ("caller_terminal_pane_id", "7"),
            ("caller_terminal_pane_ref", PANE_REF),
        ];
        Self::start(&caller, &[])
    }

    fn load(&mut self, configuration: &[(&str, &str)]) {
        let configuration = configuration
            .iter()
            .map(|&(key, value)| (key.into(), value.into()))
            .collect();
        self.test.load(CLIENT, configuration, false).unwrap();
        self.verify();
    }

    /// Every expected command was sent, and no hook failed.
    fn verify(&self) {
        self.test.verify().unwrap();
    }

    fn reply(&mut self, command: PluginCommand, reply: TypedReply) {
        self.test.expect(command, reply).unwrap();
    }

    fn unit(&mut self, command: PluginCommand) {
        self.reply(command, TypedReply::Unit(()));
    }

    fn refuse(&mut self, command: PluginCommand, error: &str) {
        self.test
            .expect_raw(encode_command(command).unwrap(), Err(error.into()));
    }

    fn expect_projects(&mut self, projects: &[(&str, &str, &str)]) {
        for def in store::shared_defs() {
            let schema = DataSchemaInfo {
                namespace: store::SHARED.into(),
                entity: def.name.clone(),
                version: def.version,
                created: false,
                attrs_added: vec![],
                indexes_created: vec![],
                full_text_rebuilt: false,
            };
            let define = PluginCommand::DataDefineEntity {
                namespace: Some(store::SHARED.into()),
                def,
                allow_destructive: false,
            };
            self.reply(define, TypedReply::DataSchema(schema));
        }
        let rows = DataRows {
            columns: ["name", "root", "worktree_dir"].map(str::to_owned).to_vec(),
            rows: projects
                .iter()
                .map(|&(name, root, worktrees)| {
                    [name, root, worktrees]
                        .map(|text| DataValue::Text(text.into()))
                        .to_vec()
                })
                .collect(),
            ..Default::default()
        };
        let request = store::project_list_request().in_namespace(store::SHARED);
        self.reply(
            PluginCommand::DataFetch { request },
            TypedReply::DataFetch(rows),
        );
    }

    /// Expect both Git probes in `cwd`. The SDK subscribes to results while it waits for any.
    fn expect_probes(&mut self, cwd: &str, idle: bool) {
        if idle {
            self.unit(subscribe([EventType::RunCommandResult]));
        }
        for argv in [
            "git for-each-ref --format=%(refname:short) --sort=-committerdate --count=200 refs/heads",
            "git worktree list --porcelain",
        ] {
            self.serial += 1;
            let command = PluginCommand::RunCommand(
                argv.split(' ').map(str::to_owned).collect(),
                BTreeMap::new(),
                cwd.into(),
                BTreeMap::new(),
                None,
                None,
            );
            self.test.expect_run_command(command, self.serial).unwrap();
        }
    }

    fn expect_probes_stopped(&mut self) {
        self.unit(PluginCommand::Unsubscribe(
            [EventType::RunCommandResult].into(),
        ));
    }

    /// Answer a probe from the `round`th pair, and return whether the modal redraws.
    fn answer(&mut self, round: u64, probe: Probe, code: Option<i32>, output: &str) -> bool {
        let serial = round * 2 - u64::from(matches!(probe, Probe::Branches));
        let token = format!("yinz.sdk:{}:{serial}", parent().plugin.generation);
        let context = BTreeMap::from([("yinz.sdk.request".into(), token)]);
        let result = Event::RunCommandResult(code, output.as_bytes().to_vec(), vec![], context);
        self.event(result)
    }

    fn event(&mut self, event: Event) -> bool {
        let done = self.test.update(CLIENT, event).unwrap();
        done.value.unwrap();
        done.render_requested
    }

    fn key(&mut self, key: &str) -> bool {
        self.event(Event::Key(key.parse().unwrap()))
    }

    fn keys(&mut self, keys: &str) {
        for key in keys.split(", ") {
            self.key(key);
        }
    }

    fn mouse(&mut self, mouse: Mouse) -> bool {
        self.event(Event::Mouse(mouse))
    }

    fn snapshot(&mut self, payload: &Json) -> bool {
        self.message("agent_snapshot", Some(payload.to_string()))
    }

    fn message(&mut self, name: &str, payload: Option<String>) -> bool {
        let source = PipeSource::Plugin(PluginId::new(2));
        let message = PipeMessage::new(source, name, &payload, &None, false);
        let done = self.test.pipe(CLIENT, message).unwrap();
        done.value.unwrap();
        done.render_requested
    }

    fn focus(&self) -> String {
        let state = self.state();
        state.dialog.form().focused_id().unwrap_or_default().into()
    }

    fn focus_on(&mut self, id: &str) {
        for _ in 0..14 {
            if self.focus() == id {
                return;
            }
            self.key("Tab");
        }
        panic!("no field {id}");
    }

    /// Replace the text of a field.
    fn enter(&mut self, id: &str, text: &str) {
        self.focus_on(id);
        self.keys("Enter, Ctrl a, Ctrl k");
        self.event(Event::PastedText(text.into()));
        self.key("Enter");
        assert_eq!(self.text(id), text);
    }

    /// Move `down` rows in a select and choose that one.
    fn choose(&mut self, id: &str, down: usize) {
        self.focus_on(id);
        self.key("Enter");
        for _ in 0..down {
            self.key("Down");
        }
        self.key("Enter");
    }

    fn press(&mut self, button: &str) -> bool {
        self.focus_on(button);
        self.key("Enter")
    }

    fn state(&self) -> std::cell::Ref<'_, State> {
        self.test.plugin().0.borrow()
    }

    fn text(&self, id: &str) -> String {
        self.state().text(id)
    }

    fn error(&self) -> Option<String> {
        self.state().error.clone()
    }

    /// Every piece of text on screen, with the line and column it starts at.
    fn draw_at(&mut self, rows: usize, columns: usize) -> Vec<(usize, usize, String)> {
        let cursor = {
            let state = self.state();
            let mut dialog = state.dialog.clone();
            dialog.set_help(Some(Text::new(state.help())));
            dialog.set_status(state.status(columns));
            dialog.render_buffer(Rect::new(0, 0, columns, rows)).cursor
        };
        if let Some(cursor) = cursor {
            self.unit(PluginCommand::ShowCursor(cursor));
        }
        let done = self.test.render(CLIENT, rows, columns).unwrap();
        let Ok(Reply::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}");
        };
        drawn(&frame)
    }

    fn draw(&mut self) -> Vec<(usize, usize, String)> {
        self.draw_at(SIZE.0, SIZE.1)
    }

    fn find(&mut self, text: &str) -> (usize, usize) {
        position(&self.draw(), text)
    }

    fn shows(&mut self, text: &str) -> bool {
        self.draw().iter().any(|(_, _, drawn)| drawn.contains(text))
    }

    fn expect_closed(&mut self, launched: Option<u32>) {
        if let Some(pane) = launched {
            self.unit(PluginCommand::FocusTerminalPane(
                TerminalId::new(pane),
                false,
                false,
            ));
        }
        self.unit(PluginCommand::CloseSelf);
    }
}

/// Decode the text components in a frame: `<kind>;<x>/<y>/<width>/<height>;<styles><bytes>`.
fn drawn(frame: &str) -> Vec<(usize, usize, String)> {
    frame
        .split("\u{1b}P")
        .skip(1)
        .map(|component| {
            let component = component.split("\u{1b}\\").next().unwrap();
            let [_, place, text] = component.splitn(3, ';').collect::<Vec<_>>()[..] else {
                panic!("unexpected component {component:?}");
            };
            let mut place = place.split('/').map(|number| number.parse().unwrap_or(0));
            let (column, line) = (place.next().unwrap(), place.next().unwrap());
            let bytes = text.rsplit('$').next().unwrap();
            let bytes = bytes
                .split(',')
                .filter_map(|byte| byte.trim_start_matches(char::is_alphabetic).parse().ok())
                .collect();
            (line, column, String::from_utf8(bytes).unwrap())
        })
        .collect()
}

/// The middle of the last drawn text that contains `text`: an open list is drawn last.
fn position(drawn: &[(usize, usize, String)], text: &str) -> (usize, usize) {
    drawn
        .iter()
        .rev()
        .find_map(|(line, column, drawn)| {
            let before = drawn.split_once(text)?.0.chars().count();
            Some((*line, column + before + text.chars().count() / 2))
        })
        .unwrap_or_else(|| panic!("{text:?} is not in {drawn:?}"))
}

fn agents() -> PluginCommand {
    PluginCommand::MessageToPlugin(MessageToPlugin::new("agent_subscribe"))
}

fn said(message: &str) -> PluginCommand {
    PluginCommand::Notify(message.into(), None, None)
}

/// What the form asks for with only a branch filled in.
fn spec(branch: &str) -> AgentSpawnSpec {
    AgentSpawnSpec {
        kind: Some("Codex".into()),
        model: Some("".into()),
        prompt: Some("".into()),
        branch: Some(branch.into()),
        base: Some("main".into()),
        worktree: Some(true),
        reuse: Some(false),
        allow_outside_worktree: Some(false),
        ..Default::default()
    }
}

fn spawn(spec: AgentSpawnSpec, directory: &str) -> PluginCommand {
    PluginCommand::SpawnAgent {
        spec,
        source_directory: Some(directory.into()),
        cwd: None,
        name: None,
        context: BTreeMap::new(),
        start_suppressed: false,
    }
}

fn spawned(pane: u32) -> TypedReply {
    TypedReply::Launch(LaunchReply::SpawnAgent {
        pane_id: TerminalId::new(pane),
        branch: None,
        cwd: None,
    })
}

fn source(command: Option<&str>) -> Json {
    json!({"panes": [{
        "pane_id": 7, "title": "agent", "command": command, "cwd": "/work/topic",
        "status": "Running", "tab": [1, "work"]
    }], "activity": {}, "manual_kinds": {}})
}

/// Opening `kind` beside terminal 7, in its folder.
fn open_near(kind: &str, cwd: &str, target: PaneTarget) -> PluginCommand {
    let context = [
        (
            "agent_pane",
            if kind == "cursor" { "cursor" } else { "true" },
        ),
        ("agent_agent_host_cwd", "true"),
        ("agent_source_pane", "terminal_7"),
        ("agent_source_pane_ref", PANE_REF),
    ];
    PluginCommand::OpenCommandPaneNearPlugin(
        beside(kind, Some(cwd.into()), target).unwrap(),
        context
            .iter()
            .map(|&(key, value)| (key.into(), value.into()))
            .collect(),
    )
}

fn opened(pane: Option<u32>) -> TypedReply {
    TypedReply::Launch(LaunchReply::NullableTerminal(pane.map(TerminalId::new)))
}

fn provider(efforts: &[&str], permissions: &[&str]) -> Event {
    let flags = |names: &[&str]| -> BTreeMap<String, Vec<String>> {
        names
            .iter()
            .map(|&name| (name.into(), vec![format!("--{name}")]))
            .collect()
    };
    let mut provider = AgentProvider {
        kind: "fixture-agent".into(),
        executable: "fixture-agent".into(),
        ..Default::default()
    };
    provider.launch.efforts = flags(efforts);
    provider.launch.permissions = flags(permissions);
    Event::AgentProvidersChanged(vec![provider])
}

const FIELDS: [&str; 13] = [
    "project",
    "agent",
    "model",
    "effort",
    "permission_mode",
    "prompt",
    "create_branch",
    "base",
    "branch",
    "worktree",
    "path",
    "reuse",
    "create",
];

#[test]
fn tab_and_shift_tab_visit_every_field_in_both_directions() {
    let mut modal = Modal::open();
    for field in FIELDS {
        assert_eq!(modal.focus(), field);
        assert!(modal.key("Tab"));
    }
    assert_eq!(modal.focus(), "project");
    for field in FIELDS.iter().rev() {
        assert!(modal.key("Shift Tab"));
        assert_eq!(modal.focus(), *field);
    }
}

#[test]
fn every_picker_opens_and_chooses_from_the_keyboard() {
    let projects = [("beta", "/work/beta", "/tmp/beta trees")];
    let mut modal = Modal::start(&[("caller_cwd", "/elsewhere")], &projects);
    modal.answer(1, Probe::Branches, Some(0), "main\nrelease\n");
    modal.expect_probes_stopped();
    modal.answer(
        1,
        Probe::Worktrees,
        Some(0),
        "worktree /elsewhere\n\nworktree /elsewhere/trees/one\n",
    );
    modal.choose("agent", 1);
    assert_eq!(modal.text("agent"), "Claude");
    for id in ["effort", "permission_mode"] {
        assert_eq!(modal.text(id), AGENT_DEFAULT);
        modal.choose(id, 1);
        assert_ne!(modal.text(id), AGENT_DEFAULT);
    }
    for (id, chosen) in [
        ("base", "release"),
        ("branch", "release"),
        ("path", "trees"),
    ] {
        modal.focus_on(id);
        modal.keys("Enter, Ctrl a, Ctrl k");
        modal.event(Event::PastedText(chosen[..3].into()));
        modal.draw();
        modal.keys("Down, Enter");
        assert_eq!(modal.text(id), chosen);
    }
    modal.expect_probes("/work/beta", true);
    modal.choose("project", 1);
    assert_eq!(modal.text("project"), "beta");
}

#[test]
fn every_builtin_permission_mode_explains_what_it_allows() {
    let columns = 80 / 2 - 2; // Half the tab, less the frame.
    for (index, &kind) in OFFERED.iter().enumerate() {
        let mut modal = Modal::open();
        modal.choose("agent", index);
        assert_eq!(modal.state().kind(), kind);
        modal.focus_on("permission_mode");
        let default_help = modal.state().help();
        assert_eq!(default_help, "Uses the agent's permission settings");

        for mode in permission_modes(kind) {
            modal.choose("permission_mode", 1);
            assert_eq!(modal.text("permission_mode"), mode);
            let help = modal.state().help();
            assert_ne!(help, default_help, "{kind} {mode}");
            let frame = modal.draw_at(SIZE.0, columns);
            assert!(
                frame.iter().any(|(_, _, text)| text == &help),
                "{kind} {mode}"
            );
            assert_eq!(take_columns(&help, columns), help, "{kind} {mode}");
            let warning = match (kind, mode.as_str()) {
                ("codex", "skip") => "Bypasses approvals AND sandbox",
                ("claude", "skip" | "bypassPermissions") | ("agy", "skip") => {
                    "Bypasses all permission checks"
                },
                ("cursor", "skip" | "force") => "Allows commands without approval",
                ("muse", "skip") => "No approvals/sandbox. Trusts dir 1 run",
                _ => continue,
            };
            assert_eq!(help, warning, "{kind} {mode}");
        }
    }
}

#[test]
fn dropdown_rows_follow_the_pointer_at_every_viewport() {
    for (rows, columns) in [(30, 60), (14, 34)] {
        let mut modal = Modal::open();
        modal.focus_on("agent");
        modal.key("Enter");
        let list = modal.draw_at(rows, columns);
        let (line, column) = position(&list, "Claude");
        assert!(modal.mouse(Mouse::Hover(line as isize, column)));
        assert_eq!(
            position(&modal.draw_at(rows, columns), "Claude"),
            (line, column),
            "hovering moved the list at {rows}x{columns}"
        );
        // The wheel moves the list under the pointer without choosing.
        modal.event(provider(&[], &[]));
        modal.draw_at(rows, columns);
        modal.mouse(Mouse::Hover(line as isize, column));
        assert!(modal.mouse(Mouse::ScrollDown(1)));
        modal.draw_at(rows, columns);
        assert_eq!(modal.text("agent"), "Codex");
        modal.mouse(Mouse::Hover(line as isize, column));
        modal.mouse(Mouse::ScrollUp(1));
        assert_eq!(
            position(&modal.draw_at(rows, columns), "Claude"),
            (line, column)
        );
        // Only a release on the pressed row chooses it.
        modal.mouse(Mouse::LeftClick(line as isize, column));
        modal.draw_at(rows, columns);
        assert_eq!(modal.text("agent"), "Codex");
        modal.mouse(Mouse::Release(line as isize, column));
        modal.draw_at(rows, columns);
        assert_eq!(modal.text("agent"), "Claude", "at {rows}x{columns}");
    }
}

#[test]
fn a_click_below_an_open_list_dismisses_it_without_choosing() {
    let mut modal = Modal::open();
    modal.focus_on("agent");
    modal.key("Enter");
    modal.draw();
    let below = (SIZE.0 - 1, SIZE.1 / 2);
    assert!(modal.mouse(Mouse::LeftClick(below.0 as isize, below.1)));
    modal.draw();
    modal.mouse(Mouse::Release(below.0 as isize, below.1));
    assert_eq!(modal.text("agent"), "Codex");
    assert!(!modal.shows("Claude"));
}

#[test]
fn clicking_the_create_button_launches() {
    let mut modal = Modal::open();
    modal.enter("branch", "topic");
    let (line, column) = modal.find("Create agent");
    modal.mouse(Mouse::LeftClick(line as isize, column));
    modal.draw();
    modal.reply(spawn(spec("topic"), "/work"), spawned(11));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.mouse(Mouse::Release(line as isize, column));
}

#[test]
fn changing_project_probes_its_root_and_drops_replies_for_the_old_one() {
    let projects = [
        ("alpha", "/work/alpha", "trees"),
        ("beta", "/work/beta", "/tmp/beta trees"),
    ];
    let mut modal = Modal::start(&[("caller_cwd", "/work/alpha/src")], &projects);
    assert_eq!(modal.text("project"), "alpha");
    assert_eq!(modal.text("path"), "trees");
    modal.expect_probes("/work/beta", false);
    modal.choose("project", 1);
    assert_eq!(modal.text("project"), "beta");
    assert_eq!(modal.text("path"), "/tmp/beta trees");
    for probe in [Probe::Branches, Probe::Worktrees] {
        assert!(!modal.answer(1, probe, Some(0), "worktree /stale\nstale\n"));
    }
    assert_eq!(modal.text("path"), "/tmp/beta trees");
    assert!(modal.answer(2, Probe::Branches, Some(0), "beta-topic\n"));
    modal.focus_on("base");
    modal.keys("Enter, Ctrl a, Ctrl k");
    modal.event(Event::PastedText("t".into()));
    assert!(modal.shows("beta-topic"));
    assert!(!modal.shows("stale"));
}

#[test]
fn only_a_reported_failure_discards_probe_output() {
    for (code, accepted) in [(None, true), (Some(0), true), (Some(1), false)] {
        let mut modal = Modal::start(
            &[("caller_cwd", "/linked")],
            &[("alpha", "/work/alpha", "trees")],
        );
        assert_eq!(modal.text("path"), WORKTREE_PREFIX);
        let output = "worktree /work/alpha\n\nworktree /linked\n";
        assert_eq!(modal.answer(1, Probe::Worktrees, code, output), accepted);
        let path = if accepted { "trees" } else { WORKTREE_PREFIX };
        assert_eq!(modal.text("path"), path, "exit code {code:?}");
    }
}

#[test]
fn a_typed_worktree_directory_survives_the_probe_and_is_sent() {
    let mut modal = Modal::start(
        &[("caller_cwd", "/linked")],
        &[("alpha", "/work/alpha", "trees")],
    );
    modal.enter("path", "/manual");
    modal.enter("branch", "topic");
    assert!(modal.answer(1, Probe::Worktrees, Some(0), "worktree /work/alpha\n"));
    assert_eq!(modal.text("path"), "/manual");
    let manual = AgentSpawnSpec {
        worktree_dir: Some("/manual".into()),
        ..spec("topic")
    };
    modal.reply(spawn(manual, "/linked"), spawned(11));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.press("create");
}

#[test]
fn worktree_suggestions_are_parents_relative_to_the_primary_checkout() {
    let paths = worktree_paths(
        "worktree /work\nHEAD 1\n\nworktree /work/.worktrees/a\n\nworktree /work/.worktrees/b\n\n\
         worktree /work/c\n\nworktree /work-two/d\n\nworktree /e\n",
    );
    assert_eq!(
        worktree_directories(&paths),
        [".worktrees", "/work-two", "/"]
    );
    assert!(worktree_directories(&[]).is_empty());
}

#[test]
fn closing_cancels_probes_and_ignores_everything_after() {
    for close in [Event::Key("Esc".parse().unwrap()), Event::Visible(false)] {
        let mut modal = Modal::open();
        modal.expect_closed(None);
        modal.expect_probes_stopped();
        modal.event(close);
        for probe in [Probe::Branches, Probe::Worktrees] {
            assert!(!modal.answer(1, probe, Some(0), "worktree /late\n"));
        }
        for event in [
            Event::Key("Enter".parse().unwrap()),
            Event::PastedText("late".into()),
            Event::Visible(false),
            tab(40, 100),
        ] {
            assert!(!modal.event(event));
        }
    }
}

#[test]
fn every_option_reaches_the_launch_request() {
    let projects = [("beta", "/work/beta", "/tmp/beta trees")];
    let mut modal = Modal::start(&[("caller_cwd", "/elsewhere")], &projects);
    modal.expect_probes("/work/beta", false);
    modal.choose("project", 1);
    modal.choose("agent", 1);
    modal.enter("model", "opus");
    modal.choose("effort", 1);
    modal.choose("permission_mode", 1);
    let (effort, permission_mode) = (modal.text("effort"), modal.text("permission_mode"));
    modal.enter("prompt", "fix it");
    modal.enter("base", "release");
    modal.enter("branch", "topic");
    modal.focus_on("reuse");
    modal.key("Enter");
    let request = AgentSpawnSpec {
        kind: Some("Claude".into()),
        model: Some("opus".into()),
        effort: Some(effort),
        permission_mode: Some(permission_mode),
        prompt: Some("fix it".into()),
        base: Some("release".into()),
        worktree_dir: Some("/tmp/beta trees".into()),
        reuse: Some(true),
        ..spec("topic")
    };
    modal.reply(spawn(request, "/work/beta"), spawned(11));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.press("create");
}

#[test]
fn a_launch_hides_the_panel_then_focuses_the_agent_then_closes() {
    let mut modal = Modal::open();
    let own = PaneInfo {
        id: PaneId::Plugin(PluginId::new(1)),
        ..Default::default()
    };
    let panel = |id| PaneInfo {
        id: PaneId::Plugin(PluginId::new(id)),
        pane_tabs: Some(
            serde_json::from_value(json!({
                "id": 7, "pane_id": {"Plugin": id}, "active": 0, "bar_focused": [],
                "overlay_group": true, "tabs": []
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    modal.event(Event::PaneUpdate(PaneManifest {
        panes: [
            (TabPosition::new(0), vec![panel(30)]),
            (TabPosition::new(1), vec![own, panel(20)]),
        ]
        .into(),
    }));
    modal.enter("branch", "topic");
    modal.reply(spawn(spec("topic"), "/work"), spawned(11));
    let panel = PaneId::Plugin(PluginId::new(20));
    modal.unit(PluginCommand::HidePaneWithId(panel));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.press("create");
    modal.verify();
    // The agent is running, so a queued second Enter must not start another.
    assert!(!modal.key("Enter"));
}

#[test]
fn a_launch_closes_the_modal_even_when_focusing_fails() {
    let mut modal = Modal::open();
    modal.enter("branch", "topic");
    modal.reply(spawn(spec("topic"), "/work"), spawned(11));
    let focus = PluginCommand::FocusTerminalPane(TerminalId::new(11), false, false);
    modal.refuse(focus, "pane is gone");
    modal.expect_closed(None);
    modal.expect_probes_stopped();
    modal.press("create");
    assert!(!modal.key("Enter"));
}

#[test]
fn validation_plan_and_host_errors_leave_the_form_ready_to_retry() {
    let mut modal = Modal::open();
    assert!(modal.press("create"));
    assert_eq!(modal.error().unwrap(), "branch and base are required");
    assert!(modal.shows("branch and base are required"));

    modal.enter("branch", "topic");
    assert_eq!(modal.error(), None);
    modal.enter("path", " ");
    modal.press("create");
    assert_eq!(modal.error().unwrap(), "worktree directory is required");

    // Rejected before the host is asked.
    modal.enter("path", "trees");
    modal.enter("model", "unknown");
    modal.press("create");
    assert_eq!(modal.error().unwrap(), "unknown model");

    modal.enter("model", "");
    let request = || {
        let spec = AgentSpawnSpec {
            worktree_dir: Some("trees".into()),
            ..spec("topic")
        };
        spawn(spec, "/work")
    };
    modal.refuse(request(), "branch is checked out\n");
    modal.press("create");
    assert_eq!(modal.error().unwrap(), "branch is checked out");
    assert!(modal.shows("branch is checked out"));

    modal.reply(request(), spawned(11));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.press("create");
}

#[test]
fn branch_and_worktree_boxes_stay_consistent() {
    let mut modal = Modal::open();
    modal.focus_on("create_branch");
    modal.key("Enter");
    assert!(!modal.state().checked("create_branch"));
    assert!(!modal.state().checked("worktree"));
    modal.focus_on("worktree");
    modal.key("Enter");
    assert!(modal.state().checked("create_branch"));
    modal.key("Enter");
    assert!(modal.state().checked("create_branch"));
    modal.focus_on("create_branch");
    modal.key("Enter");
    // No Git work: the branch fields are not sent.
    let request = AgentSpawnSpec {
        branch: None,
        worktree: None,
        allow_outside_worktree: Some(true),
        ..spec("")
    };
    modal.reply(spawn(request, "/work"), spawned(11));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.press("create");
}

#[test]
fn provider_changes_reset_options_only_for_a_removed_agent() {
    let mut modal = Modal::open();
    assert!(modal.event(provider(&["high"], &["skip"])));
    modal.choose("agent", OFFERED.len());
    assert_eq!(modal.text("agent"), "Fixture-agent");
    modal.choose("effort", 1);
    modal.choose("permission_mode", 1);
    assert!(modal.shows("Uses the agent's permission settings"));
    modal.event(provider(&["high", "low"], &["skip"]));
    assert_eq!(modal.text("effort"), "high");
    assert_eq!(modal.text("permission_mode"), "skip");
    modal.event(Event::AgentProvidersChanged(vec![]));
    assert_eq!(modal.text("agent"), "");
    modal.press("create");
    assert!(modal.error().unwrap().contains("Provider is unavailable"));
    assert_eq!(modal.text("effort"), AGENT_DEFAULT);
    assert_eq!(modal.text("permission_mode"), AGENT_DEFAULT);
}

#[test]
fn provider_options_declared_through_the_environment_are_offered_and_sent() {
    let provider: AgentProvider = serde_json::from_value(serde_json::json!({
        "kind": "fixture-agent", "executable": "fixture-agent",
        "launch": {
            "efforts": {"high": ["--high"]},
            "model_env": {"FIXTURE_MODEL": "{value}"},
            "effort_env": {"low": {"FIXTURE_EFFORT": "{value}"}},
            "permission_env": {"skip": {"FIXTURE_ASK": "0"}},
            "permission_descriptions": {"skip": "Never asks here"}
        }
    }))
    .unwrap();
    let mut modal = Modal::open();
    assert!(modal.event(Event::AgentProvidersChanged(vec![provider])));
    modal.choose("agent", OFFERED.len());
    assert_eq!(modal.text("agent"), "Fixture-agent");
    modal.choose("effort", 2);
    assert_eq!(modal.text("effort"), "low");
    modal.choose("permission_mode", 1);
    assert_eq!(modal.text("permission_mode"), "skip");
    assert!(modal.shows("Never asks here"));
    modal.enter("model", "large");
    modal.enter("branch", "topic");
    let request = AgentSpawnSpec {
        kind: Some("Fixture-agent".into()),
        model: Some("large".into()),
        effort: Some("low".into()),
        permission_mode: Some("skip".into()),
        ..spec("topic")
    };
    modal.reply(spawn(request, "/work"), spawned(11));
    modal.expect_closed(Some(11));
    modal.expect_probes_stopped();
    modal.press("create");
}

#[test]
fn confirm_first_agent_after_removal_preserves_prompt() {
    let prompt = "Keep this\nwhole prompt";
    for mouse in [false, true] {
        let mut modal = Modal::start(&[("caller_cwd", "/work"), ("initial_prompt", prompt)], &[]);
        modal.enter("branch", "topic");
        modal.event(provider(&[], &[]));
        modal.choose("agent", OFFERED.len());
        modal.event(Event::AgentProvidersChanged(vec![]));
        modal.event(Event::AgentProvidersChanged(vec![]));
        modal.press("create");
        assert!(modal.error().unwrap().contains("Provider is unavailable"));
        if mouse {
            modal.focus_on("agent");
            modal.key("Enter");
            let (line, column) = modal.find("Codex");
            modal.mouse(Mouse::LeftClick(line as isize, column));
            modal.draw();
            modal.mouse(Mouse::Release(line as isize, column));
        } else {
            modal.choose("agent", 0);
        }
        assert_eq!(modal.text("agent"), "Codex");
        assert_eq!(modal.text("prompt"), prompt);
        let request = AgentSpawnSpec {
            prompt: Some(prompt.into()),
            ..spec("topic")
        };
        modal.reply(spawn(request, "/work"), spawned(11));
        modal.expect_closed(Some(11));
        modal.expect_probes_stopped();
        modal.press("create");
    }
}

#[test]
fn changing_agent_resets_effort_and_approval_mode() {
    let mut modal = Modal::open();
    modal.choose("effort", 1);
    modal.choose("permission_mode", 1);
    assert_ne!(modal.text("effort"), AGENT_DEFAULT);
    modal.choose("agent", 1);
    assert_eq!(modal.text("effort"), AGENT_DEFAULT);
    assert_eq!(modal.text("permission_mode"), AGENT_DEFAULT);
}

#[test]
fn a_prefilled_prompt_reports_what_one_row_hides() {
    let prompt = "Todo: first\n\nKeep all of this.";
    let mut modal = Modal::start(&[("caller_cwd", "/work"), ("initial_prompt", prompt)], &[]);
    assert_eq!(modal.text("prompt"), prompt);
    assert!(modal.shows("prompt: 3 lines, 30 chars"));
    let mut short = Modal::start(&[("initial_prompt", "short")], &[]);
    assert!(!short.shows("prompt: "));
}

fn tab(rows: usize, columns: usize) -> Event {
    Event::TabUpdate(vec![TabInfo {
        active: true,
        viewport_rows: RowCount::new(rows),
        display_area_columns: ColumnCount::new(columns),
        ..Default::default()
    }])
}

#[test]
fn the_modal_is_resized_only_when_the_tab_changes_its_size() {
    let mut modal = Modal::open();
    let place = |y, width, height| {
        let placement = FloatingPaneCoordinates {
            y: Some(Fixed(y)),
            width: Some(Fixed(width)),
            height: Some(Fixed(height)),
            ..Default::default()
        };
        let own = PaneId::Plugin(PluginId::new(1));
        PluginCommand::ChangeFloatingPanesCoordinates(vec![(own, placement)])
    };
    let height = modal.state().dialog.height() + 2;
    modal.unit(place(10, 60, height));
    modal.event(tab(50, 200));
    modal.event(tab(50, 200));
    modal.unit(place(0, 40, 12));
    modal.event(tab(12, 79));
}

#[test]
fn callers_without_a_pane_id_and_reference_are_not_used() {
    let id = "caller_terminal_pane_id";
    let pane_ref = "caller_terminal_pane_ref";
    for caller in [
        vec![],
        vec![(id, "7")],
        vec![(id, "7"), (pane_ref, "")],
        vec![(pane_ref, PANE_REF)],
        vec![(id, "seven"), (pane_ref, PANE_REF)],
        vec![(id, "-7"), (pane_ref, PANE_REF)],
        vec![(id, "4294967296"), (pane_ref, PANE_REF)],
    ] {
        let configuration = |mode| {
            let mut configuration = caller.clone();
            configuration.push((mode, "true"));
            configuration
        };
        let mut duplicate = Modal {
            test: Harness::start(NewAgent::new(plan, beside), parent()).unwrap(),
            serial: 0,
        };
        duplicate.unit(subscribe([EventType::AgentProvidersChanged]));
        duplicate.reply(
            PluginCommand::GetAgentProviders,
            TypedReply::AgentProviders(vec![]),
        );
        duplicate.unit(said("duplicate needs a focused agent pane"));
        duplicate.unit(PluginCommand::CloseSelf);
        duplicate.load(&configuration(DUPLICATE));
        assert!(!duplicate.snapshot(&source(Some("codex"))));

        assert!(Caller::new(
            &configuration("fork_focused")
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect()
        )
        .is_none());
    }
    // A fork falls back to the ordinary form and says why.
    let mut fork = Modal::start(&[("fork_focused", "true")], &[]);
    assert!(fork.shows("New agent"));
    assert!(fork.shows("fork needs a focused agent pane"));
}

#[test]
fn a_fork_waits_for_its_source_then_preselects_another_agent() {
    for (kind, target) in [("codex", "claude"), ("claude", "codex")] {
        let mut modal = Modal::from_caller("fork_focused");
        assert!(modal.shows("Fork agent"));
        // The agent service can start after the modal.
        modal.unit(agents());
        modal.message("agent_hello", None);
        for payload in [None, Some("not json".into())] {
            assert!(!modal.message("agent_snapshot", payload));
        }
        assert!(modal.snapshot(&source(Some(kind))));
        assert!(modal.shows(&format!("forking {kind} in topic")));
        assert_eq!(modal.text("agent").to_lowercase(), target);
        // The first snapshot decides. Later ones must not undo the user's choice.
        modal.choose("agent", 2);
        let chosen = modal.text("agent").to_lowercase();
        assert!(!modal.snapshot(&source(None)));
        assert!(!modal.message("agent_hello", None));
        let open = open_near(&chosen, "/work/topic", PaneTarget::Local);
        modal.reply(open, opened(Some(12)));
        modal.expect_closed(Some(12));
        modal.press("fork");
        assert!(!modal.key("Enter"));
    }
}

#[test]
fn a_fork_pressed_before_its_source_arrives_does_not_launch() {
    let mut modal = Modal::from_caller("fork_focused");
    modal.press("fork");
    assert!(modal.shows("still reading the focused pane"));
}

#[test]
fn a_refused_fork_shows_the_hosts_reason_and_can_be_retried() {
    let mut modal = Modal::from_caller("fork_focused");
    modal.snapshot(&source(Some("codex")));
    let open = || open_near("claude", "/work/topic", PaneTarget::Local);
    modal.refuse(open(), "source pane belongs to another server\n");
    modal.press("fork");
    assert!(modal.shows("source pane belongs to another server"));
    modal.reply(open(), opened(None));
    modal.press("fork");
    assert!(modal.shows("could not open a pane"));
    modal.reply(open(), opened(Some(12)));
    modal.expect_closed(Some(12));
    modal.press("fork");
}

#[test]
fn a_fork_of_a_shell_never_launches() {
    let mut modal = Modal::from_caller("fork_focused");
    assert!(modal.snapshot(&source(None)));
    assert!(modal.shows(NOT_AN_AGENT));
    modal.choose("agent", 1);
    assert_eq!(modal.error().unwrap(), NOT_AN_AGENT);
    modal.press("fork");
    assert!(modal.shows(NOT_AN_AGENT));
}

#[test]
fn a_duplicate_opens_one_agent_and_never_draws_a_pane() {
    let mut modal = Modal::from_caller(DUPLICATE);
    for event in [
        Event::Key("Enter".parse().unwrap()),
        Event::PastedText("text".into()),
        Event::Visible(false),
        tab(40, 100),
    ] {
        assert!(!modal.event(event));
    }
    let done = modal.test.render(CLIENT, 20, 60).unwrap();
    assert_eq!(done.value, Ok(Reply::Frame(String::new())));
    modal.reply(
        open_near("codex", "/work/topic", PaneTarget::Local),
        opened(Some(12)),
    );
    modal.expect_closed(Some(12));
    assert!(!modal.snapshot(&source(Some("codex"))));
    assert!(!modal.snapshot(&source(Some("codex"))));
}

#[test]
fn a_failed_duplicate_says_why_and_closes() {
    let open = || open_near("codex", "/work/topic", PaneTarget::Local);
    let mut shell = Modal::from_caller(DUPLICATE);
    shell.unit(said(NOT_AN_AGENT));
    shell.expect_closed(None);
    shell.snapshot(&source(None));

    let mut refused = Modal::from_caller(DUPLICATE);
    refused.refuse(open(), "no room for a pane\n");
    refused.unit(said("no room for a pane"));
    refused.expect_closed(None);
    refused.snapshot(&source(Some("codex")));

    let mut unopened = Modal::from_caller(DUPLICATE);
    unopened.reply(open(), opened(None));
    unopened.unit(said("could not open a pane"));
    unopened.expect_closed(None);
    unopened.snapshot(&source(Some("codex")));
}

#[test]
fn a_source_missing_from_the_snapshot_is_read_from_the_host() {
    let lookup = || PluginCommand::GetPaneInfo(PaneId::Terminal(TerminalId::new(7)));
    let sandbox = PaneTarget::bubblewrap(Path::new("/sandbox")).unwrap();
    for target in [PaneTarget::Local, sandbox] {
        let mut modal = Modal::from_caller(DUPLICATE);
        let pane = PaneInfo {
            id: PaneId::Terminal(TerminalId::new(7)),
            focus: PaneInfoFocus {
                is_suppressed: true,
                ..Default::default()
            },
            process: PaneInfoProcess {
                terminal_command: Some("codex".into()),
                cwd: Some("/hidden/work".into()),
                target: target.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        modal.reply(lookup(), TypedReply::PaneInfo(Some(pane)));
        modal.reply(open_near("codex", "/hidden/work", target), opened(Some(12)));
        modal.expect_closed(Some(12));
        modal.snapshot(&json!({"panes": null}));
    }
    let mut gone = Modal::from_caller(DUPLICATE);
    gone.reply(lookup(), TypedReply::PaneInfo(None));
    gone.unit(said(NOT_AN_AGENT));
    gone.expect_closed(None);
    gone.snapshot(&json!({"panes": []}));
}

#[test]
fn a_manual_kind_and_the_agents_own_folder_win() {
    let mut modal = Modal::from_caller(DUPLICATE);
    let mut snapshot = source(None);
    snapshot["manual_kinds"] = json!({"7": "pi"});
    snapshot["panes"][0]["agent"] = json!({
        "kind": "codex", "state": AgentState::Idle, "cwd": "/agent/folder"
    });
    modal.reply(
        open_near("pi", "/agent/folder", PaneTarget::Local),
        opened(Some(12)),
    );
    modal.expect_closed(Some(12));
    modal.snapshot(&snapshot);
}

#[test]
fn reopening_lists_saved_projects_and_selects_the_one_containing_the_caller() {
    let projects = [
        ("alpha", "/work/alpha", ""),
        ("beta", "/work/beta", "/tmp/beta trees"),
    ];
    for _ in 0..2 {
        let mut modal = Modal::start(&[("caller_cwd", "/work/beta/src")], &projects);
        assert_eq!(modal.text("project"), "beta");
        assert_eq!(modal.text("path"), "/tmp/beta trees");
        modal.key("Enter");
        for option in [CURRENT_DIRECTORY, "alpha", "beta"] {
            assert!(modal.shows(option), "{option}");
        }
    }
}

#[test]
fn a_launcher_without_the_project_store_still_offers_the_current_directory() {
    let mut modal = Modal {
        test: Harness::start(NewAgent::new(plan, beside), parent()).unwrap(),
        serial: 0,
    };
    modal.unit(subscribe([EventType::AgentProvidersChanged]));
    modal.refuse(PluginCommand::GetAgentProviders, "unavailable");
    let define = PluginCommand::DataDefineEntity {
        namespace: Some(store::SHARED.into()),
        def: store::shared_defs().remove(0),
        allow_destructive: false,
    };
    modal.refuse(define, "store is closed");
    modal.unit(subscribe([
        EventType::Key,
        EventType::Mouse,
        EventType::TabUpdate,
        EventType::PastedText,
        EventType::Visible,
        EventType::PaneUpdate,
        EventType::ModeUpdate,
    ]));
    modal.expect_probes("/work", true);
    modal.unit(PluginCommand::SetSelectable(true));
    modal.unit(PluginCommand::RenamePluginPane(
        PluginId::new(1),
        "new agent".into(),
    ));
    modal.load(&[("caller_cwd", "/work")]);
    assert_eq!(modal.text("project"), CURRENT_DIRECTORY);
}

#[test]
fn only_duplication_declares_no_pane() {
    let pane = |key: &str, value: &str| {
        <NewAgent as Plugin>::pane(&BTreeMap::from([(key.into(), value.into())]))
    };
    assert!(!pane(DUPLICATE, "true"));
    assert!(pane(DUPLICATE, "false"));
    assert!(pane("fork_focused", "true"));
}

#[test]
fn retired_provider_duplicate_canonical_kind() {
    let mut source = source(None);
    source["panes"][0]["detected"] = json!("opencode");
    for providers in [
        vec![],
        vec![AgentProvider {
            kind: "helper".into(),
            executable: "elsewhere".into(),
            aliases: vec!["opencode".into()],
            ..Default::default()
        }],
        vec![AgentProvider {
            kind: "helper".into(),
            executable: "/opt/bin/opencode".into(),
            ..Default::default()
        }],
    ] {
        let mut duplicate = Modal::from_caller(DUPLICATE);
        duplicate.reply(
            PluginCommand::GetAgentProviders,
            TypedReply::AgentProviders(providers),
        );
        duplicate.unit(said("Provider is unavailable"));
        duplicate.expect_closed(None);
        duplicate.snapshot(&source);
    }
    let mut duplicate = Modal::from_caller(DUPLICATE);
    duplicate.reply(
        PluginCommand::GetAgentProviders,
        TypedReply::AgentProviders(vec![AgentProvider {
            kind: "opencode".into(),
            executable: "distinct".into(),
            ..Default::default()
        }]),
    );
    duplicate.reply(
        open_near("opencode", "/work/topic", PaneTarget::Local),
        opened(Some(12)),
    );
    duplicate.expect_closed(Some(12));
    duplicate.snapshot(&source);
    source["manual_kinds"] = json!({"7":"manual-tool"});
    let mut manual = Modal::from_caller(DUPLICATE);
    manual.reply(
        open_near("manual-tool", "/work/topic", PaneTarget::Local),
        opened(Some(12)),
    );
    manual.expect_closed(Some(12));
    manual.snapshot(&source);
}

#[test]
fn late_fork_source_does_not_replace_a_removed_choice() {
    let mut modal = Modal::from_caller("fork_focused");
    modal.event(provider(&[], &[]));
    modal.choose("agent", OFFERED.len());
    modal.event(Event::AgentProvidersChanged(vec![]));
    modal.snapshot(&source(Some("claude")));
    modal.press("fork");
    assert!(modal.error().unwrap().contains("Provider is unavailable"));
}

#[test]
fn retired_provider_chooser_fork_refresh_and_retry() {
    let mut modal = Modal::from_caller("fork_focused");
    modal.snapshot(&source(Some("codex")));
    let Event::AgentProvidersChanged(providers) = provider(&[], &[]) else {
        unreachable!()
    };
    modal.event(Event::AgentProvidersChanged(providers.clone()));
    modal.choose("agent", OFFERED.len() - 1);
    modal.reply(
        PluginCommand::GetAgentProviders,
        TypedReply::AgentProviders(vec![]),
    );
    modal.press("fork");
    assert!(modal.shows("Provider is unavailable"));
    modal.reply(
        PluginCommand::GetAgentProviders,
        TypedReply::AgentProviders(providers),
    );
    modal.reply(
        open_near("fixture-agent", "/work/topic", PaneTarget::Local),
        opened(Some(12)),
    );
    modal.expect_closed(Some(12));
    modal.press("fork");
}

#[test]
fn retired_provider_modal_guest_error_preserves_input() {
    let mut modal = Modal::open();
    modal.event(provider(&[], &[]));
    modal.choose("agent", OFFERED.len());
    modal.enter("branch", "topic");
    let request = || {
        spawn(
            AgentSpawnSpec {
                kind: Some("Fixture-agent".into()),
                ..spec("topic")
            },
            "/work",
        )
    };
    modal.refuse(request(), "Provider is unavailable");
    modal.press("create");
    assert_eq!(modal.error().as_deref(), Some("Provider is unavailable"));
    assert_eq!(modal.text("branch"), "topic");
    modal.reply(request(), spawned(12));
    modal.expect_closed(Some(12));
    modal.expect_probes_stopped();
    modal.press("create");
}

#[test]
fn a_theme_change_redraws_the_dialog() {
    let mut modal = Modal::open();
    crate::test_support::assert_redraws_for_themes(|event| modal.event(event));
    let mut duplicate = Modal::from_caller(DUPLICATE);
    assert!(!duplicate.event(Event::ModeUpdate(Default::default())));
}
