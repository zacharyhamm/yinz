use super::*;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{symlink, MetadataExt},
    process,
};
use yinz_plugin_sdk::{
    json, protocol,
    testing::{parent, Harness},
    types::{
        pick::{PickCommand, PickResult},
        plugin_data::{ApplyReport, DataRows, DataSchemaInfo, DataValue},
    },
    v1::Operation,
    Plugin,
};

#[derive(Default)]
struct Adapter {
    wizard: Option<Wizard>,
    action: RefCell<Option<Action>>,
}

impl Plugin for Adapter {
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.wizard = Some(Wizard::start(host).unwrap());
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let wizard = self.wizard.as_ref().unwrap();
        if matches!(event, Event::InputReceived) {
            wizard.act(self.action.take().unwrap(), host);
        } else {
            wizard.update(event, host);
        }
        false
    }

    fn unload(&mut self, host: &mut Host<'_>) {
        self.wizard.as_ref().unwrap().unload(host);
    }
}

type Test = Harness<Adapter>;

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: Some("00000000-0000-0000-0000-000000000001".into()),
    }
}

fn setup(cwd: &str) -> Test {
    let mut test = Harness::start(Adapter::default(), parent()).unwrap();
    test.expect_raw(
        json!("GetPluginIds"),
        Ok(json!({
            "plugin_id": 1, "yinz_pid": 5, "initial_cwd": cwd,
            "client_id": 1, "hostname": "test", "host_id": "test"
        })),
    );
    unit(
        &mut test,
        Command::Subscribe(
            [
                EventType::BeforeClose,
                EventType::FailedToChangeHostFolder,
                EventType::HostFolderChanged,
            ]
            .into(),
        ),
    );
    let loaded = test.load(actor(), BTreeMap::new(), false).unwrap();
    assert_eq!(loaded.value, Ok(yinz_plugin_sdk::v1::Value::Unit));
    test
}

fn unit(test: &mut Test, command: Command) {
    test.expect(command, TypedReply::Unit(())).unwrap();
}

fn deny(test: &mut Test, command: Command, message: &str) {
    test.expect_raw(
        protocol::encode_command(command).unwrap(),
        Err(message.into()),
    );
}

fn deliver(test: &mut Test, event: Event) {
    test.update(actor(), event).unwrap();
    test.verify().unwrap();
}

fn act(test: &mut Test, action: Action) {
    test.plugin().action.replace(Some(action));
    deliver(test, Event::InputReceived);
}

fn view(test: &Test) -> View {
    test.plugin().wizard.as_ref().unwrap().view()
}

fn draft(directory: &str, folder: &str, name: &str) -> Draft {
    Draft {
        directory: directory.into(),
        name: name.into(),
        folder: folder.into(),
    }
}

fn edit(test: &mut Test, directory: &str, folder: &str, name: &str) {
    act(test, Action::Edit(draft(directory, folder, name)));
}

fn mount() -> Command {
    Command::ChangeHostFolder("/".into())
}

fn root_ready() -> Event {
    Event::HostFolderChanged("/".into())
}

fn expect_probe(test: &mut Test, path: &str, serial: u64) {
    unit(
        test,
        Command::Subscribe([EventType::RunCommandResult].into()),
    );
    test.expect_run_command(probe(path.into()), serial).unwrap();
}

fn submit(test: &mut Test, path: &str) -> BTreeMap<String, String> {
    unit(test, mount());
    act(test, Action::Submit);
    assert_eq!(view(test).phase, Phase::Pending);
    expect_probe(test, path, 1);
    deliver(test, root_ready());
    assert_eq!(view(test).phase, Phase::Pending);
    let Some(Command::RunCommand(_, _, _, context, ..)) = &test.commands().last().unwrap().decoded
    else {
        panic!("expected folder probe");
    };
    context.clone()
}

fn checked(context: BTreeMap<String, String>, root: &str) -> Event {
    Event::RunCommandResult(
        Some(0),
        format!("{root}\n{} {}\n", PARENT.device, PARENT.inode).into_bytes(),
        vec![],
        context,
    )
}

const PARENT: DirectoryIdentity = DirectoryIdentity {
    device: 66306,
    inode: 12345,
};

fn release_probe(test: &mut Test) {
    unit(
        test,
        Command::Unsubscribe([EventType::RunCommandResult].into()),
    );
}

fn picker(test: &mut Test, root: &str, serial: u64) -> String {
    let id = format!("yinz.sdk:1:{serial}");
    unit(test, Command::Subscribe([EventType::PickResult].into()));
    test.expect(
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
    )
    .unwrap();
    act(test, Action::Browse);
    assert_eq!(view(test).phase, Phase::Browsing);
    id
}

fn pick_reply(id: &str, path: Option<&str>) -> Event {
    Event::PickResult(PickResult {
        request_id: id.into(),
        result: Ok(path.map(str::to_owned)),
    })
}

fn release_picker(test: &mut Test) {
    unit(test, Command::Unsubscribe([EventType::PickResult].into()));
}

fn home(test: &mut Test, value: Option<&str>) {
    test.expect(
        Command::GetSessionEnvironmentVariables,
        TypedReply::StringMap(
            value
                .map(|value| ("HOME".into(), value.into()))
                .into_iter()
                .collect(),
        ),
    )
    .unwrap();
}

fn schema() -> Command {
    Command::DataDefineEntity {
        namespace: Some("shared:yinz".into()),
        def: store::project_def(),
        allow_destructive: false,
    }
}

fn define(test: &mut Test) {
    test.expect(
        schema(),
        TypedReply::DataSchema(DataSchemaInfo {
            namespace: "shared:yinz".into(),
            entity: "project".into(),
            version: 1,
            created: true,
            attrs_added: vec![],
            indexes_created: vec![],
            full_text_rebuilt: false,
        }),
    )
    .unwrap();
}

fn rows(entries: &[(&str, &str, i64, i64)]) -> DataRows {
    DataRows {
        columns: ["id", "rev", "name", "root", "remote"]
            .map(str::to_owned)
            .to_vec(),
        rows: entries
            .iter()
            .map(|&(name, root, id, rev)| {
                vec![
                    DataValue::Int(id),
                    DataValue::Int(rev),
                    DataValue::Text(name.into()),
                    DataValue::Text(root.into()),
                    DataValue::Text("git@example:repo".into()),
                ]
            })
            .collect(),
        ..DataRows::default()
    }
}

fn fetch(test: &mut Test, name: &str, root: &str, result: DataRows) {
    let request = store::project_list_request().in_namespace("shared:yinz");
    test.expect(
        Command::DataFetch {
            request: if name.is_empty() {
                request.select(["id", "rev", "name", "root"])
            } else {
                request.filter(Pred::eq("name", name).or(Pred::eq("root", root)))
            },
        },
        TypedReply::DataFetch(result),
    )
    .unwrap();
}

fn fetch_project_page(test: &mut Test, after: DataRowId, result: DataRows) {
    test.expect(
        Command::DataFetch {
            request: store::project_list_request()
                .in_namespace("shared:yinz")
                .select(["id", "rev", "name", "root"])
                .after_id(after),
        },
        TypedReply::DataFetch(result),
    )
    .unwrap();
}

fn assert_registry(entries: &[(&str, &str, i64, i64)]) -> Command {
    Command::DataApply {
        namespace: Some("shared:yinz".into()),
        mutations: vec![Mutation::AssertRows {
            entity: "project".into(),
            filter: Pred::not_null("root"),
            rows: entries
                .iter()
                .map(|&(_, _, id, rev)| (DataRowId::new(id), DataRevision::new(rev)))
                .collect(),
        }],
    }
}

fn expect_providers(test: &mut Test) {
    test.expect(
        Command::GetAgentProviders,
        TypedReply::AgentProviders(vec![]),
    )
    .unwrap();
}

fn enter_launch() -> Test {
    let mut test = setup("/work");
    edit(&mut test, "src", "", "");
    let context = submit(&mut test, "/work/src");
    define(&mut test);
    fetch(&mut test, "", "/real", rows(&[("project", "/real", 5, 7)]));
    expect_providers(&mut test);
    release_probe(&mut test);
    deliver(&mut test, checked(context, "/real"));
    assert_eq!(view(&test).project.unwrap().name, "project");
    assert_eq!(view(&test).phase, Phase::LaunchChoice);
    test
}

fn agent(test: &mut Test, request: AgentRequest) -> String {
    let state = test.plugin().wizard.as_ref().unwrap().0.borrow();
    let id = format!("project-wizard:{}:{}", state.wizard_id, state.request + 1);
    drop(state);
    unit(
        test,
        Command::AgentControl {
            id: id.clone(),
            request: serde_json::to_string(&request).unwrap(),
        },
    );
    id
}

fn subscribe_agent(test: &mut Test) {
    unit(test, Command::Subscribe([EventType::CustomMessage].into()));
}

fn spawn_request() -> AgentRequest {
    AgentRequest::Spawn {
        placement: Default::default(),
        spec: AgentSpawnSpec {
            kind: Some("codex".into()),
            allow_outside_worktree: Some(true),
            ..Default::default()
        },
        cwd: Some("/real".into()),
        project: Some("project".into()),
        remote_host: None,
    }
}

fn launch_agent(test: &mut Test) -> String {
    subscribe_agent(test);
    let id = agent(test, spawn_request());
    act(test, Action::LaunchAgent("codex".into()));
    assert_eq!(view(test).phase, Phase::Pending);
    id
}

fn response(id: &str, reply: Value) -> Event {
    Event::CustomMessage(
        "agent-response".into(),
        json!({"id": id, "response": reply}).to_string(),
    )
}

fn mismatches(test: &mut Test, id: &str, reply: &Value) {
    deliver(test, response("other-request", reply.clone()));
    let Event::CustomMessage(_, payload) = response(id, reply.clone()) else {
        unreachable!()
    };
    deliver(test, Event::CustomMessage("other-topic".into(), payload));
    for other in [
        Actor { id: 2, ..actor() },
        Actor {
            generation: None,
            ..actor()
        },
    ] {
        test.update(other, response(id, reply.clone())).unwrap();
    }
    test.verify().unwrap();
    assert_eq!(view(test).phase, Phase::Pending);
}

fn shell(test: &mut Test, id: Option<u32>) {
    test.expect(
        Command::OpenTerminalNearPlugin(FileToOpen::new("/host/real")),
        TypedReply::Launch(LaunchReply::NullableTerminal(id.map(TerminalId::new))),
    )
    .unwrap();
}

fn close_and_focus(test: &mut Test, id: u32) {
    unit(test, Command::CloseSelf);
    unit(
        test,
        Command::FocusTerminalPane(TerminalId::new(id), false, false),
    );
}

#[test]
fn picker_cancel_mode_switch_and_late_completion_preserve_both_drafts() {
    let mut test = setup("/start");
    edit(&mut test, "src", "", "Old");
    let id = picker(&mut test, "/start/src", 1);
    release_picker(&mut test);
    deliver(&mut test, pick_reply(&id, None));
    assert_eq!(view(&test).draft, draft("src", "", "Old"));

    act(&mut test, Action::Select(Mode::Create));
    edit(&mut test, "parent", "new folder", "New");
    let id = picker(&mut test, "/start/parent", 2);
    test.expect(
        Command::Pick(PickCommand::Cancel {
            request_id: id.clone(),
            timeout: false,
        }),
        TypedReply::Pick(None),
    )
    .unwrap();
    release_picker(&mut test);
    act(&mut test, Action::Select(Mode::Existing));
    deliver(&mut test, pick_reply(&id, Some("/wrong")));
    assert_eq!(view(&test).draft, draft("src", "", "Old"));
    act(&mut test, Action::Select(Mode::Create));
    assert_eq!(view(&test).draft, draft("parent", "new folder", "New"));
    let id = picker(&mut test, "/start/parent", 3);
    release_picker(&mut test);
    deliver(&mut test, pick_reply(&id, Some("/chosen")));
    assert_eq!(view(&test).draft, draft("/chosen", "new folder", "New"));
}

#[test]
fn blank_path_remains_editable_in_both_modes_and_browse_uses_starting_folder() {
    for mode in [Mode::Existing, Mode::Create] {
        let mut test = setup("/start");
        act(&mut test, Action::Select(mode));
        for path in ["", " \t"] {
            edit(&mut test, path, "valid", "Example");
            act(&mut test, Action::Submit);
            assert_eq!(view(&test).phase, Phase::Editing);
            assert_eq!(view(&test).draft, draft(path, "valid", "Example"));
            assert!(view(&test).status.contains("Enter a folder path"));
        }
        edit(&mut test, "", "valid", "Example");
        let id = picker(&mut test, "/start", 1);
        release_picker(&mut test);
        deliver(&mut test, pick_reply(&id, None));
    }
}

#[test]
fn home_validation_precedes_browse_probe_mount_and_write() {
    for mode in [Mode::Existing, Mode::Create] {
        let mut test = setup("/start");
        act(&mut test, Action::Select(mode));
        edit(&mut test, "~/src", "folder", "Name");
        for value in [None, Some(""), Some("relative"), Some("/bad\0path")] {
            for action in [Action::Browse, Action::Submit] {
                home(&mut test, value);
                act(&mut test, action);
                assert_eq!(view(&test).phase, Phase::Editing);
                assert!(view(&test).status.contains("HOME"));
                assert_eq!(view(&test).draft, draft("~/src", "folder", "Name"));
            }
        }
        for action in [Action::Browse, Action::Submit] {
            deny(&mut test, Command::GetSessionEnvironmentVariables, "denied");
            act(&mut test, action);
            assert!(view(&test).status.contains("denied"));
        }
    }
}

#[test]
fn home_browse_and_submit_resolve_the_same_path() {
    let mut test = setup("/start");
    edit(&mut test, "~//src", "", "");
    home(&mut test, Some("/session-home"));
    let id = picker(&mut test, "/session-home/src", 1);
    release_picker(&mut test);
    deliver(&mut test, pick_reply(&id, None));
    assert_eq!(view(&test).draft.directory, "~//src");
    home(&mut test, Some("/session-home"));
    unit(&mut test, mount());
    act(&mut test, Action::Submit);
    expect_probe(&mut test, "/session-home/src", 2);
    deliver(&mut test, root_ready());
    release_probe(&mut test);
    deliver(&mut test, Event::BeforeClose);
}

#[test]
fn potentially_lossy_cwd_requires_an_explicit_absolute_path() {
    let mut test = setup("/start/bad\u{fffd}name");
    assert!(view(&test).draft.directory.is_empty());
    edit(&mut test, "child", "", "");
    act(&mut test, Action::Browse);
    act(&mut test, Action::Submit);
    assert_eq!(view(&test).phase, Phase::Editing);
    assert!(view(&test).status.contains("absolute folder path"));
    edit(&mut test, "/start/valid\u{fffd}name", "", "");
    let id = picker(&mut test, "/start/valid\u{fffd}name", 1);
    release_picker(&mut test);
    deliver(&mut test, pick_reply(&id, None));
}

#[test]
fn mount_ack_and_matching_event_gate_probe_and_cancellation() {
    let mut test = setup("/start");
    edit(&mut test, "src", "", "Name");
    deny(&mut test, mount(), "mount command denied");
    act(&mut test, Action::Submit);
    assert!(view(&test).status.contains("mount command denied"));
    assert_eq!(view(&test).phase, Phase::Editing);

    unit(&mut test, mount());
    act(&mut test, Action::Submit);
    act(&mut test, Action::Edit(draft("wrong", "", "Other")));
    act(&mut test, Action::Submit);
    act(&mut test, Action::OpenTerminal);
    act(&mut test, Action::LaunchAgent("codex".into()));
    deliver(&mut test, Event::HostFolderChanged("/elsewhere".into()));
    test.update(
        Actor {
            generation: None,
            ..actor()
        },
        root_ready(),
    )
    .unwrap();
    assert_eq!(view(&test).phase, Phase::Pending);
    deliver(
        &mut test,
        Event::FailedToChangeHostFolder(Some("mount error".into())),
    );
    assert!(view(&test).status.contains("mount error"));
    assert_eq!(view(&test).draft, draft("src", "", "Name"));

    unit(&mut test, mount());
    act(&mut test, Action::Submit);
    act(&mut test, Action::CancelDirectoryWork);
    let id = picker(&mut test, "/start/src", 1);
    deliver(&mut test, root_ready());
    assert_eq!(view(&test).phase, Phase::Browsing);
    release_picker(&mut test);
    deliver(&mut test, pick_reply(&id, None));
    expect_probe(&mut test, "/start/src", 2);
    act(&mut test, Action::Submit);
    let Some(Command::RunCommand(_, _, _, context, ..)) = &test.commands().last().unwrap().decoded
    else {
        panic!("expected probe")
    };
    let context = context.clone();
    release_probe(&mut test);
    act(&mut test, Action::CancelDirectoryWork);
    edit(&mut test, "alternate", "", "Other");
    deliver(&mut test, checked(context, "/late"));
    assert_eq!(view(&test).draft, draft("alternate", "", "Other"));
}

#[test]
fn real_probe_resolves_spaces_unicode_symlinks_and_literal_dash() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let real = root.join("héllo space ");
    fs::create_dir(&real).unwrap();
    fs::create_dir(root.join("-")).unwrap();
    fs::write(root.join("file"), "file").unwrap();
    symlink(&real, root.join("link")).unwrap();
    fs::create_dir(root.join("two\nlines")).unwrap();
    for (path, expected) in [
        (root.join("two\nlines"), Some(root.join("two\nlines"))),
        (root.join("link"), Some(real.clone())),
        (root.join("-"), Some(root.join("-"))),
        (real.clone(), Some(real)),
        (root.join("missing"), None),
        (root.join("file"), None),
    ] {
        let mut test = setup(root.to_str().unwrap());
        let relative = path.file_name().unwrap().to_str().unwrap();
        edit(&mut test, relative, "", "");
        submit(&mut test, path.to_str().unwrap());
        let Some(Command::RunCommand(argv, _, cwd, ..)) = &test.commands().last().unwrap().decoded
        else {
            panic!("missing emitted probe")
        };
        assert_eq!(cwd, Path::new("/host"));
        let [binary, args @ ..] = argv.as_slice() else {
            panic!("empty argv")
        };
        let output = process::Command::new(binary)
            .args(args)
            .current_dir(&root)
            .env_remove("HOME")
            .output()
            .unwrap();
        let result = CommandResult {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
            context: Default::default(),
        };
        let expected = expected.map(|path| {
            let metadata = fs::metadata(&path).unwrap();
            let identity = DirectoryIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            };
            (path.to_str().unwrap().to_owned(), identity)
        });
        let found = probe_root(&result).ok();
        assert_eq!(found.map(|(root, id)| (root.to_owned(), id)), expected);
        release_probe(&mut test);
        deliver(&mut test, Event::BeforeClose);
    }
    for malformed in [
        b"relative\n1 2\n".as_slice(),
        b"/truncated\n1 2\n[truncated]",
        b"/a/../b\n1 2\n",
        b"/bad\xff\n1 2\n",
        b"/a\0\n1 2\n",
        b"\n1 2\n",
        b"/a\n",
        b"/a\n1\n",
        b"/a\n1 2 3\n",
        b"/a\n-1 2\n",
        b"/a\n+1 2\n",
        b"/a\n1 \n",
        b"/a\n1 18446744073709551616\n",
    ] {
        let result = CommandResult {
            exit_code: Some(0),
            stdout: malformed.into(),
            stderr: vec![],
            context: Default::default(),
        };
        assert!(probe_root(&result).is_err());
    }
}

#[test]
fn failed_validation_and_skip_or_unload_prevent_late_registration() {
    for close in ["skip", "before-close", "unload"] {
        let mut test = setup("/start");
        let context = submit(&mut test, "/start");
        release_probe(&mut test);
        deliver(
            &mut test,
            Event::RunCommandResult(Some(1), vec![], vec![], context),
        );
        assert_eq!(view(&test).phase, Phase::Editing);
        assert!(view(&test).status.contains("Could not open"));

        expect_probe(&mut test, "/start", 2);
        act(&mut test, Action::Submit);
        let Some(Command::RunCommand(_, _, _, context, ..)) =
            &test.commands().last().unwrap().decoded
        else {
            panic!("expected probe")
        };
        let context = context.clone();
        if close == "skip" {
            unit(&mut test, Command::CloseSelf);
        }
        release_probe(&mut test);
        match close {
            "skip" => act(&mut test, Action::Skip),
            "before-close" => deliver(&mut test, Event::BeforeClose),
            _ => {
                test.call(Some(actor()), Operation::Unload).unwrap();
                test.verify().unwrap();
            },
        }
        assert_eq!(view(&test).phase, Phase::Closed);
        assert!(view(&test).project.is_none());
        if close != "unload" {
            deliver(&mut test, checked(context, "/late"));
        }
    }
    let mut test = setup("/start");
    unit(&mut test, Command::CloseSelf);
    act(&mut test, Action::Skip);
    assert_eq!(view(&test).phase, Phase::Closed);
}

#[test]
fn collision_incomplete_invalid_and_schema_errors_leave_draft_open() {
    for failure in ["collision", "incomplete", "invalid", "schema"] {
        let mut test = setup("/start");
        edit(&mut test, "src", "", "old");
        let context = submit(&mut test, "/start/src");
        if failure == "schema" {
            deny(&mut test, schema(), "schema denied");
        } else {
            define(&mut test);
            let result = match failure {
                "collision" => rows(&[("old", "/elsewhere", 9, 2)]),
                "incomplete" => DataRows {
                    truncated: true,
                    ..rows(&[])
                },
                _ => rows(&[("old", "/real", 9, 0)]),
            };
            fetch(&mut test, "old", "/real", result);
        }
        release_probe(&mut test);
        deliver(&mut test, checked(context, "/real"));
        let view = view(&test);
        assert_eq!(view.phase, Phase::Editing);
        assert_eq!(view.draft, draft("src", "", "old"));
        assert!(
            view.status.contains(match failure {
                "collision" => "already registered at /elsewhere",
                "invalid" => "missing revisions",
                _ => failure,
            }),
            "{}",
            view.status
        );
    }
}

#[test]
fn deterministic_reuse_preserves_rows_and_finish_or_skip_preserves_project() {
    for (name, expected, action) in [("", "a", Action::Finish), ("z", "z", Action::Skip)] {
        let mut test = setup("/start");
        edit(&mut test, "src", "", name);
        let context = submit(&mut test, "/start/src");
        define(&mut test);
        fetch(
            &mut test,
            name,
            "/real",
            rows(&[("z", "/real", 5, 10), ("a", "/real", 9, 7)]),
        );
        deny(
            &mut test,
            Command::GetAgentProviders,
            "provider unavailable",
        );
        release_probe(&mut test);
        deliver(&mut test, checked(context, "/real"));
        assert_eq!(view(&test).phase, Phase::LaunchChoice);
        assert_eq!(view(&test).project.unwrap().name, expected);
        assert!(view(&test).status.contains("provider unavailable"));
        unit(&mut test, Command::CloseSelf);
        act(&mut test, action);
        assert_eq!(view(&test).phase, Phase::Closed);
        assert_eq!(view(&test).project.unwrap().name, expected);
    }
}

#[test]
fn stored_symlink_root_reuses_project_for_blank_or_matching_name() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let real = base.join("real");
    let link = base.join("saved link");
    fs::create_dir(&real).unwrap();
    symlink(&real, &link).unwrap();
    let real = real.to_str().unwrap();
    let link = link.to_str().unwrap();

    for path in [real, link] {
        for name in ["", "custom"] {
            let mut test = setup(base.to_str().unwrap());
            edit(&mut test, path, "", name);
            let context = submit(&mut test, path);
            define(&mut test);
            fetch(&mut test, name, real, rows(&[("custom", link, 5, 7)]));
            expect_providers(&mut test);
            release_probe(&mut test);
            deliver(&mut test, checked(context, real));
            let view = view(&test);
            assert_eq!(view.phase, Phase::LaunchChoice);
            let project = view.project.unwrap();
            assert_eq!(project.name, "custom");
            assert_eq!(project.root, Path::new(real));
        }
    }
}

#[test]
fn paged_registry_reuses_physical_root_in_name_order() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let real = base.join("real");
    let link = base.join("saved link");
    fs::create_dir(&real).unwrap();
    symlink(&real, &link).unwrap();
    let real = real.to_str().unwrap();
    let link = link.to_str().unwrap();
    let other = base.to_str().unwrap();

    for (mut first, second, expected) in [
        (
            vec![("a", link, 5, 7), ("z", real, 9, 10)],
            ("other", other, 11, 1),
            "a",
        ),
        (vec![("z", real, 5, 7)], ("a", link, 9, 10), "a"),
        (vec![("other", other, 5, 7)], ("a", link, 9, 10), "a"),
        (vec![("z", real, 5, 7)], ("other", other, 9, 1), "z"),
    ] {
        let mut test = setup(real);
        let context = submit(&mut test, real);
        define(&mut test);
        let cursor = DataRowId::new(first.last().unwrap().2);
        let first_page = DataRows {
            truncated: true,
            next_cursor: Some(cursor),
            ..rows(&first)
        };
        fetch(&mut test, "", real, first_page);
        fetch_project_page(&mut test, cursor, rows(&[second]));
        first.push(second);
        test.expect(
            assert_registry(&first),
            TypedReply::DataApply(ApplyReport {
                per_mutation: vec![0],
                ..ApplyReport::default()
            }),
        )
        .unwrap();
        expect_providers(&mut test);
        release_probe(&mut test);
        deliver(&mut test, checked(context, real));
        let current = view(&test);
        assert_eq!(current.phase, Phase::LaunchChoice);
        let saved = current.project.unwrap();
        assert_eq!(saved.name, expected);
        assert_eq!(saved.root, Path::new(real));
        unit(&mut test, Command::CloseSelf);
        act(&mut test, Action::Finish);
        assert_eq!(view(&test).phase, Phase::Closed);
    }
}

#[test]
fn paged_registry_changed_between_fetches_keeps_draft_for_retry() {
    let mut test = setup("/work");
    edit(&mut test, "src", "", " ");
    let context = submit(&mut test, "/work/src");
    define(&mut test);
    // A writer swaps the matching root from a to b and replaces an unrelated row.
    // The mixed pages could neither select a coherent alias nor form a name-keyed registry.
    let first = [
        ("other", "/elsewhere", 1, 1),
        ("b", "/elsewhere", 2, 1),
        ("z", "/real", 3, 1),
    ];
    let second = [("a", "/elsewhere", 4, 2), ("other", "/elsewhere", 5, 1)];
    let cursor = DataRowId::new(3);
    fetch(
        &mut test,
        "",
        "/real",
        DataRows {
            truncated: true,
            next_cursor: Some(cursor),
            ..rows(&first)
        },
    );
    fetch_project_page(&mut test, cursor, rows(&second));
    deny(
        &mut test,
        assert_registry(&[first.as_slice(), second.as_slice()].concat()),
        "data conflict: the rows of `project` changed; reload and retry",
    );
    release_probe(&mut test);
    deliver(&mut test, checked(context, "/real"));
    let current = view(&test);
    assert_eq!(current.phase, Phase::Editing);
    assert_eq!(current.draft, draft("src", "", " "));
    assert_eq!(current.project, None);
    assert!(current.status.contains("The project registry changed"));
    assert!(current.status.contains("Submit again"));
}

#[test]
fn inferred_registration_requires_a_complete_guarded_registry() {
    use yinz_plugin_sdk::types::internal_ids::{DataRevision, DataRowId};

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let real = base.join("real");
    fs::create_dir(&real).unwrap();
    let real = real.to_str().unwrap();
    let other = base.to_str().unwrap();
    let cursor = DataRowId::new(5);
    for (first_cursor, incomplete) in [(None, true), (Some(cursor), true), (Some(cursor), false)] {
        let mut test = setup(real);
        let context = submit(&mut test, real);
        define(&mut test);
        fetch(
            &mut test,
            "",
            real,
            DataRows {
                truncated: true,
                next_cursor: first_cursor,
                ..rows(&[("other", other, 5, 7)])
            },
        );
        if let Some(after) = first_cursor {
            fetch_project_page(
                &mut test,
                after,
                DataRows {
                    truncated: incomplete,
                    next_cursor: incomplete.then_some(cursor),
                    ..rows(&[("next", other, 9, 10)])
                },
            );
        }
        if !incomplete {
            let mut put = projects::to_mutation(&projects::validate("real", real).unwrap());
            let Mutation::Put { expect_rev, .. } = &mut put else {
                panic!("expected put")
            };
            *expect_rev = Some(REV_ABSENT);
            deny(
                &mut test,
                Command::DataApply {
                    namespace: Some("shared:yinz".into()),
                    mutations: vec![
                        Mutation::AssertRows {
                            entity: "project".into(),
                            filter: Pred::not_null("root"),
                            rows: vec![
                                (cursor, DataRevision::new(7)),
                                (DataRowId::new(9), DataRevision::new(10)),
                            ],
                        },
                        put,
                    ],
                },
                "data conflict: a project was registered while checking roots",
            );
        }
        release_probe(&mut test);
        deliver(&mut test, checked(context, real));
        let view = view(&test);
        assert_eq!(view.phase, Phase::Editing);
        assert_eq!(view.draft, draft(real, "", ""));
        assert!(view.status.contains(if incomplete {
            "Enter a project name"
        } else {
            "data conflict"
        }));
    }
}

#[test]
fn alias_insert_uses_snapshot_guards_and_preserves_draft_on_conflict() {
    use yinz_plugin_sdk::types::internal_ids::{DataRevision, DataRowId};

    for conflict in [true, false] {
        let mut test = setup("/start");
        edit(&mut test, "/real", "", "Alias");
        let context = submit(&mut test, "/real");
        define(&mut test);
        fetch(
            &mut test,
            "Alias",
            "/real",
            rows(&[("original", "/real", 5, 7)]),
        );
        let mut put = projects::to_mutation(&projects::validate("Alias", "/real").unwrap());
        let Mutation::Put { expect_rev, .. } = &mut put else {
            panic!("expected put")
        };
        *expect_rev = Some(REV_ABSENT);
        let apply = Command::DataApply {
            namespace: Some("shared:yinz".into()),
            mutations: vec![
                Mutation::AssertRows {
                    entity: "project".into(),
                    filter: Pred::is_in("name", ["Alias"]),
                    rows: vec![],
                },
                Mutation::AssertRows {
                    entity: "project".into(),
                    filter: Pred::is_in("root", ["/real"]),
                    rows: vec![(DataRowId::new(5), DataRevision::new(7))],
                },
                put,
            ],
        };
        if conflict {
            deny(&mut test, apply, "data conflict: matching rows changed");
        } else {
            test.expect(
                apply,
                TypedReply::DataApply(ApplyReport {
                    rows_written: 1,
                    ids: vec![DataRowId::new(9)],
                    ..ApplyReport::default()
                }),
            )
            .unwrap();
            expect_providers(&mut test);
        }
        release_probe(&mut test);
        deliver(&mut test, checked(context, "/real"));
        if conflict {
            assert_eq!(view(&test).phase, Phase::Editing);
            assert_eq!(view(&test).draft, draft("/real", "", "Alias"));
            assert!(view(&test).status.contains("data conflict"));
        } else {
            assert_eq!(view(&test).project.unwrap().name, "Alias");
        }
    }
}

#[test]
fn create_checks_folder_and_subscription_before_dispatch() {
    let mut test = setup("/start");
    act(&mut test, Action::Select(Mode::Create));
    for folder in [" ", ".", "..", "a/b", "a\0b"] {
        edit(&mut test, "parent", folder, "new");
        act(&mut test, Action::Submit);
        assert!(view(&test).status.contains("single path component"));
    }
    edit(&mut test, "parent", "folder", "new");
    let context = submit(&mut test, "/start/parent");
    deny(
        &mut test,
        Command::Subscribe([EventType::CustomMessage].into()),
        "subscription denied",
    );
    release_probe(&mut test);
    deliver(&mut test, checked(context, "/parent"));
    assert_eq!(view(&test).draft, draft("parent", "folder", "new"));
    assert_eq!(view(&test).phase, Phase::Editing);
    assert!(view(&test).status.contains("subscription denied"));
}

#[test]
fn create_requires_a_matching_success_and_preserves_retained_directory_diagnostic() {
    for outcome in [
        "success",
        "failure",
        "different root",
        "different name",
        "skipped",
    ] {
        let mut test = setup("/start");
        act(&mut test, Action::Select(Mode::Create));
        edit(&mut test, "parent", "folder ", " New ");
        let context = submit(&mut test, "/start/parent");
        subscribe_agent(&mut test);
        define(&mut test);
        let id = agent(
            &mut test,
            AgentRequest::CreateProject {
                name: "New".into(),
                destination: "/parent/folder ".into(),
                parent: Some(PARENT),
            },
        );
        release_probe(&mut test);
        deliver(&mut test, checked(context, "/parent"));
        let ok = json!({"outcome":"ok", "project":{"name":"New","root":"/parent/folder "}});
        mismatches(&mut test, &id, &ok);
        assert!(view(&test).project.is_none());
        match outcome {
            "success" => {
                expect_providers(&mut test);
                deliver(&mut test, response(&id, ok));
                assert_eq!(
                    view(&test).project.unwrap().root,
                    Path::new("/parent/folder ")
                );
            },
            "failure" => {
                deliver(
                    &mut test,
                    response(
                        &id,
                        json!({"outcome":"failed", "message":"Git failed; kept /parent/folder "}),
                    ),
                );
                assert!(view(&test).status.contains("kept /parent/folder"));
                assert_eq!(view(&test).draft, draft("parent", "folder ", " New "));
                assert_eq!(view(&test).phase, Phase::Editing);
            },
            "different root" | "different name" => {
                let (name, root) = if outcome == "different root" {
                    ("New", "/other/folder ")
                } else {
                    ("Other project", "/parent/folder ")
                };
                deliver(
                    &mut test,
                    response(
                        &id,
                        json!({"outcome":"ok", "project":{"name": name, "root": root}}),
                    ),
                );
                let current = view(&test);
                assert!(
                    current.status.contains(&format!(
                        "created and registered project {name:?} at {root:?}"
                    )),
                    "{}",
                    current.status
                );
                assert_eq!(current.draft, draft("parent", "folder ", " New "));
                assert_eq!(current.phase, Phase::Editing);
                assert!(current.project.is_none());
                unit(&mut test, Command::CloseSelf);
                act(&mut test, Action::Skip);
                assert_eq!(view(&test).phase, Phase::Closed);
            },
            _ => {
                unit(&mut test, Command::CloseSelf);
                act(&mut test, Action::Skip);
                deliver(&mut test, response(&id, ok));
                assert_eq!(view(&test).phase, Phase::Closed);
                assert!(view(&test).project.is_none());
            },
        }
    }
}

#[test]
fn agent_success_closes_before_focus_and_ignores_duplicate_reply() {
    let mut test = enter_launch();
    let id = launch_agent(&mut test);
    let ok = json!({"outcome":"ok", "spawned":{"pane_id":"terminal_42"}});
    mismatches(&mut test, &id, &ok);
    act(&mut test, Action::OpenTerminal);
    act(&mut test, Action::LaunchAgent("codex".into()));
    close_and_focus(&mut test, 42);
    deliver(&mut test, response(&id, ok.clone()));
    deliver(&mut test, response(&id, ok));
    assert_eq!(view(&test).phase, Phase::Closed);
}

#[test]
fn skip_after_agent_dispatch_prevents_late_focus() {
    let mut test = enter_launch();
    let id = launch_agent(&mut test);
    unit(&mut test, Command::CloseSelf);
    act(&mut test, Action::Skip);
    let ok = json!({"outcome":"ok", "spawned":{"pane_id":"terminal_42"}});
    deliver(&mut test, response(&id, ok));
    assert_eq!(view(&test).phase, Phase::Closed);
    assert_eq!(view(&test).project.unwrap().name, "project");
}

fn failed_launch(message: &str, cleanup_pending: bool) -> Value {
    use yinz_plugin_sdk::types::agent::launch::{LaunchPhase, WorkerDisposition};

    json!({
        "outcome": "failed", "message": message,
        "launch": LaunchReceipt {
            version: 2,
            launch_id: "test-launch".into(),
            request_digest: "test-digest".into(),
            server_instance: "test-instance".into(),
            outcome: LaunchOutcome::Failed,
            phase: LaunchPhase::Finished,
            reason: None,
            process: ProcessState::NotStarted,
            resources: yinz_plugin_sdk::types::agent::launch::LaunchManifest {
                cleanup_pending,
                ..Default::default()
            },
            spawned: None,
            disposition: WorkerDisposition::Closed,
        },
    })
}

#[test]
fn agent_rejection_and_missing_subscription_keep_terminal_available() {
    for rejected in [true, false] {
        let mut test = enter_launch();
        if rejected {
            let id = launch_agent(&mut test);
            deliver(
                &mut test,
                response(&id, failed_launch("project registry is incomplete", false)),
            );
            assert!(view(&test)
                .status
                .contains("project registry is incomplete"));
        } else {
            deny(
                &mut test,
                Command::Subscribe([EventType::CustomMessage].into()),
                "subscription denied",
            );
            act(&mut test, Action::LaunchAgent("codex".into()));
            assert!(view(&test).status.contains("subscription denied"));
        }
        assert_eq!(view(&test).phase, Phase::LaunchChoice);
        deny(
            &mut test,
            Command::OpenTerminalNearPlugin(FileToOpen::new("/host/real")),
            "'OpenTerminalNearPlugin' requires 'OpenTerminalsOrPlugins'",
        );
        act(&mut test, Action::OpenTerminal);
        assert_eq!(view(&test).phase, Phase::LaunchChoice);
        shell(&mut test, Some(8));
        close_and_focus(&mut test, 8);
        act(&mut test, Action::OpenTerminal);
        assert_eq!(view(&test).phase, Phase::Closed);
    }
}

#[test]
fn ambiguous_results_block_repeated_launches_and_keep_finish_available() {
    for reply in [
        None,
        Some(json!({"outcome":"ok", "spawned":{"pane_id":"terminal_01"}})),
        Some(json!({"outcome":"failed", "message":"launch cleanup unconfirmed"})),
        Some(failed_launch("launch cleanup still pending", true)),
    ] {
        let mut test = enter_launch();
        if let Some(reply) = reply {
            let id = launch_agent(&mut test);
            deliver(&mut test, response(&id, reply));
        } else {
            shell(&mut test, None);
            act(&mut test, Action::OpenTerminal);
        }
        assert_eq!(view(&test).phase, Phase::LaunchUnconfirmed);
        assert!(view(&test).status.contains("Check existing panes"));
        act(&mut test, Action::OpenTerminal);
        act(&mut test, Action::LaunchAgent("codex".into()));
        assert_eq!(view(&test).project.unwrap().name, "project");
        unit(&mut test, Command::CloseSelf);
        act(&mut test, Action::Finish);
        assert_eq!(view(&test).phase, Phase::Closed);
    }
}

#[test]
fn confirmed_terminal_failure_keeps_every_launch_action_available() {
    let open = || Command::OpenTerminalNearPlugin(FileToOpen::new("/host/real"));
    let mut test = enter_launch();
    let reason =
        "command failed to start: the working directory is missing or is not a directory: /real";
    // A retry can fail again, and it can fail for another reason.
    for reason in [reason, reason, "command failed to start: exec format error"] {
        deny(&mut test, open(), reason);
        act(&mut test, Action::OpenTerminal);
        let current = view(&test);
        assert_eq!(current.phase, Phase::LaunchChoice);
        assert_eq!(
            current.status,
            format!("Could not open a terminal: {reason}")
        );
        assert_eq!(current.project.unwrap().name, "project");
    }
    let id = launch_agent(&mut test);
    deliver(
        &mut test,
        response(&id, failed_launch("agent process failed to start", false)),
    );
    assert_eq!(view(&test).phase, Phase::LaunchChoice);
    assert!(view(&test).status.contains("agent process failed to start"));
    shell(&mut test, Some(8));
    close_and_focus(&mut test, 8);
    act(&mut test, Action::OpenTerminal);
    assert_eq!(view(&test).phase, Phase::Closed);
}

#[test]
fn unreadable_terminal_reply_is_unconfirmed() {
    let mut test = enter_launch();
    test.expect_raw(
        protocol::encode_command(Command::OpenTerminalNearPlugin(FileToOpen::new(
            "/host/real",
        )))
        .unwrap(),
        Ok(json!({"Terminal": "eight"})),
    );
    act(&mut test, Action::OpenTerminal);
    assert_eq!(view(&test).phase, Phase::LaunchUnconfirmed);
    act(&mut test, Action::OpenTerminal);
    test.verify().unwrap();
}

#[test]
fn switching_mode_clears_only_the_validation_message_of_that_mode() {
    let other = |mode| match mode {
        Mode::Existing => Mode::Create,
        Mode::Create => Mode::Existing,
    };
    for mode in [Mode::Existing, Mode::Create] {
        for failure in ["missing folder", "folder check", "picker"] {
            let mut test = setup("/start");
            act(&mut test, Action::Select(mode));
            let directory = if failure == "missing folder" {
                " "
            } else {
                "src"
            };
            edit(&mut test, directory, "folder", "Name");
            match failure {
                "missing folder" => act(&mut test, Action::Submit),
                "picker" => {
                    let id = picker(&mut test, "/start/src", 1);
                    release_picker(&mut test);
                    deliver(
                        &mut test,
                        Event::PickResult(PickResult {
                            request_id: id,
                            result: Err("no picker".into()),
                        }),
                    );
                },
                _ => {
                    let context = submit(&mut test, "/start/src");
                    release_probe(&mut test);
                    deliver(
                        &mut test,
                        Event::RunCommandResult(Some(1), vec![], vec![], context),
                    );
                },
            }
            let status = view(&test).status;
            assert!(!status.is_empty());
            act(&mut test, Action::Select(mode));
            assert_eq!(view(&test).status, status, "reselecting keeps the message");
            act(&mut test, Action::Select(other(mode)));
            assert_eq!(view(&test).status, "", "{failure}");
            act(&mut test, Action::Select(mode));
            assert_eq!(view(&test).status, "");
            assert_eq!(view(&test).draft, draft(directory, "folder", "Name"));
        }
    }

    let mut test = setup("/start");
    act(&mut test, Action::Select(Mode::Create));
    edit(&mut test, "parent", "a/b", "");
    act(&mut test, Action::Submit);
    assert!(view(&test).status.contains("single path component"));
    act(&mut test, Action::Select(Mode::Existing));
    assert_eq!(view(&test).status, "");

    edit(&mut test, "src", "", "old");
    let context = submit(&mut test, "/start/src");
    define(&mut test);
    fetch(
        &mut test,
        "old",
        "/real",
        rows(&[("old", "/elsewhere", 9, 2)]),
    );
    release_probe(&mut test);
    deliver(&mut test, checked(context, "/real"));
    assert!(view(&test).status.contains("already registered"));
    act(&mut test, Action::Select(Mode::Create));
    assert_eq!(view(&test).status, "");
    assert_eq!(view(&test).draft, draft("parent", "a/b", ""));
}

fn create(test: &mut Test) -> String {
    act(test, Action::Select(Mode::Create));
    edit(test, "parent", "folder", "New");
    let context = submit(test, "/start/parent");
    assert!(!view(test).creating);
    assert!(!view(test).status.contains("Skip"));
    subscribe_agent(test);
    define(test);
    let id = agent(
        test,
        AgentRequest::CreateProject {
            name: "New".into(),
            destination: "/parent/folder".into(),
            parent: Some(PARENT),
        },
    );
    release_probe(test);
    deliver(test, checked(context, "/parent"));
    id
}

#[test]
fn reported_or_unconfirmed_creation_survives_a_mode_switch() {
    for reply in [
        json!({"outcome":"failed", "message":"Git failed; kept /parent/folder"}),
        json!({"outcome":"timed_out"}),
        json!({"outcome":"ok", "project": null}),
        json!({"outcome":"ok", "project":{"name":"Other","root":"/parent/folder"}}),
    ] {
        let mut test = setup("/start");
        let id = create(&mut test);
        deliver(&mut test, response(&id, reply));
        let status = view(&test).status;
        assert!(!status.is_empty());
        act(&mut test, Action::Select(Mode::Existing));
        assert_eq!(view(&test).status, status);
        // A later message about this mode's draft is an ordinary validation message again.
        edit(&mut test, " ", "", "");
        act(&mut test, Action::Submit);
        act(&mut test, Action::Select(Mode::Create));
        assert_eq!(view(&test).status, "");
    }
}

#[test]
fn pending_creation_says_where_a_late_result_appears() {
    let mut test = setup("/start");
    let id = create(&mut test);
    let current = view(&test);
    assert!(current.creating);
    assert_eq!(current.phase, Phase::Pending);
    for expected in [
        "may still finish after Skip",
        "/parent/folder",
        "yinz action project-list",
    ] {
        assert!(current.status.contains(expected), "{}", current.status);
    }
    unit(&mut test, Command::CloseSelf);
    act(&mut test, Action::Skip);
    assert_eq!(view(&test).phase, Phase::Closed);
    assert!(!view(&test).creating);
    let ok = json!({"outcome":"ok", "project":{"name":"New","root":"/parent/folder"}});
    deliver(&mut test, response(&id, ok));
    assert!(view(&test).project.is_none());

    let mut test = enter_launch();
    launch_agent(&mut test);
    assert!(!view(&test).creating);
}

#[test]
fn retired_provider_chooser_wizard_keeps_saved_project() {
    let mut test = enter_launch();
    let id = launch_agent(&mut test);
    deliver(
        &mut test,
        response(&id, failed_launch("Provider is unavailable", false)),
    );
    let state = view(&test);
    assert_eq!(state.phase, Phase::LaunchChoice);
    assert_eq!(state.project.unwrap().name, "project");
    assert!(state.status.contains("Provider is unavailable"));
}
