use super::*;
use crate::{
    configuration_ownership::{entity, generated_slots, owned_slots, ENTITY},
    configuration_rebind::{BindingEdits, Family, Modifiers, NEW_PANE, SUGGESTED_UNLOCK_KEYS},
    project_wizard::probe,
};
use project_data::{projects, store};
use std::{fs, os::unix::fs::symlink, path::Path, process};
use yinz_plugin_sdk::{
    json, protocol,
    protocol::LaunchReply,
    testing::{parent, Harness},
    types::{
        agent::{
            control::{AgentRequest, DirectoryIdentity},
            AgentSpawnSpec,
        },
        data::{FileToOpen, KeyModifier, Mouse, PluginCapabilities},
        input::actions::Action as KeyAction,
        internal_ids::{DataRevision, DataRowId, TerminalId},
        pick::{PickCommand, PickKind, PickOptions, PickResult},
        plugin_data::{
            ApplyReport, DataRows, DataSchemaInfo, DataValue, FetchRequest, Mutation, Pred,
            REV_ABSENT,
        },
    },
    v1::Value as Reply,
    Actor, Json,
};

const PARENT: DirectoryIdentity = DirectoryIdentity {
    device: 66306,
    inode: 12345,
};
const CLIENT_ROW: &str = r#"["client","host","work",1]"#;
const SAVED_ROW: &str = r#"["saved","host"]"#;
const SIZES: [(usize, usize); 9] = [
    (120, 40),
    (80, 24),
    (60, 20),
    (40, 12),
    (20, 8),
    (1, 1),
    (0, 8),
    (20, 0),
    (120, 40),
];

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: Some("00000000-0000-0000-0000-000000000001".into()),
    }
}

fn key(text: &str) -> KeyWithModifier {
    text.parse().unwrap()
}

fn modifiers(keys: &[KeyModifier]) -> Modifiers {
    keys.iter().copied().collect()
}

fn switch(input_mode: InputMode) -> KeyAction {
    KeyAction::SwitchToMode { input_mode }
}

/// The leader bindings that the generated preset really gives a client.
fn keymap(preset: Preset, primary: &[KeyModifier], secondary: &[KeyModifier]) -> ModeInfo {
    let slots = generated_slots(preset, &modifiers(primary), &modifiers(secondary));
    let mut info = ModeInfo {
        mode: slots.base,
        base_mode: Some(slots.base),
        session_name: Some("work".into()),
        ..ModeInfo::default()
    };
    for field in [ModifierField::Primary, ModifierField::Secondary] {
        let family = Family::new(field, slots.base);
        for ((mode, key), action) in owned_slots(family, slots.family(field)) {
            bind(&mut info, mode, key, Some(vec![action]));
        }
    }
    info
}

fn bind(
    info: &mut ModeInfo,
    mode: InputMode,
    key: KeyWithModifier,
    actions: Option<Vec<KeyAction>>,
) {
    if !info.keybinds.iter().any(|(found, _)| *found == mode) {
        info.keybinds.push((mode, vec![]));
    }
    for (found, bindings) in &mut info.keybinds {
        if *found == mode {
            bindings.retain(|(bound, _)| *bound != key);
            bindings.extend(actions.clone().map(|actions| (key.clone(), actions)));
        }
    }
}

fn bound(info: &ModeInfo, mode: InputMode, chord: &str) -> Option<Vec<KeyAction>> {
    info.keybinds
        .iter()
        .filter(|(found, _)| *found == mode)
        .flat_map(|(_, bindings)| bindings)
        .find(|(bound, _)| *bound == key(chord))
        .map(|(_, actions)| actions.clone())
}

/// Draw the components of a frame. Nothing may leave the pane or cover something else.
fn screen(frame: &str, rows: usize, columns: usize, overlap: bool) -> Vec<String> {
    let mut grid = vec![vec![' '; columns]; rows];
    let mut used = vec![vec![false; columns]; rows];
    if rows == 0 || columns == 0 {
        assert!(frame.is_empty(), "{frame:?}");
        return vec![];
    }
    for component in frame.split("\x1bPy").skip(1) {
        let component = component.split("\x1b\\").next().unwrap();
        let mut parts = component.split(';');
        let kind = parts.next().unwrap();
        let place: Vec<_> = parts.next().unwrap().split('/').collect();
        let number = |index: usize| place[index].parse::<usize>().ok();
        let (x, y) = (number(0).unwrap(), number(1).unwrap());
        for (row, item) in parts.enumerate() {
            let indent = item.chars().take_while(|c| *c == '|').count();
            let bytes = item.rsplit('$').next().unwrap();
            let text: Vec<u8> = bytes
                .trim_start_matches(|c: char| !c.is_ascii_digit())
                .split(',')
                .filter_map(|byte| byte.parse().ok())
                .collect();
            let text = String::from_utf8(text).unwrap();
            let text = match kind {
                "nested_list" => format!("{} > {text}", "  ".repeat(indent)),
                "ribbon" => format!(" {text} "),
                _ => text,
            };
            let width = number(2).unwrap_or(yinz_plugin_sdk::ui::text::width(&text));
            assert!(
                x + width <= columns && y + row < rows,
                "{kind} {text:?} at {x},{y} takes {width} in {columns}x{rows}"
            );
            for (column, used) in used[y + row][x..x + width].iter_mut().enumerate() {
                assert!(
                    overlap || !*used,
                    "{text:?} covers {},{} in {columns}x{rows}",
                    x + column,
                    y + row
                );
                *used = true;
                grid[y + row][x + column] = ' ';
            }
            let mut column = x;
            for character in text.chars() {
                let width = yinz_plugin_sdk::ui::text::width(&character.to_string());
                if column + width > columns {
                    break;
                }
                grid[y + row][column] = character;
                for cell in grid[y + row]
                    .iter_mut()
                    .take(column + width)
                    .skip(column + 1)
                {
                    *cell = '\0';
                }
                column += width;
            }
        }
    }
    grid.into_iter()
        .map(|row| row.into_iter().filter(|c| *c != '\0').collect())
        .collect()
}

struct Pane {
    test: Harness<Configuration>,
    info: ModeInfo,
    cwd: String,
    host: &'static str,
    /// The SDK tasks started so far.
    tasks: u64,
}

impl Pane {
    fn open(setup: bool, host: &'static str, cwd: &str) -> Self {
        let mut pane = Self {
            test: Harness::start(Configuration::default(), parent()).unwrap(),
            info: ModeInfo::default(),
            cwd: cwd.into(),
            host,
            tasks: 0,
        };
        pane.unit(Command::Subscribe(
            [
                EventType::Key,
                EventType::FailedToWriteConfigToDisk,
                EventType::ModeUpdate,
            ]
            .into(),
        ));
        pane.ids();
        pane.title(if setup {
            "First Run Setup Wizard (Step 1/3)"
        } else {
            "Configuration"
        });
        let configuration = [("is_setup_wizard".into(), setup.to_string())].into();
        pane.test.load(actor(), configuration, false).unwrap();
        pane.test.verify().unwrap();
        pane
    }

    /// An ordinary editor that remembers nothing.
    fn edit(info: ModeInfo) -> Self {
        let mut pane = Self::open(false, "", "/work");
        pane.mode(info);
        pane
    }

    /// The project step of a first run.
    fn project(cwd: &str) -> Self {
        let mut pane = Self::open(true, "", cwd);
        pane.enter_project(Preset::Default);
        pane
    }

    fn enter_project(&mut self, preset: Preset) {
        self.expect_preset(preset, true);
        self.unit(Command::Subscribe(
            [EventType::Mouse, EventType::PastedText].into(),
        ));
        self.ids();
        self.unit(Command::Subscribe(
            [
                EventType::BeforeClose,
                EventType::FailedToChangeHostFolder,
                EventType::HostFolderChanged,
            ]
            .into(),
        ));
        self.title("First Run Setup Wizard (Step 2/3)");
        self.press("Enter");
    }

    fn expect(&mut self, command: Command, reply: TypedReply) {
        self.test.expect(command, reply).unwrap();
    }

    fn unit(&mut self, command: Command) {
        self.expect(command, TypedReply::Unit(()));
    }

    fn refuse(&mut self, command: Command, message: &str) {
        self.test.expect_refused(command, message).unwrap();
    }

    fn title(&mut self, title: &str) {
        let id = PluginId::new(parent().plugin.id);
        self.unit(Command::RenamePluginPane(id, title.into()));
    }

    fn ids(&mut self) {
        self.test.expect_raw(
            json!("GetPluginIds"),
            Ok(json!({
                "plugin_id": 1, "yinz_pid": 5, "initial_cwd": self.cwd,
                "client_id": 1, "hostname": "test", "host_id": self.host,
            })),
        );
    }

    fn expect_preset(&mut self, preset: Preset, save: bool) {
        let source = generate(
            preset,
            &[KeyModifier::Ctrl].into(),
            &[KeyModifier::Alt].into(),
        );
        self.unit(Command::Reconfigure(source, save));
        self.unit(Command::SwitchToMode(match preset {
            Preset::Default => InputMode::Normal,
            Preset::UnlockFirst => InputMode::Locked,
        }));
    }

    /// Deliver an event that sends exactly the scripted commands. Returns whether it redraws.
    fn deliver(&mut self, event: Event) -> bool {
        let done = self.test.update(actor(), event).unwrap();
        self.test.verify().unwrap();
        done.render_requested
    }

    fn press(&mut self, chord: &str) -> bool {
        self.deliver(Event::Key(key(chord)))
    }

    fn presses(&mut self, chords: &[&str]) {
        for chord in chords {
            self.press(chord);
        }
    }

    fn mode(&mut self, info: ModeInfo) {
        self.info = info.clone();
        self.deliver(Event::ModeUpdate(info));
    }

    fn paste(&mut self, text: &str) {
        self.deliver(Event::PastedText(text.into()));
    }

    fn form(&self) -> &ProjectForm {
        self.test.plugin().project.as_ref().unwrap()
    }

    fn frame(&mut self, rows: usize, columns: usize) -> String {
        if let Some(project) = &self.test.plugin().project {
            let view = project.wizard.view();
            if view.project.is_some() && project.launch.is_none() {
                self.title("First Run Setup Wizard (Step 3/3)");
            }
            // Any event makes the form follow the wizard, so its frame is known in advance.
            self.deliver(Event::InputReceived);
            let project = self.form();
            let buffer = ProjectForm {
                wizard: Wizard(project.wizard.0.clone()),
                existing: project.existing.clone(),
                create: project.create.clone(),
                launch: project.launch.clone(),
                notice: project.notice,
            }
            .frame(&view, rows, columns);
            if let Some(position) = buffer.cursor {
                self.unit(Command::ShowCursor(position));
            }
        }
        let done = self.test.render(actor(), rows, columns).unwrap();
        self.test.verify().unwrap();
        match done.value {
            Ok(Reply::Frame(frame)) => frame,
            value => panic!("no frame: {value:?}"),
        }
    }

    fn rows(&mut self, rows: usize, columns: usize) -> Vec<String> {
        let frame = self.frame(rows, columns);
        screen(&frame, rows, columns, false)
    }

    /// The text on screen, with line breaks and layout reduced to single spaces.
    fn text_at(&mut self, rows: usize, columns: usize) -> String {
        let rows = self.rows(rows, columns);
        rows.join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn text(&mut self) -> String {
        self.text_at(30, 100)
    }

    #[track_caller]
    fn shows(&mut self, text: &str) {
        let shown = self.text();
        assert!(shown.contains(text), "{text:?} in {shown}");
    }

    #[track_caller]
    fn hides(&mut self, text: &str) {
        let shown = self.text();
        assert!(!shown.contains(text), "{text:?} in {shown}");
    }

    fn close(&mut self, chord: &str) {
        self.unit(Command::CloseSelf);
        self.press(chord);
    }

    /// Press a key that applies the draft, and answer the request.
    fn apply(&mut self, chord: &str, outcome: RebindOutcome) -> BindingEdits {
        let edits = self.expect_rebind(chord == "Ctrl a", Ok(outcome));
        self.press(chord);
        edits
    }

    fn expect_rebind(&mut self, save: bool, outcome: Result<RebindOutcome, &str>) -> BindingEdits {
        let leaders = &self.test.plugin().leaders;
        let edits = leaders.plan_live().unwrap().edits;
        let command = Command::RebindKeysGuarded {
            keys_to_rebind: edits.keys_to_rebind.clone(),
            keys_to_unbind: edits.keys_to_unbind.clone(),
            write_config_to_disk: save,
            expected: Box::new(leaders.expected().unwrap()),
        };
        match outcome {
            Ok(outcome) => self.expect(command, TypedReply::Rebind(outcome)),
            Err(error) => self.refuse(command, error),
        }
        edits
    }

    /// What the server does for an accepted request: change the bindings and say so.
    fn went_live(&mut self, edits: &BindingEdits) {
        let mut info = self.info.clone();
        for (mode, key) in &edits.keys_to_unbind {
            bind(&mut info, *mode, key.clone(), None);
        }
        for (mode, key, actions) in &edits.keys_to_rebind {
            bind(&mut info, *mode, key.clone(), Some(actions.clone()));
        }
        self.mode(info);
    }

    fn expect_define(&mut self) {
        self.expect(
            Command::DataDefineEntity {
                namespace: None,
                def: entity(),
                allow_destructive: false,
            },
            schema_reply(),
        );
    }

    fn expect_row(&mut self, uid: &str, row: Option<(i64, &Record)>) {
        self.expect(
            Command::DataFetch {
                request: FetchRequest::entity(ENTITY)
                    .filter(Pred::eq("uid", uid))
                    .select(["rev", "record"]),
            },
            TypedReply::DataFetch(DataRows {
                columns: vec!["rev".into(), "record".into()],
                rows: row
                    .into_iter()
                    .map(|(rev, record)| {
                        vec![
                            DataValue::Int(rev),
                            DataValue::Text(serde_json::to_string(record).unwrap()),
                        ]
                    })
                    .collect(),
                ..DataRows::default()
            }),
        );
    }

    fn put_row(uid: &str, record: &Record, rev: i64) -> Command {
        let row = Mutation::put(ENTITY)
            .uid(uid)
            .set("host_id", "host")
            .set("record", serde_json::to_string(record).unwrap())
            .expect_rev(DataRevision::new(rev));
        let row = if uid == SAVED_ROW {
            row.set("kind", "saved")
        } else {
            row.set("kind", "client")
                .set("yinz_session_name", "work")
                .set("client_id", 1i64)
        };
        Command::DataApply {
            namespace: None,
            mutations: vec![row.build()],
        }
    }

    fn expect_put(&mut self, uid: &str, record: &Record, rev: i64) {
        self.expect(Self::put_row(uid, record, rev), written(1));
    }

    /// An editor that remembers, opened on a keymap with these rows in the store.
    fn remembering(info: ModeInfo, client: Option<&Record>, saved: Option<&Record>) -> Self {
        let mut pane = Self::open(false, "host", "/work");
        pane.expect_define();
        pane.expect_row(CLIENT_ROW, client.map(|record| (5, record)));
        pane.expect_row(SAVED_ROW, saved.map(|record| (7, record)));
        pane.mode(info);
        pane
    }

    fn record(&self) -> Record {
        self.test.plugin().leaders.record().unwrap()
    }

    /// The record that a successful apply of the current draft leaves.
    fn planned(&self) -> Record {
        let plan = self.test.plugin().leaders.plan_live().unwrap();
        Record {
            ownership: plan.ownership.unwrap(),
            witness: plan.witness,
        }
    }

    // Project setup.

    fn focus_submit(&mut self) {
        while self.focused() != "open" {
            self.press("Tab");
        }
    }

    fn focused(&self) -> String {
        let project = self.form();
        let dialog = match (&project.launch, project.wizard.view().mode) {
            (Some(launch), _) => launch,
            (None, Mode::Existing) => &project.existing,
            (None, Mode::Create) => &project.create,
        };
        dialog.form().focused_id().unwrap().to_owned()
    }

    /// Submit a folder whose local file system is not ready yet.
    fn submit_before_mount(&mut self) {
        self.focus_submit();
        self.unit(Command::ChangeHostFolder("/".into()));
        self.press("Enter");
        self.shows("Preparing local folders");
    }

    fn expect_probe(&mut self, path: &str, first: bool) {
        self.tasks += 1;
        if first {
            self.unit(Command::Subscribe([EventType::RunCommandResult].into()));
        }
        self.test
            .expect_run_command(probe(path.into()), self.tasks)
            .unwrap();
    }

    fn mounted(&mut self, path: &str) {
        self.expect_probe(path, true);
        self.deliver(Event::HostFolderChanged("/".into()));
        self.shows("Checking project folder");
    }

    /// Answer the running folder check, after scripting what follows it.
    fn checked(&mut self, code: i32, root: &str) {
        self.unit(Command::Unsubscribe([EventType::RunCommandResult].into()));
        let context = self.last_run();
        let output = format!("{root}\n{} {}\n", PARENT.device, PARENT.inode);
        self.deliver(Event::RunCommandResult(
            Some(code),
            output.into_bytes(),
            vec![],
            context,
        ));
    }

    fn last_run(&self) -> BTreeMap<String, String> {
        self.test
            .commands()
            .iter()
            .rev()
            .find_map(|recorded| match &recorded.decoded {
                Some(Command::RunCommand(_, _, _, context, ..)) => Some(context.clone()),
                _ => None,
            })
            .unwrap()
    }

    fn expect_define_projects(&mut self) {
        self.expect(
            Command::DataDefineEntity {
                namespace: Some(store::SHARED.into()),
                def: store::project_def(),
                allow_destructive: false,
            },
            schema_reply(),
        );
    }

    /// Script a registry that has `existing`, for a folder checked with this entered name.
    fn expect_registry(&mut self, entered: &str, root: &str, existing: &[(&str, &str)]) {
        self.expect_define_projects();
        let request = store::project_list_request().in_namespace(store::SHARED);
        let request = if entered.is_empty() {
            request.select(["id", "rev", "name", "root"])
        } else {
            request.filter(Pred::eq("name", entered).or(Pred::eq("root", root)))
        };
        let rows = existing
            .iter()
            .enumerate()
            .map(|(index, (name, root))| {
                vec![
                    DataValue::Int(index as i64 + 1),
                    DataValue::Int(4),
                    DataValue::Text((*name).into()),
                    DataValue::Text((*root).into()),
                ]
            })
            .collect();
        self.expect(
            Command::DataFetch { request },
            TypedReply::DataFetch(DataRows {
                columns: ["id", "rev", "name", "root"].map(str::to_owned).into(),
                rows,
                ..DataRows::default()
            }),
        );
    }

    /// The batch that registers a new project in an empty registry, guarded against changes.
    fn registration(entered: &str, name: &str, root: &str) -> Command {
        let assert = |filter| Mutation::AssertRows {
            entity: "project".into(),
            filter,
            rows: vec![],
        };
        let mut mutations = if entered.is_empty() {
            vec![assert(Pred::not_null("root"))]
        } else {
            let empty = DataRows {
                columns: ["id", "rev", "name", "root"].map(str::to_owned).into(),
                ..DataRows::default()
            };
            vec![
                projects::assert_projects(&empty, "name", &[entered]).unwrap(),
                projects::assert_projects(&empty, "root", &[root]).unwrap(),
            ]
        };
        let mut put = projects::to_mutation(&projects::validate(name, root).unwrap());
        if let Mutation::Put { expect_rev, .. } = &mut put {
            *expect_rev = Some(REV_ABSENT);
        }
        mutations.push(put);
        Command::DataApply {
            namespace: Some(store::SHARED.into()),
            mutations,
        }
    }

    fn expect_providers(&mut self) {
        self.expect(
            Command::GetAgentProviders,
            TypedReply::AgentProviders(vec![]),
        );
    }

    /// Register `root` as a new project and reach the launch choices.
    fn register(&mut self, entered: &str, name: &str, root: &str) {
        self.expect_registry(entered, root, &[]);
        self.expect(Self::registration(entered, name, root), written(1));
        self.expect_providers();
        self.checked(0, root);
        self.shows("Start working");
    }

    fn picker(&mut self, root: &str) -> String {
        self.tasks += 1;
        let id = format!("yinz.sdk:1:{}", self.tasks);
        self.unit(Command::Subscribe([EventType::PickResult].into()));
        self.expect(
            Command::Pick(PickCommand::Start {
                request_id: id.clone(),
                options: PickOptions {
                    kind: PickKind::Directory,
                    roots: Some(vec![root.into()]),
                    extensions: None,
                    hidden: None,
                    timeout_ms: None,
                },
            }),
            TypedReply::Pick(None),
        );
        self.press("Ctrl f");
        id
    }

    fn picked(&mut self, id: &str, path: Option<&str>) {
        self.unit(Command::Unsubscribe([EventType::PickResult].into()));
        self.deliver(pick_result(id, path));
    }

    fn choose_new_project(&mut self, folder: &str) {
        self.presses(&["Shift Tab", "Enter", "Down", "Enter"]);
        self.shows("Parent directory");
        self.press("Tab");
        if !folder.is_empty() {
            self.paste(folder);
        }
    }

    fn expect_agent(&mut self, request: &AgentRequest, subscribe: bool) {
        if subscribe {
            self.unit(Command::Subscribe([EventType::CustomMessage].into()));
        }
        if matches!(request, AgentRequest::CreateProject { .. }) {
            self.expect_define_projects();
        }
        let id = self.form().wizard.next_request();
        self.unit(Command::AgentControl {
            id,
            request: serde_json::to_string(request).unwrap(),
        });
    }

    fn agent_reply(&mut self, response: Json) {
        let id = self
            .test
            .commands()
            .iter()
            .rev()
            .find_map(|recorded| match &recorded.decoded {
                Some(Command::AgentControl { id, .. }) => Some(id.clone()),
                _ => None,
            })
            .unwrap();
        self.deliver(Event::CustomMessage(
            "agent-response".into(),
            json!({"id": id, "response": response}).to_string(),
        ));
    }

    fn expect_shell(&mut self, root: &str, reply: Result<Option<u32>, &str>) {
        let command = Command::OpenTerminalNearPlugin(FileToOpen::new(format!("/host{root}")));
        match reply {
            Ok(pane) => self.expect(
                command,
                TypedReply::Launch(LaunchReply::NullableTerminal(pane.map(TerminalId::new))),
            ),
            Err(error) => self.refuse(command, error),
        }
    }

    fn expect_close_and_focus(&mut self, pane: u32) {
        self.unit(Command::CloseSelf);
        self.unit(Command::FocusTerminalPane(
            TerminalId::new(pane),
            false,
            false,
        ));
    }

    /// Every layout stays inside the pane without covering itself.
    fn sizes(&mut self) {
        for (columns, rows) in SIZES {
            self.rows(rows, columns);
        }
    }
}

fn schema_reply() -> TypedReply {
    TypedReply::DataSchema(DataSchemaInfo {
        namespace: "configuration".into(),
        entity: ENTITY.into(),
        version: 1,
        created: false,
        attrs_added: vec![],
        indexes_created: vec![],
        full_text_rebuilt: false,
    })
}

fn written(rows: usize) -> TypedReply {
    TypedReply::DataApply(ApplyReport {
        rows_written: rows as _,
        rows_deleted: 0,
        ids: vec![DataRowId::new(1)],
        per_mutation: vec![1],
    })
}

fn pick_result(id: &str, path: Option<&str>) -> Event {
    Event::PickResult(PickResult {
        request_id: id.into(),
        result: Ok(path.map(str::to_owned)),
    })
}

fn create_request(name: &str, destination: &str) -> AgentRequest {
    AgentRequest::CreateProject {
        name: name.into(),
        destination: destination.into(),
        parent: Some(PARENT),
    }
}

fn spawn_request(kind: &str, project: &str, root: &str) -> AgentRequest {
    AgentRequest::Spawn {
        placement: Default::default(),
        spec: AgentSpawnSpec {
            kind: Some(kind.into()),
            allow_outside_worktree: Some(true),
            ..Default::default()
        },
        cwd: Some(root.into()),
        project: Some(project.into()),
        remote_host: None,
    }
}

fn stock() -> ModeInfo {
    keymap(Preset::Default, &[KeyModifier::Ctrl], &[KeyModifier::Alt])
}

fn unlock_first() -> ModeInfo {
    keymap(
        Preset::UnlockFirst,
        &[KeyModifier::Ctrl],
        &[KeyModifier::Alt],
    )
}

fn kitty(mut info: ModeInfo) -> ModeInfo {
    info.capabilities = PluginCapabilities {
        kitty_keyboard: Some(true),
        ..info.capabilities
    };
    info
}

#[test]
fn configuration_load_and_wizard_preserve_pane_setup_contract() {
    Pane::open(false, "", "/work");
    let mut setup = Pane::open(true, "", "/work");
    setup.shows("How would you like to interact with Yinz?");
    setup.hides("<TAB>");
    assert!(!setup.press("Tab"));
    setup.mode(stock());
    assert_eq!(setup.test.plugin().preset, Some(Preset::Default));
    setup.press("Down");
    setup.enter_project(Preset::UnlockFirst);
    setup.shows("Choose your first project");
    for rows in [0, 1, 5, 15, 30] {
        for columns in [0, 1, 20, 35, 100] {
            setup.rows(rows, columns);
        }
    }
}

#[test]
fn configuration_project_picker_preserves_input_on_cancel_and_opens_selected_directory() {
    let mut pane = Pane::project("/work/repo");
    pane.shows("Ctrl-f");
    let id = pane.picker("/work/repo");
    pane.picked(&id, None);
    pane.shows("/work/repo");
    let id = pane.picker("/work/repo");
    // A stale reply cannot overwrite the current request, and a key was meant for the picker.
    pane.deliver(pick_result("stale", Some("/wrong")));
    pane.presses(&["x", "Esc"]);
    pane.picked(&id, Some("/chosen folder"));
    pane.hides("/wrong");
    pane.submit_before_mount();
    pane.mounted("/chosen folder");
    pane.register("", "chosen folder", "/chosen folder");
    pane.presses(&["Tab", "Tab"]);
    pane.expect_shell("/chosen folder", Ok(Some(7)));
    pane.expect_close_and_focus(7);
    pane.press("Enter");
}

#[test]
fn configuration_project_browse_and_submission_use_the_initial_working_directory() {
    let mut pane = Pane::project("/work");
    // Replace the initial absolute path with a relative one through real form events.
    pane.presses(&["Enter", "Ctrl u"]);
    pane.paste("repo");
    let id = pane.picker("/work/repo");
    pane.picked(&id, None);
    pane.submit_before_mount();
    // The wizard resolves the path itself, so the probe gets one absolute argument.
    pane.mounted("/work/repo");
}

#[test]
fn configuration_project_validation_and_write_failures_leave_wizard_open() {
    let mut pane = Pane::project("/work/repo");
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    pane.checked(1, "");
    pane.shows("Could not open that folder");
    pane.expect_probe("/work/repo", true);
    pane.press("Enter");
    pane.expect_registry("", "/work/repo", &[]);
    pane.refuse(
        Pane::registration("", "repo", "/work/repo"),
        "data conflict: project changed",
    );
    pane.checked(0, "/work/repo");
    pane.shows("data conflict");
    pane.shows("Choose your first project");
}

#[test]
fn configuration_project_skip_cancels_picker_without_registering_a_project() {
    let mut pane = Pane::project("/work/repo");
    let id = pane.picker("/work/repo");
    pane.expect(
        Command::Pick(PickCommand::Cancel {
            request_id: id.clone(),
            timeout: false,
        }),
        TypedReply::Pick(None),
    );
    pane.unit(Command::Unsubscribe([EventType::PickResult].into()));
    pane.deliver(Event::BeforeClose);
    pane.deliver(pick_result(&id, Some("/late")));
}

#[test]
fn configuration_project_probe_validates_directories_without_interpreting_path_text() {
    let mut pane = Pane::project("/work/repo");
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    let argv = pane
        .test
        .commands()
        .iter()
        .find_map(|recorded| match &recorded.decoded {
            Some(Command::RunCommand(argv, ..)) => Some(argv.clone()),
            _ => None,
        })
        .unwrap();
    let probe = |path: &Path| {
        process::Command::new(&argv[0])
            .args(&argv[1..argv.len() - 1])
            .arg(path)
            .output()
            .unwrap()
    };
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("repo 目录 'quoted' $(false) ");
    fs::create_dir(&folder).unwrap();
    let alias = temp.path().join("alias");
    symlink(&folder, &alias).unwrap();
    let output = probe(&alias);
    assert!(output.status.success(), "{output:?}");
    let metadata = fs::metadata(&folder).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "{}\n{} {}\n",
            folder.canonicalize().unwrap().display(),
            metadata.dev(),
            metadata.ino()
        )
    );
    let file = temp.path().join("file");
    fs::write(&file, "").unwrap();
    assert!(!probe(&file).status.success());
    assert!(!probe(&temp.path().join("missing")).status.success());
}

#[test]
fn configuration_project_name_collision_does_not_replace_an_existing_folder() {
    let mut pane = Pane::project("/work/repo");
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    pane.expect_registry("", "/work/repo", &[("repo", "/other/repo")]);
    pane.checked(0, "/work/repo");
    pane.shows("already registered at /other/repo");
    pane.shows("Choose your first project");
}

#[test]
fn configuration_project_submission_waits_for_host_folder_preparation() {
    let mut pane = Pane::project("/work/repo");
    // No folder is checked before the local file system is ready.
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    let context = pane.last_run();
    pane.unit(Command::CloseSelf);
    pane.unit(Command::Unsubscribe([EventType::RunCommandResult].into()));
    pane.press("Esc");
    pane.deliver(Event::RunCommandResult(
        Some(0),
        b"/work/repo\n1 2\n".to_vec(),
        vec![],
        context,
    ));
}

#[test]
fn modifiers_are_editable_dirty_state_survives_mode_updates_and_reset_discards_edits() {
    let mut pane = Pane::edit(stock());
    pane.shows("Primary: Ctrl Secondary: Alt");
    pane.presses(&["Down", "SPACE"]);
    pane.shows("Primary: <UNBOUND> Secondary: Alt");
    pane.presses(&["Right", "SPACE", "Down", "SPACE"]);
    pane.shows("Primary: <UNBOUND> Secondary: Ctrl");
    pane.mode(stock());
    pane.shows("Primary: <UNBOUND> Secondary: Ctrl");
    pane.press("Ctrl c");
    pane.shows("Primary: Ctrl Secondary: Alt");
}

#[test]
fn applying_leaders_rebinds_all_modes_preserves_escape_enter_and_unrelated_actions() {
    let mut info = kitty(stock());
    for (chord, action) in [
        ("Enter", switch(InputMode::Normal)),
        ("Esc", switch(InputMode::Normal)),
        ("Ctrl x", switch(InputMode::Normal)),
        ("Alt z", KeyAction::TogglePaneFrames),
    ] {
        bind(&mut info, InputMode::Pane, key(chord), Some(vec![action]));
    }
    let mut pane = Pane::edit(info);
    pane.presses(&["Down", "SPACE", "Down", "Down", "SPACE"]);
    pane.shows("Primary: Super Secondary: Alt");
    let edits = pane.apply("Enter", RebindOutcome::Applied);
    pane.shows("Configuration applied to current session.");
    for mode in [
        InputMode::Normal,
        InputMode::Pane,
        InputMode::Tab,
        InputMode::Resize,
        InputMode::Move,
        InputMode::Search,
        InputMode::Scroll,
        InputMode::Session,
        InputMode::Agent,
        InputMode::Select,
        InputMode::Notifications,
    ] {
        let agent = if mode == InputMode::Agent {
            InputMode::Normal
        } else {
            InputMode::Agent
        };
        let quit = (mode, key("Super q"), vec![KeyAction::Quit]);
        // No preset binds Quit in Select mode, so there is nothing to move.
        assert_eq!(
            edits.keys_to_rebind.contains(&quit),
            mode != InputMode::Select,
            "{mode:?}"
        );
        let agent = (mode, key("Super e"), vec![switch(agent)]);
        assert!(edits.keys_to_rebind.contains(&agent), "{mode:?}");
    }
    let unlock = (
        InputMode::Locked,
        key("Super g"),
        vec![switch(InputMode::Normal)],
    );
    assert!(edits.keys_to_rebind.contains(&unlock));
    pane.went_live(&edits);
    for chord in ["Enter", "Esc", "Ctrl x", "Alt z"] {
        assert!(
            bound(&pane.info, InputMode::Pane, chord).is_some(),
            "{chord}"
        );
    }
    assert_eq!(bound(&pane.info, InputMode::Pane, "Ctrl q"), None);
}

#[test]
fn a_legacy_keyboard_cannot_apply_or_save_super_as_the_only_locked_exit() {
    for action in ["Enter", "Ctrl a"] {
        let mut pane = Pane::edit(stock());
        pane.presses(&["Down", "SPACE", "Down", "Down", "SPACE"]);
        pane.shows("Primary: Super Secondary: Alt");
        let before = pane.test.commands().len();
        pane.press(action);
        pane.shows("Nothing changed. No key that your keyboard can send would leave Locked mode");
        assert_eq!(pane.test.commands().len(), before);
    }
}

#[test]
fn saving_leaders_names_the_managed_file() {
    let mut pane = Pane::edit(stock());
    pane.presses(&["Down", "Down", "SPACE"]);
    pane.apply("Ctrl a", RebindOutcome::Saved);
    pane.shows("Applied and saved to config.d/yinz-managed.kdl.");
    pane.hides("Configuration applied to current session.");
}

#[test]
fn locked_preset_captures_unlock_key_and_updates_all_modes_without_changing_primary_actions() {
    // Every suggested key reaches a legacy terminal, so its capture never needs a capability.
    for chord in SUGGESTED_UNLOCK_KEYS {
        let start = if chord == "Ctrl g" {
            KeyModifier::Alt
        } else {
            KeyModifier::Ctrl
        };
        let info = keymap(Preset::UnlockFirst, &[start], &[KeyModifier::Alt]);
        let mut pane = Pane::edit(info.clone());
        pane.shows("Non-Colliding preset");
        pane.presses(&["Down", "SPACE"]);
        pane.shows("[Enter new key]");
        for suggestion in SUGGESTED_UNLOCK_KEYS {
            pane.shows(&format!("\"{suggestion}\""));
        }
        pane.press(chord);
        pane.shows("apply/save");
        pane.shows(&format!("Unlock Toggle: {}", key(chord)));
        pane.mode(info);
        pane.shows(&format!("Unlock Toggle: {}", key(chord)));
        let expected = pane.test.plugin().leaders.expected().unwrap();
        assert_eq!(expected.kitty_keyboard, None);
        let edits = pane.apply("Enter", RebindOutcome::Applied);
        assert_eq!(edits.keys_to_rebind.len(), 15, "{chord}");
        for (mode, bound, actions) in &edits.keys_to_rebind {
            assert_eq!(*bound, key(chord));
            let target = if *mode == InputMode::Locked {
                InputMode::Normal
            } else {
                InputMode::Locked
            };
            assert_eq!(*actions, [switch(target)], "{chord} {mode:?}");
        }
        pane.went_live(&edits);
        pane.shows(&format!("Unlock Toggle: {}", key(chord)));
    }
}

#[test]
fn moving_the_default_primary_to_ctrl_alt_works_on_a_legacy_keyboard() {
    let mut pane = Pane::edit(stock());
    pane.presses(&["Down", "Down", "SPACE"]);
    let edits = pane.apply("Enter", RebindOutcome::Applied);
    pane.went_live(&edits);
    pane.press("Esc");
    pane.shows("Primary: Ctrl-Alt");
    assert_eq!(
        bound(&pane.info, InputMode::Locked, "Ctrl Alt g"),
        Some(vec![switch(InputMode::Normal)])
    );
    // Super cannot leave Locked mode from this keyboard.
    pane.presses(&["Down", "SPACE", "Down", "SPACE", "Down", "SPACE"]);
    pane.press("Enter");
    pane.shows("Nothing changed. No key that your keyboard can send would leave Locked mode");
}

#[test]
fn unlock_capture_ends_when_a_second_toggle_requires_confirmation() {
    use InputMode::{Locked, Normal};

    let mut info = unlock_first();
    let mut pane = Pane::edit(info.clone());
    pane.presses(&["Down", "SPACE"]);
    pane.shows("[Enter new key]");

    for (mode, target) in [(Locked, Normal), (Normal, Locked)] {
        bind(&mut info, mode, key("F12"), Some(vec![switch(target)]));
    }
    pane.mode(info);
    pane.shows("<SPACE> - review");
    pane.press("SPACE");
    pane.shows("Confirm the unlock toggle");
    assert!(!pane.test.plugin().leaders.is_dirty());
}

#[test]
fn unlock_navigation_and_capture_escape_return_without_closing() {
    let mut pane = Pane::edit(unlock_first());
    let focus = |pane: &Pane| pane.test.plugin().focus;
    pane.press("Left");
    assert_eq!(focus(&pane), Some(ModifierField::Primary));
    pane.press("Right");
    assert_eq!(focus(&pane), Some(ModifierField::Secondary));
    pane.presses(&["Down", "Down", "Down"]);
    assert_eq!(focus(&pane), Some(ModifierField::Secondary));
    pane.press("Down");
    assert_eq!(focus(&pane), Some(ModifierField::Primary));
    pane.press("SPACE");
    // Enter always leaves a mode, so capture goes on.
    pane.press("Enter");
    pane.shows("[Enter new key]");
    let capture = pane.text_at(30, 120);
    assert!(capture.contains("Next key replaces the unlock toggle"));
    assert!(capture.contains("<ESC> - cancel"));
    for shortcut in ["<Ctrl a>", "<Ctrl c>", "<ENTER>", "<SPACE>"] {
        assert!(!capture.contains(shortcut), "{capture}");
    }
    pane.press("Esc");
    pane.hides("[Enter new key]");
    pane.shows("apply/save");
    pane.close("Esc");
}

#[test]
fn preset_navigation_applies_session_or_saved_config_in_order_and_consumes_notifications() {
    let mut pane = Pane::open(false, "", "/work");
    pane.press("Tab");
    pane.shows("Override keybindings");
    assert!(!pane.press("Ctrl a"));
    pane.press("Enter");
    pane.expect_preset(Preset::Default, false);
    pane.press("Enter");
    pane.shows("Configuration applied to current session.");
    pane.press("Esc");
    pane.hides("Configuration applied");
    pane.presses(&["Down", "Down"]);
    pane.expect_preset(Preset::UnlockFirst, true);
    pane.press("Ctrl a");
    pane.shows("Applied and saved to config.d/yinz-managed.kdl.");
    pane.press("Esc");
    pane.close("Esc");
    assert!(!pane.press("Down"), "a closed pane does nothing");
}

fn write_failure_event() -> Event {
    Event::FailedToWriteConfigToDisk {
        file_path: Some("/config.kdl".into()),
        reason: Some("read-only filesystem".into()),
    }
}

#[test]
fn write_failures_have_priority_and_first_key_only_dismisses_them() {
    let mut pane = Pane::edit(stock());
    pane.deliver(write_failure_event());
    pane.shows("Failed to write configuration file: /config.kdl read-only filesystem");
    pane.press("Enter");
    pane.hides("Failed to write");

    // A failed preset save leaves no text that says it was saved.
    pane.presses(&["Tab", "Down"]);
    pane.expect_preset(Preset::Default, true);
    pane.press("Ctrl a");
    pane.shows("Applied and saved");
    pane.deliver(write_failure_event());
    pane.hides("Applied and saved");
    pane.press("Enter");
    pane.hides("Applied and saved");
    pane.hides("Failed to write");
}

#[test]
fn a_rebinding_is_described_by_its_own_reply() {
    let failed = || RebindOutcome::AppliedNotSaved {
        file_path: Some("/config.kdl".into()),
        reason: "read-only filesystem".into(),
    };
    let mut pane = Pane::edit(stock());
    pane.presses(&["Down", "Down", "SPACE"]);
    let edits = pane.apply("Ctrl a", failed());
    let text = "Applied to this session, but not saved. \
                Failed to write configuration file: /config.kdl read-only filesystem";
    pane.shows(text);
    // The server broadcasts the same failure. It is shown once, and any other one as usual.
    assert!(!pane.deliver(write_failure_event()));
    pane.press("Esc");
    pane.hides("Failed to write");
    pane.shows("Primary: Ctrl-Alt");
    pane.deliver(write_failure_event());
    pane.shows("Failed to write");
    pane.press("Esc");
    pane.went_live(&edits);

    // A conflict changes nothing and keeps the draft.
    pane.presses(&["Down", "Down", "SPACE"]);
    pane.apply(
        "Enter",
        RebindOutcome::Conflict {
            reason: "the mode changed".into(),
        },
    );
    pane.shows("Nothing changed: the mode changed");
    pane.press("Esc");
    pane.shows("Primary: Ctrl Secondary");
    for (error, text) in [
        (
            "'RebindKeysGuarded' requires 'Reconfigure'",
            "Nothing changed: ",
        ),
        ("timed out", "The change may have been applied: "),
    ] {
        pane.expect_rebind(false, Err(error));
        pane.press("Enter");
        pane.shows(text);
        pane.press("Esc");
        pane.shows("Primary: Ctrl Secondary");
    }
}

/// The editor's default floating pane in an 80x24 terminal.
const SMALL: (usize, usize) = (9, 38);

#[test]
fn a_failed_save_says_first_that_the_change_is_live_in_a_small_pane() {
    let folder = "/home/christopher/.local/share/dotfiles/yinz/config.d";
    let mut pane = Pane::edit(stock());
    pane.presses(&["Down", "Down", "SPACE"]);
    pane.apply(
        "Ctrl a",
        RebindOutcome::AppliedNotSaved {
            file_path: Some(format!("{folder}/yinz-managed.kdl").into()),
            reason: format!(
                "Cannot use managed configuration lock {folder}/.yinz-managed.kdl.lock: \
                 Permission denied (os error 13). \
                 Restore a usable regular lock file at that path, then retry."
            ),
        },
    );
    // The message covers the editor.
    let frame = pane.frame(SMALL.0, SMALL.1);
    let shown = screen(&frame, SMALL.0, SMALL.1, true)
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        shown.starts_with(
            "Applied to this session, but not saved. Failed to write configuration file: /home/"
        ),
        "{shown}"
    );
    // The rest does not fit, and says so.
    assert!(shown.ends_with('…'), "{shown}");
}

#[test]
fn warnings_and_all_screen_sizes_render_without_invalid_styles_or_offscreen_coordinates() {
    let mut pane = Pane::edit(stock());
    pane.presses(&["Down", "Down", "Down", "SPACE"]);
    pane.shows("requires supporting terminal");
    pane.press("Ctrl c");
    pane.presses(&["Down", "SPACE", "Right", "Down", "SPACE"]);
    pane.shows("no leaders defined");
    for info in [stock(), unlock_first()] {
        for setup in [false, true] {
            let mut pane = Pane::open(setup, "", "/work");
            for update in [None, Some(info.clone())] {
                if let Some(info) = update {
                    pane.mode(info);
                }
                for _ in 0..2 {
                    pane.press("Tab");
                    for rows in [0, 1, 5, 15, 30] {
                        for columns in [0, 1, 20, 35, 62, 100] {
                            // A short pane draws its title over the menu.
                            let frame = pane.frame(rows, columns);
                            screen(&frame, rows, columns, true);
                        }
                    }
                }
            }
        }
    }
    // The key examples stay out of the right column.
    let mut pane = Pane::edit(unlock_first());
    pane.presses(&["Down", "SPACE"]);
    for columns in [35, 40, 61, 62, 100] {
        let text = pane.rows(18, columns).join(" ");
        for shown in ["\"Ctrl SPACE\"", "> Super", "ESC>"] {
            assert!(text.contains(shown), "{shown} in {columns}: {text}");
        }
    }
    // A message outlives the help when there is room for only one of them.
    let mut pane = Pane::edit(stock());
    pane.deliver(write_failure_event());
    for (rows, columns) in [(30, 100), (12, 80), (5, 40), (6, 20)] {
        let frame = pane.frame(rows, columns);
        let text = screen(&frame, rows, columns, true).join(" ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains("read-only filesystem"),
            "{columns}x{rows}: {text}"
        );
    }
}

#[test]
fn setup_presets_wrap_scroll_and_preserve_selection_across_resizes() {
    let mut pane = Pane::open(true, "", "/work");
    for (columns, rows) in SIZES {
        for (selected, title) in [
            (Preset::Default, "1. Default"),
            (Preset::UnlockFirst, "2. Unlock First"),
        ] {
            if selected == Preset::UnlockFirst {
                pane.press("Down");
            }
            let text = pane.text_at(rows, columns);
            if columns >= 20 && rows > 0 {
                assert!(text.contains(title), "{columns}x{rows}: {text}");
            }
            assert_eq!(pane.test.plugin().preset, Some(selected));
            if selected == Preset::UnlockFirst {
                pane.press("Up");
            }
        }
    }
    pane.press("Down");
    pane.enter_project(Preset::UnlockFirst);
}

#[test]
fn setup_project_resizes_preserve_drafts_validation_and_pending_picker() {
    let path = "/long/目录/with a project folder";
    let mut pane = Pane::project(path);
    pane.press("Tab");
    pane.paste("draft project");
    pane.presses(&["Tab", "Tab", "Tab"]);
    assert_eq!(pane.focused(), "path");
    let id = pane.picker(path);
    pane.sizes();
    pane.picked(&id, None);
    let text = pane.text_at(40, 120);
    assert!(
        text.contains(path) && text.contains("draft project"),
        "{text}"
    );
    pane.submit_before_mount();
    pane.sizes();
    pane.mounted(path);
    pane.checked(1, "");
    pane.sizes();
    let text = pane.text_at(40, 120);
    assert!(text.contains("Could not open that folder"), "{text}");
    assert!(
        text.contains(path) && text.contains("draft project"),
        "{text}"
    );
}

#[test]
fn project_form_takes_mouse_input_at_the_drawn_positions() {
    let mut pane = Pane::project("/work/repo");
    let rows = pane.rows(30, 100);
    let (row, line) = rows
        .iter()
        .enumerate()
        .find(|(_, line)| line.contains("Use folder"))
        .unwrap();
    let column = line[..line.find("Use folder").unwrap()].chars().count();
    pane.deliver(Event::Mouse(Mouse::LeftClick(row as isize, column)));
    pane.unit(Command::ChangeHostFolder("/".into()));
    pane.deliver(Event::Mouse(Mouse::Release(row as isize, column)));
    pane.shows("Preparing local folders");
}

#[test]
fn configuration_new_project_and_launch_keep_pending_state_retry_and_focus() {
    let mut pane = Pane::project("/work/目录 parent");
    pane.choose_new_project("new 项目");
    pane.sizes();
    pane.submit_before_mount();
    pane.mounted("/work/目录 parent");
    let root = "/work/目录 parent/new 项目";
    pane.expect_agent(&create_request("new 项目", root), true);
    pane.checked(0, "/work/目录 parent");
    // Nothing is sent again while the creation runs.
    pane.presses(&["Enter", "Tab"]);
    pane.sizes();
    pane.hides("Start working");
    pane.expect_providers();
    pane.agent_reply(json!({"outcome": "ok", "project": {"name": "new 项目", "root": root}}));
    let text = pane.text_at(40, 120);
    assert!(
        text.contains("Start working") && text.contains(root),
        "{text}"
    );

    // Choose another provider than the first one, then launch.
    pane.presses(&["Enter", "Down", "Enter", "Tab"]);
    let offered = pane.form().wizard.view().providers[1].clone();
    let request = spawn_request(&offered, "new 项目", root);
    pane.expect_agent(&request, false);
    pane.press("Enter");
    pane.sizes();
    pane.press("Enter");
    pane.agent_reply(json!({"outcome": "rejected", "message": "provider unavailable"}));
    pane.shows("provider unavailable");
    pane.sizes();
    pane.expect_agent(&request, false);
    pane.press("Enter");
    pane.expect_close_and_focus(17);
    pane.agent_reply(json!({"outcome": "ok", "spawned": {"pane_id": "terminal_17"}}));
}

#[test]
fn configuration_new_project_failures_preserve_drafts_and_allow_terminal_fallback() {
    let mut pane = Pane::project("/work/repo");
    pane.choose_new_project("new-project");
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    let root = "/work/repo/new-project";
    pane.expect_agent(&create_request("new-project", root), true);
    pane.checked(0, "/work/repo");
    let failure = format!("git failed; retained project directory {root}");
    pane.agent_reply(json!({"outcome": "rejected", "message": failure}));
    pane.sizes();
    pane.shows(&failure);
    pane.shows("new-project");
    pane.expect_probe("/work/repo", true);
    pane.press("Enter");
    pane.expect_agent(&create_request("new-project", root), false);
    pane.checked(0, "/work/repo");
    pane.expect_providers();
    pane.agent_reply(json!({"outcome": "ok", "project": {"name": "new-project", "root": root}}));
    pane.shows("Start working");
    let first = pane.form().wizard.view().providers[0].clone();
    pane.press("Tab");
    pane.expect_agent(&spawn_request(&first, "new-project", root), false);
    pane.press("Enter");
    pane.agent_reply(json!({"outcome": "rejected", "message": "provider unavailable"}));
    pane.press("Tab");
    // A host error means that no shell was started, so it can be tried again.
    pane.expect_shell(root, Err("the shell could not be started"));
    pane.press("Enter");
    pane.shows("Could not open a terminal");
    pane.expect_shell(root, Ok(Some(7)));
    pane.expect_close_and_focus(7);
    pane.press("Enter");
}

#[test]
fn an_unconfirmed_launch_leaves_only_the_way_out() {
    let mut pane = Pane::project("/work/repo");
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    pane.register("", "repo", "/work/repo");
    pane.presses(&["Tab", "Tab"]);
    pane.expect_shell("/work/repo", Ok(None));
    pane.press("Enter");
    pane.shows("Check existing panes before launching again. Your project is saved.");
    pane.sizes();
    assert_eq!(pane.focused(), "finish");
    // The launch buttons can no longer be reached.
    for focused in ["provider", "finish"] {
        pane.press("Shift Tab");
        assert_eq!(pane.focused(), focused);
    }
    pane.close("Enter");
}

#[test]
fn configuration_new_project_rejects_folder_paths_and_skip_ignores_late_creation() {
    for folder in ["", ".", "..", "nested/path", "/absolute"] {
        let mut pane = Pane::project("/work/repo");
        pane.choose_new_project(folder);
        pane.focus_submit();
        pane.press("Enter");
        pane.shows("as a single path component");
    }
    let mut pane = Pane::project("/work/repo");
    pane.choose_new_project("new-project");
    pane.submit_before_mount();
    pane.mounted("/work/repo");
    let root = "/work/repo/new-project";
    pane.expect_agent(&create_request("new-project", root), true);
    pane.checked(0, "/work/repo");
    pane.close("Esc");
    pane.agent_reply(json!({"outcome": "ok", "project": {"name": "new-project", "root": root}}));
}

#[test]
fn a_running_creation_is_explained_before_the_skip_hint() {
    let explanation = "Creating project… It may still finish after Skip. \
                       Look in /work/repo/new-project and in `yinz action project-list`.";
    let mut pane = Pane::project("/work/repo");
    pane.choose_new_project("new-project");
    pane.hides("may still finish");
    let id = pane.picker_from_folder("/work/repo");
    pane.hides("may still finish");
    pane.picked(&id, None);
    pane.submit_before_mount();
    pane.hides("may still finish");
    pane.mounted("/work/repo");
    pane.hides("may still finish");
    pane.expect_agent(
        &create_request("new-project", "/work/repo/new-project"),
        true,
    );
    pane.checked(0, "/work/repo");
    let squeeze = |text: &str| text.split_whitespace().collect::<String>();
    for (columns, rows) in [(120, 40), (80, 24), (40, 12), (40, 4), (20, 12), (70, 2)] {
        let text = pane.text_at(rows, columns);
        assert!(
            squeeze(&text).contains(&squeeze(explanation)),
            "{columns}x{rows}: {text}"
        );
        if let Some(hint) = text.find("Esc skip") {
            assert!(text.find("Creating").unwrap() < hint);
        }
    }
    // With too few rows for both, the explanation wins.
    let text = pane.text_at(3, 30);
    assert!(text.starts_with("Creating project…"), "{text}");
    assert!(!text.contains("Esc skip"), "{text}");
    pane.shows("Esc skip");
}

impl Pane {
    /// Browse from the form for a new project, which has the folder name focused.
    fn picker_from_folder(&mut self, root: &str) -> String {
        self.press("Shift Tab");
        assert_eq!(self.focused(), "path");
        self.picker(root)
    }
}

#[test]
fn configuration_registered_project_can_finish_without_launching() {
    for keys in [&["Esc"][..], &["Tab", "Tab", "Tab", "Enter"]] {
        let mut pane = Pane::project("/work/repo");
        pane.submit_before_mount();
        pane.mounted("/work/repo");
        pane.register("", "repo", "/work/repo");
        let (last, keys) = keys.split_last().unwrap();
        pane.presses(keys);
        pane.close(last);
    }
}

#[test]
fn configuration_new_project_browsing_and_mode_switches_preserve_both_drafts() {
    let mut pane = Pane::project("/work/repo");
    pane.press("Tab");
    pane.paste("existing name");
    pane.press("Shift Tab");
    pane.choose_new_project("new folder");
    pane.press("Tab");
    pane.paste("custom project");
    pane.press("Shift Tab");
    let id = pane.picker_from_folder("/work/repo");
    pane.sizes();
    pane.picked(&id, Some("/parent 目录"));
    // Return to the existing folder, then back, without losing either form.
    pane.presses(&["Shift Tab", "Enter", "Up", "Enter"]);
    let text = pane.text_at(40, 120);
    assert!(
        text.contains("existing name") && text.contains("/work/repo"),
        "{text}"
    );
    pane.presses(&["Shift Tab", "Enter", "Down", "Enter"]);
    let text = pane.text_at(40, 120);
    for kept in ["custom project", "new folder", "/parent 目录"] {
        assert!(text.contains(kept), "{text}");
    }
    pane.submit_before_mount();
    pane.mounted("/parent 目录");
    pane.expect_agent(
        &create_request("custom project", "/parent 目录/new folder"),
        true,
    );
    pane.checked(0, "/parent 目录");
}

#[test]
fn configuration_existing_folder_uses_registered_name_with_surrounding_spaces() {
    let root = "/work/ repo ";
    let mut pane = Pane::project(root);
    pane.submit_before_mount();
    pane.mounted(root);
    pane.register("", "repo", root);
    let first = pane.form().wizard.view().providers[0].clone();
    pane.press("Tab");
    pane.expect_agent(&spawn_request(&first, "repo", root), true);
    pane.press("Enter");

    let mut pane = Pane::project(root);
    pane.submit_before_mount();
    pane.mounted(root);
    pane.expect_registry("", root, &[("repo", "/other/repo")]);
    pane.checked(0, root);
    pane.shows("already registered at /other/repo");
}

#[test]
fn a_failed_preset_save_is_reported_on_the_project_step() {
    let mut pane = Pane::project("/work/repo");
    pane.deliver(write_failure_event());
    pane.shows(
        "The keybinding preset could not be saved. You can retry it later in Configuration.",
    );
    pane.sizes();
    pane.submit_before_mount();
    pane.hides("could not be saved");
}

#[test]
fn applied_changes_are_remembered_and_only_a_save_reaches_later_sessions() {
    let not_saved = RebindOutcome::AppliedNotSaved {
        file_path: None,
        reason: "read-only filesystem".into(),
    };
    for (chord, outcome) in [
        ("Enter", RebindOutcome::Applied),
        ("Ctrl a", not_saved),
        ("Ctrl a", RebindOutcome::Saved),
    ] {
        let saved = outcome == RebindOutcome::Saved;
        let mut pane = Pane::remembering(stock(), None, None);
        pane.presses(&["Down", "Down", "SPACE"]);
        let record = pane.planned();
        let edits = pane.expect_rebind(chord == "Ctrl a", Ok(outcome));
        pane.expect_put(CLIENT_ROW, &record, 0);
        if saved {
            pane.expect_put(SAVED_ROW, &record, 0);
        }
        pane.press(chord);
        // An update that was queued before the change does not undo it here.
        pane.mode(stock());
        pane.press("Esc");
        pane.shows("Primary: Ctrl-Alt");
        assert_eq!(pane.record(), record);
        pane.went_live(&edits);
        assert_eq!(pane.record(), record);

        let mut pane = Pane::remembering(pane.info.clone(), Some(&record), None);
        assert_eq!(pane.record(), record);
        pane.shows("Primary: Ctrl-Alt");
    }
}

#[test]
fn nothing_is_remembered_when_a_change_was_refused_or_uncertain() {
    let conflict = RebindOutcome::Conflict {
        reason: "the mode changed".into(),
    };
    for outcome in [Ok(conflict), Err("timed out")] {
        let mut pane = Pane::remembering(stock(), None, None);
        pane.presses(&["Down", "Down", "SPACE"]);
        let before = pane.record();
        pane.expect_rebind(false, outcome);
        pane.press("Enter");
        assert_eq!(pane.record(), before);
    }
}

#[test]
fn a_change_stays_live_when_it_cannot_be_remembered() {
    let mut pane = Pane::remembering(stock(), None, None);
    pane.presses(&["Down", "Down", "SPACE"]);
    let record = pane.planned();
    pane.expect_rebind(false, Ok(RebindOutcome::Applied));
    pane.refuse(Pane::put_row(CLIENT_ROW, &record, 0), "the store is full");
    pane.press("Enter");
    pane.shows("Configuration applied to current session. Which shortcuts belong to each leader was not remembered");
    assert_eq!(pane.record(), record);
}

#[test]
fn a_preset_is_remembered_once_its_bindings_are_live() {
    let old = keymap(Preset::Default, &[KeyModifier::Super], &[KeyModifier::Ctrl]);
    for preset in [Preset::Default, Preset::UnlockFirst] {
        let new = match preset {
            Preset::Default => stock(),
            Preset::UnlockFirst => unlock_first(),
        };
        // The base mode and the bindings can arrive in either order.
        let mut base_first = old.clone();
        base_first.base_mode = new.base_mode;
        let mut bindings_first = new.clone();
        bindings_first.base_mode = old.base_mode;
        for halfway in [base_first, bindings_first] {
            let mut pane = Pane::remembering(old.clone(), None, None);
            pane.presses(&["Tab", "Down"]);
            if preset == Preset::UnlockFirst {
                pane.press("Down");
            }
            pane.expect_preset(preset, false);
            pane.press("Enter");
            pane.mode(old.clone());
            assert!(pane.test.plugin().pending.is_some());
            if preset == Preset::UnlockFirst {
                pane.mode(halfway);
                assert!(pane.test.plugin().pending.is_some());
            }
            let pending = pane.test.plugin().pending.clone().unwrap();
            let record = pending.confirm(&new).unwrap();
            pane.expect_put(CLIENT_ROW, &record, 0);
            pane.mode(new.clone());
            assert!(pane.test.plugin().pending.is_none());
            assert_eq!(pane.record(), record);
            // A base-mode update can arrive on either side of the new bindings.
            // Neither update should dismiss the result of the user's action.
            pane.shows("Configuration applied to current session.");
        }
    }

    // One that never becomes live is dropped by the next change.
    let mut pane = Pane::remembering(stock(), None, None);
    pane.press("Tab");
    pane.presses(&["Down", "Down"]);
    pane.expect_preset(Preset::UnlockFirst, false);
    pane.press("Enter");
    pane.presses(&["Esc", "Tab", "Down", "Down", "SPACE"]);
    let record = pane.planned();
    let edits = pane.expect_rebind(false, Ok(RebindOutcome::Applied));
    pane.expect_put(CLIENT_ROW, &record, 0);
    pane.press("Enter");
    assert!(pane.test.plugin().pending.is_none());
    pane.went_live(&edits);
}

#[test]
fn a_first_run_preset_is_remembered_on_the_project_step() {
    let mut pane = Pane::open(true, "host", "/work/repo");
    let old = keymap(Preset::Default, &[KeyModifier::Super], &[KeyModifier::Ctrl]);
    // First-run setup does not read what was remembered.
    pane.mode(old);
    pane.enter_project(Preset::Default);
    let pending = pane.test.plugin().pending.clone().unwrap();
    let record = pending.confirm(&stock()).unwrap();
    pane.expect_define();
    pane.expect_row(CLIENT_ROW, None);
    pane.expect_put(CLIENT_ROW, &record, 0);
    pane.mode(stock());
    pane.shows("Choose your first project");
}

/// The stock keymap without Ctrl q, which no preset generates.
fn customized() -> ModeInfo {
    let mut info = stock();
    for (mode, _) in info.keybinds.clone() {
        bind(&mut info, mode, key("Ctrl q"), None);
    }
    info
}

#[test]
fn an_unconfirmed_leader_is_shown_and_asked_about() {
    let mut pane = Pane::edit(customized());
    pane.shows("Primary: Ctrl g Secondary: Alt");
    pane.shows("Needs confirming");
    pane.press("Down");
    pane.press("SPACE");
    pane.shows("Confirm the primary leader");
    pane.shows("One primary leader was found: Ctrl g.");
    pane.shows("Manages ");
    let missing = pane.test.plugin().confirmation.as_ref().unwrap().choices[0]
        .excluded
        .len();
    pane.shows(&format!("Left out: Ctrl q: not bound ({missing} modes)"));
    pane.hides("could be");
    pane.hides("apply a preset");
    // Nothing here closes the pane, applies or sends anything.
    for chord in [
        "Ctrl a",
        "Ctrl c",
        "Tab",
        "SPACE",
        "x",
        "Ctrl Enter",
        "Left",
    ] {
        pane.press(chord);
        pane.shows("Confirm the primary leader");
    }
    pane.press("Esc");
    pane.shows("Needs confirming");
    // An edit of this leader is refused until the question is answered, and the other is not.
    pane.presses(&["Right", "Down", "SPACE", "Down", "SPACE"]);
    pane.shows("Secondary: Super");
    pane.presses(&["Left", "SPACE"]);
    pane.rows(30, 100);
    pane.press("Enter");
    pane.hides("Needs confirming");
    pane.shows("Primary: Ctrl Secondary: Super");
    assert!(pane.test.plugin().leaders.is_dirty());
}

#[test]
fn the_question_names_every_leader_that_was_found() {
    let mut info = stock();
    let other = keymap(
        Preset::Default,
        &[KeyModifier::Ctrl, KeyModifier::Alt],
        &[KeyModifier::Super],
    );
    for (mode, bindings) in other.keybinds {
        for (key, actions) in bindings {
            if key.key_modifiers == modifiers(&[KeyModifier::Ctrl, KeyModifier::Alt]) {
                bind(&mut info, mode, key, Some(actions));
            }
        }
    }
    let mut pane = Pane::edit(info);
    pane.shows("Primary: 2 found");
    pane.presses(&["Down", "SPACE"]);
    pane.shows("2 keys could be the primary leader: ");
    pane.shows("Ctrl g");
    pane.shows("Ctrl Alt g");
    pane.shows("Stays as it is: Ctrl");
    pane.hides("is active");
    let leaders = |pane: &Pane| {
        let open = pane.test.plugin().confirmation.as_ref().unwrap();
        (
            open.selected,
            open.choices
                .iter()
                .map(|choice| choice.leader.clone())
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(leaders(&pane).1.len(), 2);
    pane.press("Up");
    assert_eq!(leaders(&pane).0, 0);
    pane.presses(&["Down", "Down"]);
    assert_eq!(leaders(&pane).0, 1);
    let chosen = leaders(&pane).1[1].clone();
    pane.rows(30, 100);
    pane.press("Enter");
    let record = pane.record();
    assert!(matches!(
        record.ownership.primary,
        FamilyOwnership::Selected { leader, .. } if leader == chosen
    ));

    // A lone alias can also mean that there is no leader.
    let mut info = keymap(Preset::Default, &[KeyModifier::Ctrl], &[]);
    let action = KeyAction::ToggleFloatingPanes;
    bind(
        &mut info,
        InputMode::Normal,
        key("Super f"),
        Some(vec![action]),
    );
    let mut pane = Pane::edit(info);
    pane.presses(&["Down", "Right", "SPACE", "Down"]);
    pane.shows("One secondary leader was found: Super n.");
    pane.shows("No secondary leader This keymap has no secondary leader. You can add one.");
    pane.shows("Stays as it is: Super f (1 mode)");
    pane.press("Enter");
    pane.shows("Secondary: <UNBOUND>");

    // A keymap without a toggle has nothing to choose from.
    let mut info = unlock_first();
    for (mode, _) in info.keybinds.clone() {
        bind(&mut info, mode, key("Ctrl g"), None);
    }
    let mut pane = Pane::edit(info);
    pane.shows("Unlock Toggle: None found");
    pane.presses(&["Down", "SPACE"]);
    pane.shows("No unlock toggle was found in your keybindings.");
}

#[test]
fn the_question_fits_every_size_and_scrolls_to_all_of_it() {
    let mut info = customized();
    for chord in ["Ctrl p", "Ctrl t", "Ctrl n"] {
        bind(
            &mut info,
            InputMode::Normal,
            key(chord),
            Some(vec![KeyAction::NoOp]),
        );
    }
    let mut pane = Pane::edit(info);
    pane.presses(&["Down", "SPACE"]);
    pane.sizes();
    for (columns, rows) in [(100, 30), (40, 12), (24, 8), (30, 4), (60, 1)] {
        let mut seen = String::new();
        for _ in 0..40 {
            seen.push_str(&pane.text_at(rows, columns));
            pane.press("Down");
        }
        for text in ["Ctrl q:", "Ctrl p:", "runs another"] {
            assert!(seen.contains(text), "{text} in {columns}x{rows}: {seen}");
        }
        for _ in 0..40 {
            pane.press("Up");
        }
        let text = pane.text_at(rows, columns);
        assert!(text.contains("1. Ctrl g"), "{columns}x{rows}: {text}");
    }
}

#[test]
fn a_long_question_keeps_its_context_in_a_small_pane() {
    // Two leaders. Each leaves several shortcuts out.
    let mut info = stock();
    let other = keymap(
        Preset::Default,
        &[KeyModifier::Super],
        &[KeyModifier::Alt, KeyModifier::Shift],
    );
    for (mode, bindings) in other.keybinds {
        for (key, actions) in bindings {
            if key.key_modifiers == modifiers(&[KeyModifier::Super]) {
                bind(&mut info, mode, key, Some(actions));
            }
        }
    }
    for modifier in ["Ctrl", "Super"] {
        for letter in ["p", "t", "n", "s", "o"] {
            let chord = key(&format!("{modifier} {letter}"));
            bind(
                &mut info,
                InputMode::Normal,
                chord,
                Some(vec![KeyAction::NoOp]),
            );
        }
    }
    let mut pane = Pane::edit(info);
    pane.presses(&["Down", "SPACE"]);
    let choices = pane
        .test
        .plugin()
        .confirmation
        .as_ref()
        .unwrap()
        .choices
        .clone();
    let names: Vec<_> = choices
        .iter()
        .map(|choice| choice.leader.as_ref().unwrap().to_string())
        .collect();
    assert_eq!(names.len(), 2);
    let (rows, columns) = SMALL;
    let first = pane.rows(rows, columns);
    assert_eq!(first[0].trim_end(), "Confirm primary leader: 1 of 2 ↓ more");
    assert_eq!(
        first[1].trim_end(),
        format!("Other choice: 2. {}", names[1])
    );
    assert_eq!(first[2].trim_end(), format!("1. {}", names[0]));
    assert!(first[3].contains("Manages "), "{first:?}");
    assert_eq!(first[8], "↑↓ scroll/choose · Enter confirm · Esc");

    // Every later frame says which choice it shows, and where the rest is.
    let mut seen = vec![];
    for _ in 0..20 {
        pane.press("Down");
        let frame = pane.rows(rows, columns);
        let selected = pane.test.plugin().confirmation.as_ref().unwrap().selected;
        let heading = frame[0].trim_end().to_owned();
        assert!(
            heading.starts_with(&format!("Confirm primary leader: {} of 2 ", selected + 1)),
            "{frame:?}"
        );
        assert!(
            frame[1].contains(&format!("{}. {}", 2 - selected, names[1 - selected])),
            "{frame:?}"
        );
        if seen.last() != Some(&heading) {
            seen.push(heading);
        }
    }
    assert_eq!(
        seen,
        [
            "Confirm primary leader: 1 of 2 ↑↓ more",
            "Confirm primary leader: 2 of 2 ↑↓ more",
            "Confirm primary leader: 2 of 2 ↑ more",
        ]
    );

    // With room for everything there is nothing to announce.
    pane.shows("Confirm the primary leader 2 keys could be the primary leader: ");
    pane.hides(" more");
    pane.hides("Other choice");

    // A single choice is also marked when it goes on below.
    let mut info = customized();
    for letter in ["o", "s", "e", "t"] {
        for (mode, _) in info.keybinds.clone() {
            bind(&mut info, mode, key(&format!("Ctrl {letter}")), None);
        }
    }
    let mut pane = Pane::edit(info);
    pane.presses(&["Down", "SPACE"]);
    let text = pane.text_at(rows, columns);
    assert!(
        text.starts_with("Confirm primary leader: 1 of 1 ↓ more 1. Ctrl g Manages "),
        "{text}"
    );
}

#[test]
fn a_short_question_says_what_was_found_in_the_rows_left_over() {
    let frames = |info: ModeInfo, expected: &[(usize, &[&str])]| {
        let mut pane = Pane::edit(info);
        pane.presses(&["Down", "SPACE"]);
        pane.sizes();
        for (columns, lines) in expected {
            let frame = pane.rows(lines.len(), *columns);
            let shown: Vec<_> = frame.iter().map(|line| line.trim_end()).collect();
            assert_eq!(&shown, lines, "{columns}x{}", lines.len());
        }
    };
    // The sentence is whole if it fits. It gives way to the choice and what is left out.
    frames(
        customized(),
        &[
            (
                38,
                &[
                    "Confirm the primary leader",
                    "One primary leader was found: Ctrl g.",
                    "Its shortcuts differ from the presets,",
                    "so check what it manages.",
                    "1. Ctrl g",
                    "  Manages 128 shortcuts.",
                    "  Left out:",
                    "    Ctrl q: not bound (15 modes)",
                    "↑↓ choose · Enter confirm · Esc back",
                ],
            ),
            (
                38,
                &[
                    "Confirm primary leader: 1 of 1",
                    "One primary leader was found: Ctrl g.",
                    "Its shortcuts differ from the…",
                    "1. Ctrl g",
                    "  Manages 128 shortcuts.",
                    "  Left out:",
                    "    Ctrl q: not bound (15 modes)",
                    "↑↓ choose · Enter confirm · Esc back",
                ],
            ),
            (
                60,
                &[
                    "Confirm primary leader: 1 of 1",
                    "One primary leader was found: Ctrl g. Its shortcuts differ…",
                    "1. Ctrl g",
                    "  Manages 128 shortcuts.",
                    "  Left out:",
                    "    Ctrl q: not bound (15 modes)",
                    "↑↓ choose · Enter confirm, nothing is applied yet · Esc back",
                ],
            ),
            (
                38,
                &[
                    "Confirm primary leader: 1 of 1",
                    "1. Ctrl g",
                    "  Manages 128 shortcuts.",
                    "  Left out:",
                    "    Ctrl q: not bound (15 modes)",
                    "↑↓ choose · Enter confirm · Esc back",
                ],
            ),
        ],
    );
    let mut info = customized();
    let other = Some(vec![KeyAction::NoOp]);
    bind(&mut info, InputMode::Normal, key("Ctrl p"), other);
    frames(
        info,
        &[
            (
                38,
                &[
                    "Confirm primary leader: 1 of 1",
                    "One primary leader was found: Ctrl g.…",
                    "1. Ctrl g",
                    "  Manages 127 shortcuts.",
                    "  Left out:",
                    "    Ctrl p: runs another action (1",
                    "mode)",
                    "    Ctrl q: not bound (15 modes)",
                    "↑↓ choose · Enter confirm · Esc back",
                ],
            ),
            (
                38,
                &[
                    "Confirm primary leader: 1 of 1",
                    "1. Ctrl g",
                    "  Manages 127 shortcuts.",
                    "  Left out:",
                    "    Ctrl p: runs another action (1",
                    "mode)",
                    "    Ctrl q: not bound (15 modes)",
                    "↑↓ choose · Enter confirm · Esc back",
                ],
            ),
        ],
    );
}

#[test]
fn the_question_follows_the_keymap_while_it_is_open() {
    let mut pane = Pane::edit(customized());
    pane.presses(&["Down", "SPACE"]);
    // Nobody has seen the choice yet.
    pane.press("Enter");
    assert!(pane.test.plugin().confirmation.is_some());
    pane.rows(30, 100);

    let mut changed = customized();
    bind(&mut changed, InputMode::Normal, key("Ctrl p"), None);
    pane.mode(changed.clone());
    pane.press("Enter");
    assert!(pane.test.plugin().confirmation.is_some());
    pane.shows("Your keybindings changed. Check the choice again.");
    pane.shows("Ctrl p: not bound (1 mode)");
    pane.mode(changed.clone());
    pane.press("Enter");
    assert!(pane.test.plugin().confirmation.is_none());
    pane.hides("Needs confirming");

    // Another client repaired the keymap, or changed the base mode.
    for (next, text) in [
        (stock(), "Primary: Ctrl"),
        (unlock_first(), "Unlock Toggle"),
    ] {
        let mut pane = Pane::edit(customized());
        pane.presses(&["Down", "SPACE"]);
        pane.mode(next);
        assert!(pane.test.plugin().confirmation.is_none());
        pane.shows(text);
    }
}

#[test]
fn answering_the_question_writes_nothing_until_the_next_apply() {
    let mut pane = Pane::remembering(customized(), None, None);
    let unknown = pane.record();
    pane.presses(&["Down", "SPACE", "Esc"]);
    assert_eq!(pane.record(), unknown);
    // Without an answer there is nothing to remember.
    pane.expect_rebind(false, Ok(RebindOutcome::Applied));
    pane.press("Enter");
    pane.press("Esc");
    pane.presses(&["Down", "SPACE"]);
    pane.rows(30, 100);
    pane.press("Enter");
    let confirmed = pane.record();
    assert_ne!(confirmed, unknown);

    let mut again = Pane::remembering(customized(), None, None);
    again.shows("Needs confirming");
    let mut remembered = Pane::remembering(customized(), Some(&confirmed), None);
    remembered.hides("Needs confirming");

    // A move takes the live shortcuts along and adds none for the missing one.
    pane.presses(&["Down", "SPACE"]);
    let record = pane.planned();
    let edits = pane.expect_rebind(false, Ok(RebindOutcome::Applied));
    pane.expect_put(CLIENT_ROW, &record, 0);
    pane.press("Enter");
    pane.went_live(&edits);
    assert_eq!(bound(&pane.info, InputMode::Normal, "Ctrl Alt q"), None);
    assert!(bound(&pane.info, InputMode::Normal, "Ctrl Alt p").is_some());
    assert_eq!(
        bound(&pane.info, InputMode::Normal, "Alt n"),
        Some(vec![NEW_PANE])
    );
    let mut again = Pane::remembering(pane.info.clone(), None, Some(&record));
    again.shows("Primary: Ctrl-Alt Secondary: Alt");
}

#[test]
fn lost_records_are_not_fatal() {
    let mut pane = Pane::open(false, "host", "/work");
    let define = Command::DataDefineEntity {
        namespace: None,
        def: entity(),
        allow_destructive: false,
    };
    pane.test.expect_raw(
        protocol::encode_command(define).unwrap(),
        Err("the store is busy".into()),
    );
    pane.mode(stock());
    pane.shows("Primary: Ctrl Secondary: Alt");
}

#[test]
fn a_theme_change_redraws_the_project_form() {
    let mut pane = Pane::project("/work/repo");
    crate::test_support::assert_redraws_for_themes(|event| pane.deliver(event));
}
