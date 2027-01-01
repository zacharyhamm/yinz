use super::client::WorkerRuntime as Runtime;
use super::*;
use crate::plugin_map::{PluginMap, RunningPlugin};
use crate::test_env::test_env;
use serde_json::json;
use std::collections::HashSet;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::input::layout::RunPluginLocation;
use yinz_types::pane_declaration::PaneDeclaration;
pub(crate) mod source_observation {
    use super::*;
    pub(crate) enum Phase<'a> {
        Ready(&'a mut Runtime),
        Initialized,
        Released,
    }

    type Hook = Arc<dyn Fn(u64, Phase<'_>) + Send + Sync>;
    static HOOKS: std::sync::LazyLock<Mutex<HashMap<std::path::PathBuf, Hook>>> =
        std::sync::LazyLock::new(Mutex::default);

    pub(crate) struct Observation(std::path::PathBuf);
    impl Drop for Observation {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().remove(&self.0);
        }
    }
    pub(crate) fn observe(
        path: &Path,
        hook: impl Fn(u64, Phase<'_>) + Send + Sync + 'static,
    ) -> Observation {
        HOOKS
            .lock()
            .unwrap()
            .insert(path.to_owned(), Arc::new(hook));
        Observation(path.to_owned())
    }
    pub(crate) fn report(path: &Path, generation: u64, phase: Phase<'_>) {
        let hook = HOOKS.lock().unwrap().get(path).cloned();
        if let Some(hook) = hook {
            hook(generation, phase);
        }
    }
}

fn env() -> PluginEnv {
    let mut env = test_env();
    env.plugin_config.path = "plugin.kdl".into();
    env.plugin_config.location = RunPluginLocation::File("plugin.kdl".into());
    env
}
/// The pane each builtin declares; every other builtin runs headless.
fn expected_builtin_pane(name: &str) -> PaneDeclaration {
    match name {
        "compact-bar" | "tab-bar" | "status-bar" | "strider" | "configuration"
        | "multiple-select" | "agent-exit" | "quit-confirmation" | "shared-test" => {
            PaneDeclaration::Always
        },
        "new-agent" => PaneDeclaration::Unless {
            key: "duplicate_focused".into(),
            value: "true".into(),
        },
        "file-finder"
        | "agent-service"
        | "project-store"
        | "link"
        | "context-menu"
        | "agent-policy"
        | "session-palette"
        | "layout-palette"
        | "plugin-palette"
        | "configuration-palette"
        | "web"
        | "host-command" => PaneDeclaration::None,
        other => panic!("{other} has no expected pane declaration; add it to this table"),
    }
}

#[test]
fn migrated_builtins_load_through_the_real_host_dispatcher() {
    let data = tempfile::tempdir().unwrap();
    yinz_runtime::builtin_generation::install(data.path()).unwrap();
    let installed = data.path().join("plugins/builtins");
    for &name in yinz_builtins::BUILTIN_PLUGIN_NAMES {
        let builtin = yinz_builtins::lookup(name).unwrap();
        assert_eq!(
            crate::builtin_sdk::pane_declaration(builtin.pane),
            expected_builtin_pane(name),
            "{name}"
        );
        for suffix in ["scm", "plugin.kdl", "integration.plugin.kdl"] {
            assert!(!installed.join(format!("{name}.{suffix}")).exists());
        }
        if name == "web" {
            for file in ["app.js", "login.js", "app.css", "manifest.webmanifest"] {
                let file = installed.join("web/static").join(file);
                assert!(file.is_file(), "missing {}", file.display());
            }
        }
    }
}

#[test]
fn retained_builtin_generation_excludes_scheme_sources() {
    use yinz_runtime::builtin_generation::{pin_session_generation, source_path};

    let data = tempfile::tempdir().unwrap();
    let root = data.path().canonicalize().unwrap();
    let tree = root.join("plugins/builtins");
    std::fs::create_dir_all(tree.join("web/static")).unwrap();
    let asset = tree.join("web/static/app.js");
    std::fs::write(&asset, "old").unwrap();
    let stale = tree.join("probe.scm");
    std::fs::write(&stale, "(error \"stale\")").unwrap();
    let _generation = pin_session_generation(&root).unwrap();
    let backup = root.join("backup");
    std::fs::rename(&tree, &backup).unwrap();
    std::fs::create_dir_all(tree.join("web/static")).unwrap();
    std::fs::write(&asset, "new").unwrap();
    assert_eq!(
        std::fs::read_to_string(source_path(&asset).unwrap()).unwrap(),
        "old"
    );
    assert!(!source_path(&stale).unwrap().exists());
    assert_eq!(
        std::fs::read_to_string(backup.join("probe.scm")).unwrap(),
        "(error \"stale\")"
    );
}

#[test]
fn callback_rejects_attachment_and_cancellation_before_decoding() {
    let mut env = env();
    let original = env.client_id;
    let generation = uuid::Uuid::from_u128(9);
    let actor = crate::ClientId::for_attachment(
        9,
        yinz_types::render_negotiation::AttachmentGeneration(*generation.as_bytes()),
    );
    let wire = json!({"Write":{"$yinz-bytes":"!"}});
    env.cancel.store(true, Ordering::Release);
    let reject = |env: &mut PluginEnv, context, message| {
        let owner = env.client_id;
        let error = dispatch(env, Some(context), None, wire.clone()).unwrap_err();
        assert_eq!(error.to_string(), message);
        assert!(!env.cancel_tripped.load(Ordering::Acquire));
        assert_eq!(env.client_id, owner);
    };
    reject(
        &mut env,
        Actor {
            id: 9,
            generation: Some("invalid".into()),
        },
        "invalid plugin callback context",
    );
    reject(
        &mut env,
        actor_context(actor),
        "unknown plugin acting attachment",
    );
    env.client_id = actor;
    let numeric = crate::ClientId::new(9);
    reject(
        &mut env,
        actor_context(numeric),
        "missing plugin acting attachment",
    );
    env.client_id = original;
    env.issued_actors.insert(crate::ClientId::new(8));
    reject(
        &mut env,
        actor_context(numeric),
        "missing plugin acting attachment",
    );
    env.issued_actors.insert(actor);
    reject(
        &mut env,
        Actor {
            id: 9,
            generation: Some(uuid::Uuid::from_u128(10).to_string()),
        },
        "unknown plugin acting attachment",
    );
    assert_eq!(
        dispatch(&mut env, Some(actor_context(actor)), None, wire.clone())
            .unwrap_err()
            .to_string(),
        CANCELLED_BY_HOST
    );
    assert!(env.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(env.client_id, original);

    let mut uncancelled = self::env();
    uncancelled.issued_actors.insert(actor);
    let original = uncancelled.client_id;
    let error = dispatch(&mut uncancelled, Some(actor_context(actor)), None, wire).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "invalid yinz command or arguments: decode command bytes: invalid binary payload base64"
    );
    assert!(!uncancelled.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(uncancelled.client_id, original);
}

// Keep the instruction queue under test control so no scheduled tick or
// permission wake can advance the guest between a call and its observation.
type Instructions = channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>;

fn controlled_env() -> (PluginEnv, Instructions) {
    let mut env = env();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(sender));
    (env, receiver)
}

pub(super) fn register_parent(process: PluginProcess) -> (PluginMap, Arc<Mutex<RunningPlugin>>) {
    let mut map = PluginMap::default();
    let id = process.env().plugin_id;
    let owner = process.env().owner_client_id;
    let subscriptions = process.env().subscriptions.clone();
    let running = Arc::new(Mutex::new(RunningPlugin::new(process, 5, 40)));
    assert!(map
        .insert(id, owner, running.clone(), subscriptions)
        .is_none());
    (map, running)
}

fn attachment(id: u32, generation: u8) -> crate::ClientId {
    crate::ClientId::for_attachment(
        id,
        yinz_types::render_negotiation::AttachmentGeneration([generation; 16]),
    )
}

/// Scoped to the canonical entry, including clones on the same executor.
pub(crate) mod describe_observation {
    use super::*;
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum Event {
        Initialized,
        CleanupAttempt(&'static str),
        Command(String),
        Finish(bool),
        Published,
        Inactive,
        Comparing(bool, bool),
        Matched,
        Registered,
        RegistrationSkipped,
        Interrupted,
        Disposed,
    }

    type Hook = Arc<dyn Fn(crate::ClientId, u64, bool, Event) + Send + Sync>;
    static HOOKS: std::sync::LazyLock<Mutex<HashMap<std::path::PathBuf, Hook>>> =
        std::sync::LazyLock::new(Mutex::default);

    pub(crate) struct Guard(std::path::PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().remove(&self.0);
        }
    }
    pub(crate) fn observe(
        path: &Path,
        hook: impl Fn(crate::ClientId, u64, bool, Event) + Send + Sync + 'static,
    ) -> Guard {
        assert!(HOOKS
            .lock()
            .unwrap()
            .insert(path.into(), Arc::new(hook))
            .is_none());
        Guard(path.into())
    }

    #[derive(Clone, Default)]
    pub(crate) struct Probe(Option<Arc<dyn Fn(Event) + Send + Sync>>);
    impl Probe {
        pub(crate) fn new(
            path: &Path,
            client: crate::ClientId,
            generation: u64,
            activity: Arc<Mutex<Activity>>,
        ) -> Self {
            let hook = HOOKS.lock().unwrap().get(path).cloned();
            Self(hook.map(|hook| {
                Arc::new(move |event| {
                    let running = lock_activity(&activity).call.is_some();
                    hook(client, generation, running, event);
                }) as _
            }))
        }
        pub(crate) fn record(&self, event: Event) {
            if let Some(hook) = &self.0 {
                hook(event);
            }
        }
    }
}

pub(super) fn assert_sites(
    w: &crate::reply_verifier::Witness,
    env: &PluginEnv,
    actors: &[crate::ClientId],
) {
    let report = w.snapshot();
    assert_eq!(report.checked.len(), actors.len(), "{report:?}");
    for (check, actor) in report.checked.iter().zip(actors) {
        assert_eq!(
            check.origin.site(),
            &crate::reply_verifier::Site {
                actor: *actor,
                ..crate::reply_verifier::Site::new(env)
            }
        );
    }
}

pub(crate) mod preparation_observation {
    use super::*;
    use crate::{ClientId, PluginId};
    use std::{path::PathBuf, sync::LazyLock};
    use yinz_bus::plugins::PluginInstanceId;
    use yinz_test_support::Watched;

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct ProcessId {
        pub plugin: PluginId,
        pub client: ClientId,
        pub instance: PluginInstanceId,
        pub generation: u64,
        pub path: Option<PathBuf>,
    }
    impl ProcessId {
        pub fn new(env: &PluginEnv, generation: u64) -> Self {
            Self {
                plugin: env.plugin_id,
                client: env.client_id,
                instance: env.instance_id,
                generation,
                path: env.resolved_source_path.clone(),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum Event {
        Loader {
            plugin: PluginId,
            client: ClientId,
            ticket: Option<u64>,
            scanned: Option<bool>,
            thread: ThreadId,
        },
        Consume(ProcessId, v::Role, PathBuf),
        Capability(u64, &'static str),
        Spawn(ProcessId, u64, String),
        Bound(u64, String),
    }

    pub(crate) type Trace = Watched<Vec<Event>>;
    static TRACES: LazyLock<Mutex<HashMap<PathBuf, Trace>>> = LazyLock::new(Mutex::default);
    pub(crate) struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            TRACES.lock().unwrap().remove(&self.0);
        }
    }
    pub(crate) fn observe(path: &Path, trace: Trace) -> Guard {
        assert!(TRACES.lock().unwrap().insert(path.into(), trace).is_none());
        Guard(path.into())
    }
    pub(crate) fn record(path: &Path, event: impl FnOnce() -> Event) {
        let trace = TRACES.lock().unwrap().get(path).cloned();
        if let Some(trace) = trace {
            trace.lock().push(event());
        }
    }
    pub(crate) fn capability(process: &PluginProcess, name: &'static str) {
        if let Some(path) = &process.env().resolved_source_path {
            record(path, || Event::Capability(process.generation(), name));
        }
    }
}

#[test]
fn builtin_sdk_pane_policy() {
    use crate::{builtin_sdk::Sdk, runner::Runner};

    let root = tempfile::tempdir().unwrap();
    let entry = root.path().join("source-free");
    let mut spec = super::peer::spec(&entry, "manifest-logs");
    let Recipe::Command { payload, .. } = &mut spec.recipe else {
        unreachable!()
    };
    payload.runner = Value::Null;
    let mut env = env();
    env.plugin_config.location = RunPluginLocation::File(root.path().join("plugin.kdl"));
    let mut process = PluginProcess::start(spec, env, Arc::default()).unwrap();
    for pane in [
        PaneDeclaration::Always,
        PaneDeclaration::None,
        expected_builtin_pane("new-agent"),
    ] {
        let sdk = Sdk {
            tag: "unused-fixture",
            pane: pane.clone(),
        };
        let input = sdk
            .read_entry(&process.env().plugin_config, [None, None], root.path())
            .unwrap();
        assert!(!input.path.exists());
        assert_eq!(
            sdk.prepare(input, false).unwrap().declaration,
            Some(pane.clone())
        );
        for (value, conditional) in [(None, true), (Some("true"), false), (Some("false"), true)] {
            let config = value
                .into_iter()
                .map(|value| ("duplicate_focused".into(), value.into()))
                .collect();
            let expected = match pane {
                PaneDeclaration::Always => true,
                PaneDeclaration::None => false,
                PaneDeclaration::Unless { .. } => conditional,
            };
            assert_eq!(sdk.pane_declared(&mut process, &config).unwrap(), expected);
        }
    }
    process.dispose_with_cleanup(false);
}

#[test]
fn close_guard_of_a_builtin_is_dropped_with_its_process() {
    use yinz_bus::screen::ScreenInstruction;
    let root = tempfile::tempdir().unwrap();
    let entry = root.path().join("source-free");
    let mut spec = super::peer::spec(&entry, "manifest-logs");
    let Recipe::Command { payload, .. } = &mut spec.recipe else {
        unreachable!()
    };
    payload.runner = Value::Null;
    let mut env = env();
    env.plugin_config.location = RunPluginLocation::File(root.path().join("plugin.kdl"));
    *env.permissions.lock().unwrap() = Some(HashSet::from([
        yinz_types::data::PermissionType::ChangeApplicationState,
    ]));
    let (to_screen, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let mut process = PluginProcess::start(spec, env, Arc::default()).unwrap();
    process.env_mut().builtin_sdk = true;
    let id = process.env().plugin_id;
    crate::yinz_exports::run_plugin_command(
        process.env_mut(),
        yinz_types::data::PluginCommand::SetPaneCloseGuard {
            pane_id: yinz_types::internal_ids::TerminalId::new(7),
            reason: Some("busy".into()),
        },
    )
    .unwrap();

    // Disposing twice drops the guards once.
    process.dispose_with_cleanup(false);
    process.dispose_with_cleanup(false);

    let mut set = vec![];
    let mut dropped = vec![];
    for (instruction, _) in screen.try_iter() {
        match instruction {
            ScreenInstruction::SetPaneCloseGuard {
                plugin_id,
                generation,
                ..
            } => set.push((plugin_id, generation)),
            ScreenInstruction::DropPaneCloseGuards {
                plugin_id,
                generation,
            } => dropped.push((plugin_id, generation)),
            _ => {},
        }
    }
    assert_eq!(set.len(), 1);
    assert_eq!(set[0].0, id);
    assert_eq!(dropped, set);
}

#[test]
fn input_layer_of_a_builtin_is_removed_before_its_replacement_sets_one() {
    use yinz_bus::ServerInstruction;
    use yinz_types::data::{InputLayer, PermissionType, PluginCommand};
    let root = tempfile::tempdir().unwrap();
    let (to_server, server) = channels::unbounded();
    let answers = std::thread::spawn(move || {
        let mut log = vec![];
        while let Ok((instruction, _)) = server.recv() {
            if let ServerInstruction::SetInputLayer {
                generation,
                layer,
                reply,
                ..
            } = instruction
            {
                log.push((generation, layer.is_some()));
                if let Some(reply) = reply {
                    reply.send(Ok(())).unwrap();
                }
            }
        }
        log
    });
    let start = || {
        let mut spec = super::peer::spec(&root.path().join("source-free"), "manifest-logs");
        let Recipe::Command { payload, .. } = &mut spec.recipe else {
            unreachable!()
        };
        payload.runner = Value::Null;
        let mut env = env();
        env.plugin_config.location = RunPluginLocation::File(root.path().join("plugin.kdl"));
        *env.permissions.lock().unwrap() = Some(HashSet::from([
            PermissionType::InterceptInput,
            PermissionType::RunActionsAsUser,
        ]));
        env.senders.to_server = Some(SenderWithContext::new(to_server.clone()));
        let mut process = PluginProcess::start(spec, env, Arc::default()).unwrap();
        process.env_mut().builtin_sdk = true;
        crate::yinz_exports::run_plugin_command(
            process.env_mut(),
            PluginCommand::SetInputLayer {
                layer: Some(InputLayer {
                    bindings: vec![],
                    swallow_unmatched: true,
                }),
            },
        )
        .unwrap();
        process
    };
    let mut generations = vec![];
    for _ in 0..2 {
        let mut process = start();
        generations.push(process.generation);
        // Disposing twice removes the layer once.
        process.dispose_with_cleanup(false);
        process.dispose_with_cleanup(false);
    }
    drop(to_server);

    let [old, new] = generations[..] else {
        unreachable!()
    };
    assert_ne!(old, new);
    assert_eq!(
        answers.join().unwrap(),
        [(old, true), (old, false), (new, true), (new, false)]
    );
}

#[test]
fn builtin_permission_cancellation_preserves_detached_owner_wait_in_same_drain() {
    use yinz_bus::ServerInstruction;

    let (mut env, _instructions) = controlled_env();
    let owner = attachment(1, 1);
    env.client_id = owner;
    env.owner_client_id = owner;
    env.surface = crate::plugin_panes::Surface::Headless;
    env.plugin_config.location =
        RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("new-agent"));
    let session = env.senders.session.clone();
    session.register_attachment(owner);
    let (server_tx, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(server_tx));
    let root = tempfile::tempdir().unwrap();
    let spec = RunnerSpec {
        path: root.path().join("sdk"),
        label: "sdk-permission-fixture".into(),
        required: &[],
        recipe: Recipe::Command {
            server_environment: std::env::vars_os,
            env: Default::default(),
            program: std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap().into(),
            args: vec!["deferred".into()],
            payload: client::runner::Payload {
                root: root.path().canonicalize().unwrap(),
                entry: None,
                runner: v::BUILTIN_PERMISSION_CANCELLATION.into(),
            },
        },
    };
    let mut process = PluginProcess::start(spec, env, Arc::default()).unwrap();
    process.env_mut().builtin_sdk = true;
    process.load(&BTreeMap::new(), false).unwrap();
    let stale = Event::CustomMessage("permission".into(), "stale".into());
    process
        .with_runtime(true, |callback| {
            session.retire_attachment(owner);
            callback
                .deliver(encode_for(&[], &stale, false, false)?)?
                .unwrap();
            Ok(())
        })
        .unwrap();
    process
        .update(&Event::CustomMessage(
            "permission".into(),
            "detached".into(),
        ))
        .unwrap();
    assert!(server.is_empty());
    process.tick().unwrap();
    let (ServerInstruction::CliPipeOutput(pipe, output), _) = server.try_recv().unwrap() else {
        panic!("expected the detached owner's permission continuation");
    };
    assert_eq!((pipe.as_str(), output.as_str()), ("permission", "detached"));
    assert!(server.is_empty());
    process.dispose_with_cleanup(false);
}

#[test]
fn cell_pixel_size_dispatch_uses_acting_client_without_permissions() {
    use yinz_bus::screen::ScreenInstruction;
    use yinz_types::pane_size::SizeInPixels;

    let mut env = env();
    let owner = env.client_id;
    let (sender, receiver) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let responder = std::thread::spawn(move || {
        for size in [
            Some(SizeInPixels {
                width: 9,
                height: 18,
            }),
            None,
        ] {
            let (instruction, _) = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            let ScreenInstruction::GetCellPixelSize {
                client_id,
                response_channel,
            } = instruction
            else {
                panic!("unexpected instruction: {instruction:?}");
            };
            assert_eq!(client_id, yinz_types::internal_ids::ClientId::new(9));
            response_channel.send(size).unwrap();
        }
    });
    for expected in [json!({"width": 9, "height": 18}), Value::Null] {
        let result = dispatch(
            &mut env,
            Some(actor_context(crate::ClientId::new(9))),
            None,
            json!("GetCellPixelSize"),
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(env.client_id, owner);
    }
    responder.join().unwrap();
}

#[test]
fn client_timezone_real_dispatch_selects_actor_and_preserves_server_local_offset() {
    const CHILD: &str = "YINZ_CLIENT_TIMEZONE_DISPATCH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "plugin_process::tests::client_timezone_real_dispatch_selects_actor_and_preserves_server_local_offset", "--nocapture"])
            .env(CHILD, "1").env("TZ", "UTC").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("timezone-dispatch-verified"));
        return;
    }

    use chrono::{Local, Offset, TimeZone};
    use yinz_bus::screen::ScreenInstruction;
    let mut env = env();
    let owner = env.client_id;
    let (sender, receiver) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let responder = std::thread::spawn(move || {
        while let Ok((instruction, _)) = receiver.recv() {
            let ScreenInstruction::GetClientTimezone {
                client_id,
                response_channel,
            } = instruction
            else {
                panic!("{instruction:?}")
            };
            let report = match client_id.get() {
                9 => Some("America/Chicago"),
                10 => Some("Asia/Kolkata"),
                _ => None,
            };
            response_channel
                .send(yinz_runtime::client_time::ClientTimeZone::from_client(
                    report,
                ))
                .unwrap();
        }
    });
    let mut call = |command: Value| {
        dispatch(
            &mut env,
            Some(actor_context(crate::ClientId::new(9))),
            None,
            command,
        )
    };
    assert_eq!(
        call(json!({"GetClientTimezone":{}})).unwrap(),
        "America/Chicago"
    );
    assert_eq!(
        call(json!({"GetClientTimezone":{"client_id":10}})).unwrap(),
        "Asia/Kolkata"
    );
    assert_eq!(
        call(json!({"GetClientTimezone":{"client_id":11}})).unwrap(),
        Value::Null
    );
    for (epoch, chicago) in [(1767225600000i64, -21600), (1782864000000, -18000)] {
        assert_eq!(
            call(json!({"GetLocalUtcOffset":{"epoch_ms":epoch,"client_id":9}})).unwrap(),
            chicago
        );
        assert_eq!(
            call(json!({"GetLocalUtcOffset":{"epoch_ms":epoch,"timezone":"Asia/Kolkata"}}))
                .unwrap(),
            19800
        );
        let local = Local
            .timestamp_millis_opt(epoch)
            .single()
            .unwrap()
            .offset()
            .fix()
            .local_minus_utc();
        assert_eq!(
            call(json!({"GetLocalUtcOffset":{"epoch_ms":epoch}})).unwrap(),
            local
        );
    }
    for payload in [
        json!({"epoch_ms":0,"client_id":11}),
        json!({"epoch_ms":0,"timezone":"invalid/zone"}),
        json!({"epoch_ms":i64::MAX,"client_id":9}),
    ] {
        assert_eq!(
            call(json!({"GetLocalUtcOffset":payload})).unwrap(),
            Value::Null
        );
    }
    assert!(format!(
        "{:#}",
        call(json!({"GetLocalUtcOffset":{"epoch_ms":0,"client_id":9,"timezone":"UTC"}}))
            .unwrap_err()
    )
    .contains("mutually exclusive"));
    let local_now = Local::now().offset().fix().local_minus_utc();
    assert_eq!(
        call(json!({"GetLocalUtcOffset":{"epoch_ms":i64::MAX}})).unwrap(),
        local_now
    );
    assert_eq!(env.client_id, owner);
    drop(env);
    responder.join().unwrap();
    println!("timezone-dispatch-verified");
}

#[test]
fn granted_cwd_queries_preserve_distinct_guest_path_projections() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::data::GetPaneCwdResponse;
    let mut env = env();
    env.plugin_id = yinz_types::internal_ids::PluginId::new(u32::MAX);
    env.client_id = u32::MAX.into();
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::ReadApplicationState]));
    for (bytes, cwd, initial) in [
        ("/work/雪".as_bytes(), "/work/雪", "/work/雪"),
        (&b"/work/\xff"[..], "", "/work/�"),
    ] {
        let path = std::path::PathBuf::from(OsString::from_vec(bytes.to_vec()));
        env.plugin_cwd = path.clone();
        let (sender, receiver) = channels::unbounded();
        env.senders.to_pty = Some(SenderWithContext::new(sender));
        let responder = std::thread::spawn(move || {
            for reply in [
                GetPaneCwdResponse::Ok(path),
                GetPaneCwdResponse::Err("gone".into()),
            ] {
                let (
                    PtyInstruction::GetPaneCwd {
                        response_channel, ..
                    },
                    _,
                ) = receiver.recv().unwrap()
                else {
                    panic!("expected cwd query")
                };
                response_channel.send(reply).unwrap();
            }
        });
        let query = json!({"GetPaneCwd":{"pane_id":{"Terminal":1}}});
        assert_eq!(dispatch(&mut env, None, None, query.clone()).unwrap(), cwd);
        assert_eq!(
            dispatch(&mut env, None, None, query)
                .unwrap_err()
                .to_string(),
            "gone"
        );
        assert_eq!(
            dispatch(&mut env, None, None, json!("GetPluginIds")).unwrap(),
            json!({
                "initial_cwd": initial, "plugin_id":u32::MAX, "client_id":u32::MAX, "yinz_pid":std::process::id(),
                "host_id":yinz_types::internal_ids::HostId::new("test-host"), "hostname":yinz_runtime::host_identity::host_display_name(),
                "max_session_name_bytes": yinz_runtime::consts::YINZ_SOCK_MAX_LENGTH.saturating_sub(crate::test_env::test_paths().socket_dir().to_path_buf().join("x").as_os_str().len())
            })
        );
        responder.join().unwrap();
    }
}

#[test]
fn raw_binary_replies_and_watch_event_keep_compact_wire() {
    use yinz_storage::{data_access::DataAccess, plugin_data_store::private_namespace};
    use yinz_types::{
        data::{
            ApplyReport, AttrDef, AttrKind, DataEntityInfo, DataRows, DataValue, EntityDef,
            FetchRequest, Mutation, Pred, WatchMode,
        },
        internal_ids::{DataRowId, DataWatchId},
    };

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("bytes.bin"), [0, 128, 255]).unwrap();
    let mut env = env();
    env.plugin_cwd = root.path().to_owned();
    env.data_access = Arc::new(DataAccess::sqlite(root.path()));
    assert!(!env.plugin_config.is_builtin());
    env.set_permissions([PermissionType::ReadFiles, PermissionType::PluginData].into());
    let generation = next_generation().unwrap();
    env.generation = Some(generation);
    let _mailbox = PluginReplies::new(generation);
    let plugin = crate::PluginId::new(42);
    let actor = crate::ClientId::new(8);
    env.plugin_id = plugin;
    env.client_id = actor;
    assert_ne!(actor, env.owner_client_id);
    let (send, observe) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(send));
    let call = |env: &mut PluginEnv, cmd: PluginCommand| {
        dispatch(env, None, None, serde_json::to_value(cmd).unwrap())
    };

    assert_eq!(
        call(
            &mut env,
            PluginCommand::FsRead {
                path: "/host/bytes.bin".into(),
                max_bytes: None,
                offset: None
            }
        )
        .unwrap(),
        json!({"$yinz-bytes": "AID/"}),
    );

    let own = env.data_owner.to_string();
    let own_namespace = private_namespace(&own);
    let foreign = "file:///foreign.scm";
    let shared = "file:///shared.scm";
    let shared_namespace = "shared:wire";
    let definition = |name, bytes| {
        EntityDef::new(name, 2)
            .attr(AttrDef::new("blob", AttrKind::Blob).default(DataValue::Blob(bytes)))
    };
    let own_def = definition("payloads", vec![0, 128, 255]);
    let foreign_def = definition("foreign_payloads", vec![255, 1]);
    let shared_def = definition("shared_payloads", vec![255, 128, 0]);
    call(
        &mut env,
        PluginCommand::DataDefineEntity {
            namespace: None,
            def: own_def.clone(),
            allow_destructive: false,
        },
    )
    .unwrap();
    let store = env.data_access.plugin_data();
    let foreign_namespace = private_namespace(foreign);
    store
        .define_entity(&foreign_namespace, foreign, &foreign_def, false)
        .unwrap();
    store
        .define_entity(shared_namespace, shared, &shared_def, false)
        .unwrap();
    assert_eq!(
        store.catalog(Some(&foreign_namespace)).unwrap(),
        [DataEntityInfo {
            namespace: foreign_namespace,
            owner_plugin: foreign.into(),
            def: foreign_def,
        }]
    );
    assert_eq!(store.catalog(None).unwrap().len(), 3);

    let expected_entry = |namespace: &str, owner: &str, def: &EntityDef, base64: &str| {
        let mut entry = json!({"namespace":namespace,"owner_plugin":owner,"def":def});
        entry["def"]["attrs"][0]["default"]["Blob"] = json!({"$yinz-bytes":base64});
        entry
    };
    let own_wire = expected_entry(&own_namespace, &own, &own_def, "AID/");
    let shared_wire = expected_entry(shared_namespace, shared, &shared_def, "/4AA");
    let catalog = |env: &mut PluginEnv, namespace: Option<&str>| {
        call(
            env,
            PluginCommand::DataCatalog {
                namespace: namespace.map(str::to_owned),
            },
        )
    };
    assert_eq!(catalog(&mut env, None).unwrap(), json!([own_wire]));
    let denied = catalog(&mut env, Some(shared_namespace)).unwrap_err();
    assert!(denied.is::<crate::response::GuestError>());
    assert!(denied
        .to_string()
        .contains("needs the SharedPluginData permission"));
    env.set_permissions(
        [
            PermissionType::ReadFiles,
            PermissionType::PluginData,
            PermissionType::SharedPluginData,
        ]
        .into(),
    );
    let mut entries = catalog(&mut env, None).unwrap().as_array().unwrap().clone();
    entries.sort_by(|a, b| a["def"]["name"].as_str().cmp(&b["def"]["name"].as_str()));
    assert_eq!(entries, [own_wire, shared_wire.clone()]);
    assert_eq!(
        catalog(&mut env, Some(shared_namespace)).unwrap(),
        json!([shared_wire])
    );

    let rows = [
        vec![0, 128, 255],
        vec![255, 128, 0],
        vec![128, 255, 0],
        vec![127, 0, 255],
    ];
    let markers = ["AID/", "/4AA", "gP8A", "fwD/"];
    let report: ApplyReport = serde_json::from_value(
        call(
            &mut env,
            PluginCommand::DataApply {
                namespace: None,
                mutations: rows
                    .iter()
                    .enumerate()
                    .map(|(index, bytes)| {
                        Mutation::put("payloads")
                            .uid(format!("row-{index}"))
                            .set("blob", DataValue::Blob(bytes.clone()))
                            .build()
                    })
                    .collect(),
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(report.rows_written, 4);
    let ids: [DataRowId; 4] = report.ids.try_into().unwrap();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    let page_wire = |start: usize| {
        json!({
            "columns": ["id","blob"], "truncated": true, "next_cursor": ids[start + 1],
            "rows": ([start, start + 1].map(|i| json!([{"Int":ids[i]}, {"Blob":{"$yinz-bytes":markers[i]}}]))),
        })
    };
    let request = FetchRequest::entity("payloads")
        .select(["id", "blob"])
        .limit(2);
    assert_eq!(
        call(
            &mut env,
            PluginCommand::DataFetch {
                request: request.clone()
            }
        )
        .unwrap(),
        page_wire(0)
    );
    let watch = call(
        &mut env,
        PluginCommand::DataWatch {
            request,
            mode: WatchMode::Rows,
        },
    )
    .unwrap();
    let watch_id: DataWatchId = serde_json::from_value(watch["watch_id"].clone()).unwrap();
    assert_eq!(watch, json!({"watch_id":watch_id, "rows":page_wire(0)}));
    assert_eq!(
        env.watch_generations.lock().unwrap().get(&watch_id),
        Some(&generation)
    );
    assert!(env
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::PluginDataChanged));

    let deletion = call(
        &mut env,
        PluginCommand::DataApply {
            namespace: None,
            mutations: vec![Mutation::delete("payloads", Pred::eq("id", ids[0]))],
        },
    )
    .unwrap();
    assert_eq!(deletion["rows_deleted"], 1);
    let instruction = observe.recv_timeout(Duration::from_secs(5)).unwrap().0;
    let PluginInstruction::PluginReply(recipient, client, recorded_generation, event, reply) =
        instruction
    else {
        panic!("expected a generation-scoped mailbox reply");
    };
    assert_eq!(
        (recipient, client, recorded_generation),
        (plugin, actor, generation)
    );
    assert_eq!(
        event,
        Event::PluginDataChanged {
            watch_id,
            truncated: true,
            rows: DataRows {
                columns: vec!["id".into(), "blob".into()],
                rows: [1, 2]
                    .into_iter()
                    .map(|i| vec![ids[i].into(), DataValue::Blob(rows[i].clone())])
                    .collect(),
                truncated: true,
                next_cursor: Some(ids[2]),
            },
        }
    );
    assert_eq!(reply.claim(), Some((actor, event.clone())));
    assert!(reply.claim().is_none());
    assert_eq!(
        crate::event::event_to_json(&event).unwrap(),
        json!({"PluginDataChanged": {
            "watch_id":watch_id, "rows":page_wire(1), "truncated":true,
        }})
    );
}

#[test]
fn raw_git_probe_reply_preserves_success_pending_and_error() {
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::data::{GetPaneGitProbeResponse, PaneGitProbe};

    const FAILURE: &str = "injected git probe failure: fixture host disappeared";
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    for (response, expected) in [
        (
            GetPaneGitProbeResponse::Ok(PaneGitProbe {
                host: "remote.example".into(),
                cwd: "/repo".into(),
                exit_code: Some(128),
                metadata: vec![0, 128, 255],
                config: vec![255, 128, 0],
            }),
            Ok(
                json!({"host":"remote.example", "cwd":"/repo", "exit_code":128,
            "metadata":{"$yinz-bytes":"AID/"}, "config":{"$yinz-bytes":"/4AA"}}),
            ),
        ),
        (GetPaneGitProbeResponse::Pending, Ok(Value::Null)),
        (GetPaneGitProbeResponse::Err(FAILURE.into()), Err(FAILURE)),
    ] {
        let deadline = Duration::from_secs(5);
        let (send, requests) = channels::unbounded();
        let (ready, started) = channels::bounded(1);
        env.senders.to_pty = Some(SenderWithContext::new(send));
        thread::scope(|scope| {
            let responder = scope.spawn(move || {
                ready.send_timeout((), deadline).unwrap();
                let PtyInstruction::GetPaneGitProbe {
                    pane_id,
                    cwd,
                    refresh_token,
                    response_channel,
                } = requests.recv_timeout(deadline).unwrap().0
                else {
                    panic!("expected Git probe instruction");
                };
                response_channel.send_timeout(response, deadline).unwrap();
                (pane_id, cwd, refresh_token)
            });
            started.recv_timeout(deadline).unwrap();
            let result = dispatch(
                &mut env,
                None,
                None,
                json!({"GetPaneGitProbe": {
                    "pane_id":{"Terminal":7}, "cwd":"/requested", "refresh_token":"refresh-1",
                }}),
            );
            env.senders.to_pty.take();
            assert_eq!(
                responder.join().unwrap(),
                (
                    "terminal_7".parse().unwrap(),
                    "/requested".into(),
                    Some("refresh-1".into())
                )
            );
            match expected {
                Ok(expected) => assert_eq!(result.unwrap(), expected),
                Err(expected) => {
                    let error = result.unwrap_err();
                    assert!(error.is::<crate::response::GuestError>(), "{error:#}");
                    assert_eq!(error.to_string(), expected);
                },
            }
        });
    }
}

use crate::response::GuestError;
use yinz_bus::{
    pty::{ClientTabIndexOrPaneId, PtyInstruction},
    screen::ScreenInstruction,
};
use yinz_types::{
    data::*,
    input::command::TerminalAction,
    internal_ids::{ProcessId, TabId, TerminalId},
};

const WAIT: Duration = Duration::from_secs(10);

fn actor() -> crate::ClientId {
    crate::ClientId::for_attachment(
        9,
        yinz_types::render_negotiation::AttachmentGeneration([7; 16]),
    )
}

fn callback(env: &mut PluginEnv, command: Value) -> Result<Value> {
    let owner = env.client_id;
    env.issued_actors.insert(actor());
    let result = dispatch(env, Some(actor_context(actor())), None, command);
    assert_eq!(env.client_id, owner);
    result
}

fn guest_failure(result: Result<Value>, message: &str) {
    let error = result.unwrap_err();
    assert!(error.is::<GuestError>(), "{error:#}");
    assert_eq!(format!("{error:#}"), message);
}

fn screen_call(
    env: &mut PluginEnv,
    command: Value,
    respond: impl FnOnce(ScreenInstruction) + Send,
) -> Result<Value> {
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    thread::scope(|scope| {
        let worker = scope.spawn(|| respond(rx.recv_timeout(WAIT).unwrap().0));
        let result = callback(env, command);
        worker.join().unwrap();
        assert!(rx.try_recv().is_err());
        result
    })
}

fn pty_call(
    env: &mut PluginEnv,
    command: Value,
    respond: impl FnOnce(PtyInstruction) + Send,
) -> Result<Value> {
    let (tx, rx) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(tx));
    thread::scope(|scope| {
        let worker = scope.spawn(|| respond(rx.recv_timeout(WAIT).unwrap().0));
        let result = callback(env, command);
        worker.join().unwrap();
        assert!(rx.try_recv().is_err());
        result
    })
}

#[test]
fn typed_dispatch_preserves_guest_and_dispatch_error_text() {
    let mut env = env();
    let command = json!({"GetPanePid":{"pane_id":{"Terminal":7}}});
    assert_eq!(
        callback(&mut env, command.clone()).unwrap_err().to_string(),
        r#"'GetPanePid' requires 'ReadApplicationState'; add "ReadApplicationState" to permissions in plugin.kdl and reload the plugin"#
    );
    env.set_permissions([PermissionType::ReadApplicationState].into());
    guest_failure(
        pty_call(&mut env, command, |instruction| {
            let PtyInstruction::GetPanePid {
                response_channel, ..
            } = instruction
            else {
                panic!()
            };
            response_channel
                .send(GetPanePidResponse::Err("pane gone".into()))
                .unwrap();
        }),
        "pane gone",
    );
    let error = screen_call(&mut env, json!("GetCellPixelSize"), |request| {
        let ScreenInstruction::GetCellPixelSize {
            response_channel, ..
        } = request
        else {
            panic!()
        };
        response_channel
            .send(Some(yinz_types::pane_size::SizeInPixels {
                width: 0,
                height: 12,
            }))
            .unwrap();
    })
    .unwrap_err();
    assert!(!error.is::<GuestError>());
    assert_eq!(
        format!("{error:#}"),
        "yinz command failed: Cell pixel dimensions must be nonzero"
    );
}

#[test]
fn pane_pid_preserves_signed_bits() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let result = pty_call(
        &mut env,
        json!({"GetPanePid":{"pane_id":{"Terminal":7}}}),
        |instruction| {
            let PtyInstruction::GetPanePid {
                pane_id,
                response_channel,
            } = instruction
            else {
                panic!()
            };
            assert_eq!(pane_id.to_string(), "terminal_7");
            response_channel
                .send(GetPanePidResponse::Ok(ProcessId::new(0x80000000)))
                .unwrap();
        },
    );
    assert_eq!(result.unwrap(), json!(-2147483648i64));
}

#[test]
fn running_command_preserves_ordered_pty_arguments() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let result = pty_call(
        &mut env,
        json!({"GetPaneRunningCommand":{"pane_id":{"Terminal":7}}}),
        |instruction| {
            let PtyInstruction::GetPaneRunningCommand {
                pane_id,
                response_channel,
            } = instruction
            else {
                panic!()
            };
            assert_eq!(pane_id.to_string(), "terminal_7");
            response_channel
                .send(GetPaneRunningCommandResponse::Ok(vec![
                    "/usr/bin/true".into(),
                    "--label".into(),
                    "two words".into(),
                    "last".into(),
                ]))
                .unwrap();
        },
    );
    assert_eq!(
        result.unwrap(),
        json!(["/usr/bin/true", "--label", "two words", "last"])
    );
}

#[test]
fn move_to_tab_returns_affected_id_or_null() {
    let mut env = env();
    env.set_permissions([PermissionType::ChangeApplicationState].into());
    for focus in [false, true] {
        for success in [true, false] {
            let result = screen_call(
                &mut env,
                json!({"BreakPanesToTabWithId":[[{"Terminal":7}],41,focus]}),
                |instruction| {
                    let ScreenInstruction::BreakPanesToTab {
                        pane_ids,
                        tab: yinz_bus::screen::TabTarget::Id(tab_id),
                        should_change_focus_to_target_tab,
                        client_id,
                        completion_tx: Some(mut done),
                    } = instruction
                    else {
                        panic!()
                    };
                    assert_eq!(client_id, actor());
                    assert_eq!(pane_ids, [PaneId::Terminal(TerminalId::new(7))]);
                    assert_eq!(tab_id, TabId::new(41));
                    assert_eq!(should_change_focus_to_target_tab, focus);
                    if success {
                        done.set_affected_tab_id(TabId::new(41));
                    }
                },
            )
            .unwrap();
            assert_eq!(result, if success { json!(41) } else { Value::Null });
        }
    }
}

fn scrollback(response: PaneScrollbackResponse) -> Result<Value> {
    let mut env = env();
    env.set_permissions([PermissionType::ReadPaneContents].into());
    screen_call(
        &mut env,
        json!({"GetPaneScrollback":{"pane_id":{"Terminal":7},"get_full_scrollback":true}}),
        |instruction| {
            let ScreenInstruction::GetPaneScrollback {
                pane_id,
                client_id,
                get_full_scrollback,
                response_channel,
            } = instruction
            else {
                panic!()
            };
            assert_eq!(client_id, actor());
            assert_eq!(pane_id.to_string(), "terminal_7");
            assert!(get_full_scrollback);
            response_channel.send(response).unwrap();
        },
    )
}

fn contents(column: usize) -> PaneContents {
    use yinz_types::position::Position;
    PaneContents {
        lines_above_viewport: vec!["before".into()],
        lines_below_viewport: vec!["after".into()],
        viewport: vec!["visible".into()],
        selected_text: Some(SelectedText {
            start: Position::new(-1, 2),
            end: Position {
                column: yinz_types::position::Column::new(column),
                ..Position::default()
            },
        }),
        cursor: Some((3, 0).into()),
        last_output_ms_ago: Some(yinz_types::units::ElapsedMillis::new(17)),
        is_scrolled: true,
    }
}

#[test]
fn scrollback_returns_literal_selection_and_cursor() {
    assert_eq!(
        scrollback(PaneScrollbackResponse::Ok(contents(6))).unwrap(),
        json!({"lines_above_viewport":["before"],"lines_below_viewport":["after"],"viewport":["visible"],"selected_text":{"start":{"line":-1,"column":2},"end":{"line":0,"column":6}},"cursor":[3,0],"last_output_ms_ago":17,"is_scrolled":true})
    );
}

#[test]
fn unrepresentable_scrollback_returns_null_and_preserves_errors() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        scrollback(PaneScrollbackResponse::Ok(contents(usize::MAX))).unwrap(),
        Value::Null
    );
    guest_failure(
        scrollback(PaneScrollbackResponse::Err("scrollback unavailable".into())),
        "scrollback unavailable",
    );
}

#[test]
fn dump_session_layout_preserves_literal_nullable_metadata_and_error() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    for layout_result in [
        Ok("layout { pane; }".into()),
        Err("layout unavailable".into()),
    ] {
        let success = layout_result.is_ok();
        let result = screen_call(
            &mut env,
            json!({"DumpSessionLayout":{"tab_index":null}}),
            |instruction| {
                let ScreenInstruction::DumpLayoutToPlugin {
                    response_channel,
                    tab_index: None,
                    ..
                } = instruction
                else {
                    panic!()
                };
                response_channel
                    .send(crate::DumpSessionLayoutResponse {
                        layout_result,
                        metadata: None,
                    })
                    .unwrap();
            },
        );
        if success {
            assert_eq!(
                result.unwrap(),
                json!({"layout":"layout { pane; }","metadata":null})
            );
        } else {
            guest_failure(result, "layout unavailable");
        }
    }
}

#[test]
fn layout_file_mutations_return_true_after_disk_effects() {
    let root = tempfile::tempdir().unwrap();
    let mut env = env();
    env.layout_dir = Some(root.path().canonicalize().unwrap());
    env.set_permissions(
        [
            PermissionType::ChangeApplicationState,
            PermissionType::RunCommands,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
        ]
        .into(),
    );
    let old = root.path().join("first.kdl");
    let new = root.path().join("second.kdl");
    assert_eq!(callback(&mut env,json!({"SaveLayout":{"layout_name":"first","layout_kdl":"layout {\n pane name=\"sample\"\n}\n","overwrite":false}})).unwrap(),json!(true));
    let saved = std::fs::read_to_string(&old).unwrap();
    assert!(saved.contains("sample"));
    assert_eq!(
        callback(
            &mut env,
            json!({"RenameLayout":{"old_layout_name":"first","new_layout_name":"second"}})
        )
        .unwrap(),
        json!(true)
    );
    assert!(!old.exists());
    assert_eq!(std::fs::read_to_string(&new).unwrap(), saved);
    env.set_permissions([PermissionType::ChangeApplicationState].into());
    assert_eq!(
        callback(&mut env, json!({"DeleteLayout":{"layout_name":"second"}})).unwrap(),
        json!(true)
    );
    assert!(!new.exists());
}

#[test]
fn last_save_returns_elapsed_milliseconds_or_null() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let now = || {
        u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
    };
    let past = now() - 12345;
    let (send, requests) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(send));
    let handler = thread::spawn(move || {
        for saved in [None, Some(past), Some(u64::MAX)] {
            let PluginInstruction::GetLastSessionSaveTime { response_channel } =
                requests.recv_timeout(WAIT).unwrap().0
            else {
                panic!()
            };
            response_channel.send(saved).unwrap();
        }
    });
    let mut query = || callback(&mut env, json!("CurrentSessionLastSavedTime")).unwrap();
    assert_eq!(query(), Value::Null);
    let lower = now() - past;
    let elapsed = query().as_u64().unwrap();
    assert!((lower..=now() - past).contains(&elapsed));
    assert_eq!(query(), json!(0));
    handler.join().unwrap();
}

#[test]
fn direct_fs_read_preserves_raw_bytes() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("bytes"), [0, 128, 255]).unwrap();
    let mut env = env();
    env.plugin_cwd = root.path().to_owned();
    env.set_permissions([PermissionType::ReadFiles].into());
    let command = PluginCommand::FsRead {
        path: "/host/bytes".into(),
        max_bytes: None,
        offset: None,
    };
    assert_eq!(
        run_plugin_command(&mut env, command).unwrap(),
        DecodedResponse::Bytes(vec![0, 128, 255])
    );
}

fn before_launch(env: &mut PluginEnv, command: &Value, permission: PermissionType) {
    let kind = command.as_object().unwrap().keys().next().unwrap();
    assert_eq!(
        callback(env, command.clone()).unwrap_err().to_string(),
        format!(
            r#"'{kind}' requires '{permission}'; add "{permission}" to permissions in plugin.kdl and reload the plugin"#
        )
    );
    if kind.ends_with("InNewTab") {
        assert_eq!(
            run_plugin_command(env, serde_json::from_value(command.clone()).unwrap())
                .unwrap()
                .expect_json(),
            json!({"pane_id":null,"tab_id":null})
        );
    }
    env.set_permissions([permission].into());
}

#[test]
fn command_new_tab_preparation_decline_is_bare_null() {
    let mut env = env();
    let root = tempfile::tempdir().unwrap();
    env.paths = private_paths(root.path());
    let path =
        yinz_agent_runtime::pi::pi_extension_path(&env.paths.agent_environment().xdg_data_dir);
    std::fs::create_dir_all(&path).unwrap();
    let command = json!({"OpenCommandPaneInNewTab":[{"path":"pi","args":["--extension",yinz_agent_runtime::pi::EXTENSION_ARGUMENT]},{}]});
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    before_launch(&mut env, &command, PermissionType::RunCommands);
    assert!(rx.try_recv().is_err());
    assert_eq!(callback(&mut env, command).unwrap(), Value::Null);
    let ScreenInstruction::PluginNotify { text, .. } = rx.try_recv().unwrap().0 else {
        panic!()
    };
    assert!(text.contains("Pi reporting"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn invalid_plugin_new_tab_returns_both_null_keys() {
    let mut env = env();
    let command = json!({"OpenPluginPaneInNewTab":{"plugin_url":"file:/unsupported.lua","configuration":{},"context":{}}});
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    before_launch(&mut env, &command, PermissionType::OpenTerminalsOrPlugins);
    assert_eq!(
        callback(&mut env, command).unwrap(),
        json!({"tab_id":null,"pane_id":null})
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn editor_new_tab_keeps_absent_pane_key() {
    let mut env = env();
    let command = json!({"OpenEditorPaneInNewTab":[{"path":"/host/input"},{}]});
    before_launch(&mut env, &command, PermissionType::OpenFiles);
    let result = screen_call(&mut env, command, |request| {
        let ScreenInstruction::NewTab(request) = request else {
            panic!("{request:?}")
        };
        let yinz_bus::screen::NewTabRequest {
            initial_panes: Some(panes),
            should_change_focus_to_new_tab: true,
            client_id: client,
            completion_tx: Some(mut done),
            ..
        } = *request
        else {
            panic!("{request:?}")
        };
        assert_eq!(client, actor());
        assert_eq!(panes.len(), 1);
        done.set_affected_tab_id(TabId::new(29));
    });
    assert_eq!(result.unwrap(), json!({"tab_id":29,"pane_id":null}));
}

#[test]
fn terminal_placement_returns_routed_identity_or_null() {
    for (editor, name, permission) in [
        (
            false,
            "OpenCommandPaneInPlaceOfPaneId",
            PermissionType::RunCommands,
        ),
        (
            true,
            "OpenEditPaneInPlaceOfPaneId",
            PermissionType::OpenFiles,
        ),
    ] {
        let mut env = env();
        let command = json!({(name):[{"Terminal":7},{"path":"/usr/bin/true"},true,{}]});
        before_launch(&mut env, &command, permission);
        for placed in [true, false] {
            let result = pty_call(&mut env, command.clone(), |request| {
                let PtyInstruction::SpawnInPlaceTerminal(
                    Some(action),
                    _,
                    _,
                    ClientTabIndexOrPaneId::PaneId(target),
                    Some(mut done),
                ) = request
                else {
                    panic!("{request:?}")
                };
                assert_eq!(target.to_string(), "terminal_7");
                assert_eq!(matches!(action, TerminalAction::OpenFile(_)), editor);
                if placed {
                    done.set_affected_pane_id(PaneId::Terminal(TerminalId::new(32)));
                }
            });
            assert_eq!(
                result.unwrap(),
                if placed {
                    json!({"Terminal":32})
                } else {
                    Value::Null
                }
            );
        }
    }
}

fn multipane_wire() -> Value {
    json!({"id":8,"children":[{"Terminal":7},{"Terminal":9}],"x":3,"y":4,"rows":18,"columns":90,"split":{"direction":"LeftRight","ratio":5000}})
}

fn missing_readback(create: bool) {
    use yinz_types::multipane::MultipaneOperation;
    let mut env = env();
    env.set_permissions(
        [
            PermissionType::ChangeApplicationState,
            PermissionType::OpenTerminalsOrPlugins,
        ]
        .into(),
    );
    let child = json!({"Plugin":{"url":"yinz:strider","configuration":{}}});
    let command = if create {
        json!({"CreateMultipane":{"children":[{"Existing":{"Terminal":7}},child],"placement":{"kind":"Dismissible","coordinates":{"x":{"Fixed":3},"y":{"Fixed":4},"width":{"Fixed":90},"height":{"Fixed":18}}},"split":{"direction":"LeftRight","ratio":5000},"focus":null}})
    } else {
        json!({"ReplaceMultipaneChild":{"id":8,"slot":1,"child":child}})
    };
    let (send, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(send));
    let (send, pty) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(send));
    let (send, plugins) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(send));
    let handler = thread::spawn(move || {
        let next = || {
            let ScreenInstruction::Multipane {
                operation,
                client_id,
                response,
            } = screen.recv_timeout(WAIT).unwrap().0
            else {
                panic!()
            };
            assert_eq!(client_id, actor());
            (operation, response)
        };
        if create {
            let (op, reply) = next();
            assert!(matches!(op, MultipaneOperation::Validate(_)));
            reply.send(Ok(None)).unwrap();
            let PtyInstruction::SpawnTerminal(_, _, _, true, _, Some(mut done), _) =
                pty.recv_timeout(WAIT).unwrap().0
            else {
                panic!()
            };
            done.set_affected_pane_id(PaneId::Terminal(TerminalId::new(9)));
        }
        let (op, reply) = next();
        if create {
            assert!(matches!(op, MultipaneOperation::Create { .. }));
        } else {
            assert!(matches!(op, MultipaneOperation::Get(_)));
        }
        reply
            .send(Ok(Some(serde_json::from_value(multipane_wire()).unwrap())))
            .unwrap();
        let PluginInstruction::LoadIntoSlot {
            slot, client_id, ..
        } = plugins.recv_timeout(WAIT).unwrap().0
        else {
            panic!()
        };
        assert_eq!(client_id, actor());
        assert_eq!(slot.to_string(), "terminal_9");
        let (op, reply) = next();
        assert!(matches!(op,MultipaneOperation::Get(id) if id.0==8));
        reply.send(Ok(None)).unwrap();
    });
    let result = callback(&mut env, command);
    handler.join().unwrap();
    assert_eq!(result.unwrap(), Value::Null);
}

#[test]
fn create_multipane_missing_readback_is_null() {
    missing_readback(true)
}
#[test]
fn replace_multipane_child_missing_readback_is_null() {
    missing_readback(false)
}

#[test]
fn update_multipane_returns_container_or_error() {
    use yinz_types::multipane::MultipaneOperation;
    let mut env = env();
    env.set_permissions([PermissionType::ChangeApplicationState].into());
    for exists in [true, false] {
        let result = screen_call(
            &mut env,
            json!({"UpdateMultipane":{"id":8,"coordinates":null,"split":null,"override_user_placement":false}}),
            |request| {
                let ScreenInstruction::Multipane {
                    operation: MultipaneOperation::Update(_),
                    response,
                    client_id,
                } = request
                else {
                    panic!()
                };
                assert_eq!(client_id, actor());
                response
                    .send(if exists {
                        Ok(Some(serde_json::from_value(multipane_wire()).unwrap()))
                    } else {
                        Err("missing".into())
                    })
                    .unwrap();
            },
        );
        if exists {
            assert_eq!(result.unwrap(), multipane_wire());
        } else {
            guest_failure(result, "missing");
        }
    }
}

fn private_paths(root: &Path) -> Arc<yinz_runtime::RuntimePaths> {
    Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root)).unwrap(),
    )
}

use yinz_storage::data_access::{DataAccess, PluginDataBackend};
use yinz_storage::plugin_data_store::private_namespace;

#[test]
fn shared_namespace_denial_and_conflict_keep_guest_text() {
    let root = tempfile::tempdir().unwrap();
    let mut env = env();
    env.data_access = Arc::new(DataAccess::sqlite(root.path()));
    env.set_permissions([PermissionType::PluginData].into());
    guest_failure(callback(&mut env,json!({"DataCatalog":{"namespace":"shared:other"}})),
        "reading or writing the shared namespace `shared:other` needs the SharedPluginData permission");
    let def = EntityDef::new("records", 1).attr(AttrDef::new("body", AttrKind::Text));
    run_plugin_command(
        &mut env,
        PluginCommand::DataDefineEntity {
            namespace: None,
            def,
            allow_destructive: false,
        },
    )
    .unwrap();
    let command = json!(PluginCommand::DataApply {
        namespace: None,
        mutations: vec![Mutation::put("records")
            .uid("one")
            .set("body", "first")
            .expect_absent()
            .build()]
    });
    callback(&mut env, command.clone()).unwrap();
    guest_failure(callback(&mut env,command),"data conflict: a row of `records` this write expected not to exist is already there; re-read it and decide again");
}

const TOO_LARGE: usize = 67_108_865;
// Only the initial fetch is oversized. Every refresh returns a distinct small
// value so registration is observable even after a failed response.
struct ReplyBackend {
    namespace: String,
    fetches: AtomicU64,
}
impl PluginDataBackend for ReplyBackend {
    fn fetch(&self, _: &str, request: &FetchRequest) -> Result<DataRows, DataError> {
        let n = self.fetches.fetch_add(1, Ordering::Relaxed);
        if n == 0 && request.entity == "missing" {
            return Err(DataError::Storage("initial fetch failed".into()));
        }
        let bytes = if n == 0 {
            vec![1; TOO_LARGE]
        } else {
            n.to_le_bytes().to_vec()
        };
        Ok(DataRows {
            columns: vec!["contents".into()],
            rows: vec![vec![DataValue::Blob(bytes)]],
            truncated: false,
            next_cursor: None,
        })
    }
    fn catalog(&self, _: Option<&str>) -> Result<Vec<DataEntityInfo>, DataError> {
        Ok(vec![DataEntityInfo {
            namespace: self.namespace.clone(),
            owner_plugin: "test".into(),
            def: EntityDef::new("records", 1).attr(
                AttrDef::new("contents", AttrKind::Blob)
                    .default(DataValue::Blob(vec![1; TOO_LARGE])),
            ),
        }])
    }
    fn count(&self, _: &str, _: &FetchRequest) -> Result<u64, DataError> {
        unreachable!()
    }
    fn define_entity(
        &self,
        _: &str,
        _: &str,
        _: &EntityDef,
        _: bool,
    ) -> Result<DataSchemaInfo, DataError> {
        unreachable!()
    }
    fn apply(&self, _: &str, _: &[Mutation]) -> Result<ApplyReport, DataError> {
        unreachable!()
    }
}

fn fresh_backend(env: &mut PluginEnv) {
    env.data_access = Arc::new(DataAccess::from_backend(Arc::new(ReplyBackend {
        namespace: private_namespace(env.data_owner.as_str()),
        fetches: AtomicU64::new(0),
    })));
}
fn watch_wire(entity: &str) -> Value {
    json!(PluginCommand::DataWatch {
        request: FetchRequest::entity(entity),
        mode: WatchMode::Rows
    })
}

fn assert_unregistered(env: &PluginEnv, entity: &str, subscribed: bool) {
    assert!(env.watch_generations.lock().unwrap().is_empty());
    assert_eq!(
        env.subscriptions
            .lock()
            .unwrap()
            .contains(&EventType::PluginDataChanged),
        subscribed
    );
    assert!(env
        .data_access
        .plugin_data()
        .refresh_watches(
            &private_namespace(env.data_owner.as_str()),
            &[entity.into()].into()
        )
        .unwrap()
        .is_empty());
}

#[test]
fn failed_watch_registration_keeps_store_generation_and_subscription_unchanged() {
    let mut env = env();
    env.set_permissions([PermissionType::PluginData].into());
    env.generation = Some(next_generation().unwrap());
    fresh_backend(&mut env);
    assert_unregistered(&env, "missing", false);
    guest_failure(
        callback(&mut env, watch_wire("missing")),
        "initial fetch failed",
    );
    assert_unregistered(&env, "missing", false);
}

fn finder_request(cwd: &Path, check: impl FnOnce(yinz_types::pick::PickRequest)) {
    let mut env = env();
    env.set_permissions([PermissionType::MessageAndLaunchOtherPlugins].into());
    let (tx, rx) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (tx, pty) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(tx));
    let wire = json!({"Pick":{"Start":{"request_id":"one","options":{"kind":"file","roots":null,"extensions":["pdf"],"timeoutMs":30000,"hidden":true}}}});
    let start = screen_call(&mut env, wire, |request| {
        let ScreenInstruction::GetFocusedPaneInfo {
            client_id,
            response_channel,
        } = request
        else {
            panic!()
        };
        assert_eq!(client_id, actor());
        response_channel
            .send(GetFocusedPaneInfoResponse::Ok {
                tab_id: TabId::new(0),
                pane_id: PaneId::Terminal(TerminalId::new(7)),
            })
            .unwrap();
        let PtyInstruction::GetPaneCwd {
            response_channel, ..
        } = pty.recv_timeout(WAIT).unwrap().0
        else {
            panic!()
        };
        response_channel
            .send(GetPaneCwdResponse::Ok(cwd.to_owned()))
            .unwrap();
    });
    assert_eq!(start.unwrap(), Value::Null);
    let PluginInstruction::Pick {
        command,
        cwd: focused,
        client_id,
        ..
    } = rx.try_recv().unwrap().0
    else {
        panic!()
    };
    assert_eq!(client_id, actor());
    assert_eq!(focused, cwd);
    crate::plugin_bridge::picker::with_open_picker(focused, command, check);
    assert_eq!(
        callback(
            &mut env,
            json!({"Pick":{"Cancel":{"request_id":"one","timeout":false}}})
        )
        .unwrap(),
        Value::Null
    );
    assert!(matches!(
        rx.try_recv().unwrap().0,
        PluginInstruction::Pick {
            command: yinz_types::pick::PickCommand::Cancel { .. },
            ..
        }
    ));
}

#[test]
fn picker_request_preserves_literal_options_cwd_and_nulls() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    assert_eq!(
        callback(&mut env, json!({"Pick":"Request"})).unwrap(),
        Value::Null
    );
    finder_request(Path::new("/work"), |request| {
        env.pick_request = Some(request);
        let expected = json!({"options":{"kind":"file","roots":null,"extensions":["pdf"],"timeoutMs":30000,"hidden":true},"cwd":"/work"});
        assert_eq!(
            callback(&mut env, json!({"Pick":"Request"})).unwrap(),
            expected
        );
    });
}

#[cfg(unix)]
#[test]
fn picker_request_non_utf8_cwd_keeps_guest_error() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let cwd = root
        .path()
        .join(std::ffi::OsStr::from_bytes(b"folder-\xff"));
    // Only the PTY reply needs the native bytes. APFS rejects this directory name.
    let wire = json!({"Pick":"Request"});
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    finder_request(&cwd, |request| {
        assert_eq!(request.cwd, cwd);
        env.pick_request = Some(request);
        let expected =
            "yinz's answer could not be serialized: path contains invalid UTF-8 characters";
        guest_failure(callback(&mut env, wire), expected);
    });
}

#[test]
fn invalid_commands_are_rejected_before_dispatch() {
    let mut env = env();
    assert!(dispatch(&mut env, None, None, json!({"Subscribe": ["NotAnEvent"]})).is_err());
    assert!(env.subscriptions.lock().unwrap().is_empty());
}

#[test]
fn notification_history_waits_for_a_busy_screen() {
    let mut env = env();
    env.set_permissions(HashSet::from([PermissionType::ReadApplicationState]));
    let (sender, receiver) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let (finished, completion) = std::sync::mpsc::channel();
    let screen = thread::spawn(move || {
        let (instruction, _) = receiver
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        let yinz_bus::screen::ScreenInstruction::ListNotifications { response_channel } =
            instruction
        else {
            panic!("expected notification history request");
        };
        // Reattachment can exceed the old 100ms deadline; the query must keep waiting.
        assert!(matches!(
            completion.recv_timeout(Duration::from_millis(250)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        response_channel.send(vec![]).unwrap();
    });
    let result = dispatch(&mut env, None, None, json!("ListNotifications"));
    let _ = finished.send(());
    screen.join().unwrap();
    assert_eq!(result.unwrap(), json!([]));
}

#[test]
fn callback_context_preserves_and_restores_the_acting_client() {
    let mut env = env();
    let numeric = crate::ClientId::new(9);
    let attached = crate::ClientId::for_attachment(
        9,
        yinz_types::render_negotiation::AttachmentGeneration([3; 16]),
    );
    let original = env.client_id;
    for (owner, requester) in [
        (original, numeric),
        (attached, numeric),
        (numeric, attached),
    ] {
        env.client_id = owner;
        if owner != original {
            env.issued_actors.insert(requester);
        }
        let mut call = |command| {
            let result = dispatch(&mut env, Some(actor_context(requester)), None, command);
            assert_eq!(env.client_id, owner);
            result
        };
        assert_eq!(call(json!("GetPluginIds")).unwrap()["client_id"], 9);
        assert!(call(json!({"Subscribe": ["invalid"]})).is_err());
        assert_eq!(
            call(json!({"RequestPluginPermissions": ["ReadFiles"]}))
                .unwrap_err()
                .to_string(),
            "missing plugin coordinator"
        );
        let error = call(json!({"FsRead":{"path":"/host/file","offset":null,"max_bytes":null}}))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("to permissions in plugin.kdl and reload the plugin"),
            "{error:#}"
        );
    }
}

/// A call that the client's departure ends early loses what the plugin would have saved, so the
/// rule is pinned here, without a clock.
#[test]
fn only_a_loaded_parent_may_outlast_its_client() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let activity = |departed: Option<u64>, loaded| Activity {
        call: None,
        departed: departed.map(at),
        loaded,
        grace: Duration::from_secs(3),
    };
    for (departed, loaded, call, now, overstayed) in [
        // The client is still here.
        (None, true, 0, 1000, false),
        (None, false, 0, 1000, false),
        // A call that ran when the client left has the grace from then on.
        (Some(10), true, 0, 12, false),
        (Some(10), true, 0, 13, true),
        // A cleanup hook that starts later has it from its own start.
        (Some(10), true, 100, 102, false),
        (Some(10), true, 100, 103, true),
        // A worker, or a parent that has not loaded, has none.
        (Some(10), false, 0, 10, true),
        (Some(10), false, 100, 100, true),
    ] {
        assert_eq!(
            activity(departed, loaded).overstayed(at(call), at(now)),
            overstayed,
            "{departed:?} {loaded} {call} {now}"
        );
    }
}
