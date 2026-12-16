use crate::background_worker::{
    tests::{Live, Step, Task, A_BYTES, BOTH, B_BYTES},
    Message,
};

use super::plugins::plugin_log_lines;
use crate::plugin_process::PluginProcess;
use crate::reply_verifier as rv;
use crate::test_env::test_env;
use std::sync::OnceLock;
use yinz_test_support::Watched;
use yinz_types::data::CommandType as Cmd;
use yinz_types::input::git_plugin::GitPlugin;
use yinz_types::input::layout::{RunPlugin, RunPluginLocation};
use yinz_types::input::plugins::PluginAliases;

struct Capture(Watched<Vec<String>>);
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        self.0.lock().push(record.args().to_string());
    }
    fn flush(&self) {}
}

#[test]
fn connected_repl_separates_stdout_and_queryable_diagnostics_on_success_and_failure() {
    use serde_json::{json, Value};
    use yinz_bus::{channels, ServerInstruction};
    use yinz_runtime::channels::SenderWithContext;
    use yinz_types::data::{PipeMessage, PipeSource, PluginTag};

    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    let capture = CAPTURE.get_or_init(|| Capture(Watched::new(Vec::new())));
    log::set_logger(capture).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut env = test_env();
    env.plugin_cwd = cwd.clone();
    env.plugin_config = yinz_config::plugins::PluginConfig::from_run_plugin(&RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new("repl")),
        ..Default::default()
    })
    .unwrap();
    let identity = env.log_identity();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(sender));
    let mut plugin = PluginProcess::new(
        "",
        &yinz_steel_builtins::asset_dir().join("repl.scm"),
        env,
        Default::default(),
    )
    .unwrap();
    let cases = [
        (
            r#"(display "visible") (yinz-log "success diagnostic") 42"#,
            "visible",
            "success diagnostic",
            None,
        ),
        (
            r#"(display "before failure") (yinz-log "eval diagnostic") (error "eval failed")"#,
            "before failure",
            "eval diagnostic",
            Some("eval failed"),
        ),
        (
            r#"(display "immediate") (yinz-then 0 (lambda (_) (display " queued") (yinz-log "queued diagnostic"))) (void)"#,
            "immediate queued",
            "queued diagnostic",
            None,
        ),
        (
            r#"(%async-enqueue %async-client #f (lambda () (display "poll output") (yinz-log "poll diagnostic") (error "poll failed")))"#,
            "poll output",
            "poll diagnostic",
            Some("poll failed"),
        ),
    ];
    for (source, stdout, diagnostic, error) in cases {
        plugin
            .pipe(&PipeMessage::new(
                PipeSource::Cli("repl-logs".into()),
                "__yinz_repl_eval",
                &Some(source.into()),
                &None,
                true,
            ))
            .unwrap();
        let (instruction, _) = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let ServerInstruction::CliPipeOutput(pipe, output) = instruction else {
            panic!("unexpected REPL response: {instruction:?}");
        };
        assert_eq!(pipe, "repl-logs");
        let reply: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(reply["output"], stdout);
        if let Some(error) = error {
            assert!(reply["error"].as_str().unwrap().contains(error), "{reply}");
        } else {
            assert!(reply.get("error").is_none(), "{reply}");
        }
        if diagnostic == "success diagnostic" {
            assert_eq!(reply["values"], json!(["42"]));
        }
        assert!(capture
            .0
            .get()
            .iter()
            .any(|line| line.contains(&identity) && line.ends_with(diagnostic)));
    }
    let log_dir = cwd.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_file = log_dir.join("yinz.log");
    std::fs::write(
        &log_file,
        capture.0.get().join("\n") + "\nunrelated diagnostic\n",
    )
    .unwrap();
    let env = test_env();
    let api = plugin_log_lines(&env, "yinz:repl", 100, &log_file).unwrap();
    for (_, stdout, diagnostic, _) in cases {
        assert!(api.contains(diagnostic), "{api}");
        assert!(!api.contains(stdout), "{api}");
    }
    assert!(!api.contains("unrelated"));
    let config = cwd.join("config.kdl");
    std::fs::write(&config, "").unwrap();
    let output = std::process::Command::new(std::env::var_os("YINZ_COMPILATION_WORKER").unwrap())
        .current_dir(&cwd)
        .env("TMPDIR", &cwd)
        .env("YINZ_SOCKET_DIR", cwd.join("no-sessions"))
        .env_remove("YINZ_SESSION_NAME")
        .args([
            "--config",
            config.to_str().unwrap(),
            "plugins",
            "log",
            "yinz:repl",
            "--lines",
            "100",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["output"], api);
    assert_eq!(reply["historical"], true);
}

#[test]
fn external_plugin_logs_are_isolated_through_cli_and_host() {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    let capture = CAPTURE.get_or_init(|| Capture(Watched::new(Vec::new())));
    log::set_logger(capture).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut aliases = PluginAliases::default();
    for label in ["first", "second"] {
        let folder = cwd.join(label);
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("main.scm");
        let source = format!(
            r#"
(yinz-log "{label} console")
(define (worker-failure event) (error "{label} worker exception"))
(yinz-register-workers (hash "task" (lambda (name payload)
  (define ids (yinz-command "GetPluginIds"))
  (unless (and (= (hash-ref ids "client_id") 1) (= (hash-ref ids "plugin_id") 1)) (error "bad task identity"))
  (yinz-register-worker-events worker-failure)
  (yinz-log "{label} worker"))))
"#
        );
        std::fs::write(&path, &source).unwrap();
        let location = RunPluginLocation::Git(GitPlugin {
            repo: format!("https://example.com/{label}.git"),
            entrypoint: "main.scm".into(),
            revision: None,
        });
        aliases.aliases.insert(
            label.into(),
            RunPlugin {
                location: location.clone(),
                ..Default::default()
            },
        );
        let mut env = test_env();
        env.plugin_cwd = cwd.clone();
        env.plugin_config.path = path.clone();
        env.plugin_config.location = location;
        env.resolved_source_path = Some(path.clone());
        let identity = env.log_identity();
        log::error!("{} attributed error", env.name());
        let mut worker_env = test_env();
        worker_env.plugin_config = env.plugin_config.clone();
        worker_env.plugin_cwd = env.plugin_cwd.clone();
        worker_env.resolved_source_path = env.resolved_source_path.clone();
        let task = Task::new();
        let w = task.owner.witness.clone();
        w.watch(&[Cmd::GetPluginIds]);
        let instance = worker_env.instance_id;
        let workers = &task.workers;
        let scope = task.owner.scope();
        workers
            .spawn(
                "task".into(),
                crate::steel::spec(source.as_str().into(), &path),
                worker_env,
                None,
            )
            .unwrap();
        drop(scope);
        let generation = workers.generations().unwrap()[0];
        workers
            .post("task", env.client_id, "job".into(), "".into())
            .unwrap();
        let client = env.client_id;
        let _plugin = PluginProcess::new(&source, &path, env, Default::default()).unwrap();
        capture.0.wait_until_described(
            "worker log",
            rv::remaining(std::time::Duration::from_secs(20)),
            |lines| {
                lines
                    .iter()
                    .any(|line| line.ends_with(&format!("{label} worker")))
                    .then_some(())
            },
            |lines| format!("{lines:#?}"),
        );
        workers.permissions(
            client,
            &yinz_types::data::Event::CustomMessage("fail".into(), "".into()),
        );
        capture.0.wait_until_described(
            "worker failure diagnostics",
            rv::remaining(std::time::Duration::from_secs(20)),
            |lines| {
                [
                    "Plugin worker task failed",
                    &format!("{label} worker exception"),
                    "main.scm:3",
                ]
                .iter()
                .all(|message| {
                    lines
                        .iter()
                        .any(|line| line.contains(&identity) && line.contains(message))
                })
                .then_some(())
            },
            |lines| format!("{lines:#?}"),
        );
        drop(task);
        let r = w.snapshot();
        r.clean();
        let o = r.one(Cmd::GetPluginIds, "Job");
        assert_eq!(
            (
                o.thread,
                o.site().generation,
                o.site().actor,
                o.site().instance
            ),
            (r.id("worker:task"), Some(generation), client, instance)
        );
    }
    let log_dir = cwd.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_file = log_dir.join("yinz.log");
    std::fs::write(
        &log_file,
        capture.0.get().join("\n") + "\nlegacy main.scm\n",
    )
    .unwrap();
    let config = cwd.join("config.kdl");
    std::fs::write(&config, "plugins { first repo=\"https://example.com/first.git\" entrypoint=\"main.scm\"; second repo=\"https://example.com/second.git\" entrypoint=\"main.scm\"; }\n").unwrap();
    let mut env = test_env();
    env.plugin_cwd = cwd.clone();
    *env.plugin_aliases.lock().unwrap() = aliases;
    for label in ["first", "second"] {
        for target in [label.to_owned(), format!("./{label}/main.scm")] {
            let api = plugin_log_lines(&env, &target, 100, &log_file).unwrap();
            for message in ["console", "worker"] {
                assert!(api.contains(&format!("{label} {message}")), "{api}");
            }
            for message in [
                "attributed error",
                "Plugin worker task failed",
                &format!("{label} worker exception"),
                "main.scm:3",
            ] {
                assert!(api.contains(message), "{api}");
            }
            assert!(
                !api.contains(if label == "first" { "second" } else { "first" }),
                "{api}"
            );
            assert!(!api.contains("legacy"));
            let output =
                std::process::Command::new(std::env::var_os("YINZ_COMPILATION_WORKER").unwrap())
                    .current_dir(&cwd)
                    .env("TMPDIR", &cwd)
                    .env("YINZ_SOCKET_DIR", cwd.join("no-sessions"))
                    .env_remove("YINZ_SESSION_NAME")
                    .args([
                        "--config",
                        config.to_str().unwrap(),
                        "plugins",
                        "log",
                        &target,
                        "--lines",
                        "100",
                        "--json",
                    ])
                    .output()
                    .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reply["output"], api);
            assert_eq!(reply["historical"], true);
            assert!(reply["runtime"].as_str().unwrap().contains("unknown"));
        }
    }
}

#[test]
fn file_alias_fallback_logs_match_through_cli_and_host() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let scripts = cwd.join("scripts");
    let data = cwd.join("data");
    let log_dir = cwd.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    for directory in [&scripts, &data.join("plugins"), &log_dir] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let mut aliases = PluginAliases::default();
    let mut entries = Vec::new();
    for (alias, name, path) in [
        ("script", "keys.scm", scripts.join("keys.scm")),
        ("local", "local.scm", cwd.join("local.scm")),
    ] {
        std::fs::write(&path, "source").unwrap();
        let (location, relative_path) =
            yinz_runtime::plugin_location::parse_plugin_location_with_relative(
                &format!("file:{name}"),
                Some(cwd.clone()),
            )
            .unwrap();
        entries.push(format!(
            "{} {alias} log",
            crate::plugin_authoring::LogIdentity::new(&location, &path, &cwd).marker()
        ));
        aliases.aliases.insert(
            alias.into(),
            RunPlugin {
                location,
                relative_path,
                ..Default::default()
            },
        );
    }
    let log_file = log_dir.join("yinz.log");
    std::fs::write(&log_file, entries.join("\n") + "\n").unwrap();
    let config = cwd.join("config.kdl");
    std::fs::write(&config, format!(
        "user_plugin_dir {:?}\nplugins {{ script location=\"file:keys.scm\"; local location=\"file:local.scm\"; }}\n",
        scripts.to_str().unwrap()
    )).unwrap();
    let mut env = test_env();
    env.plugin_cwd = cwd.clone();
    env.log_roots.lock().unwrap().user = Some(scripts);
    *env.plugin_aliases.lock().unwrap() = aliases;
    for (alias, expected) in ["script", "local"].into_iter().zip(entries) {
        let api = plugin_log_lines(&env, alias, 100, &log_file).unwrap();
        assert_eq!(api, expected + "\n");
        let output =
            std::process::Command::new(std::env::var_os("YINZ_COMPILATION_WORKER").unwrap())
                .current_dir(&cwd)
                .env("TMPDIR", &cwd)
                .env("YINZ_SOCKET_DIR", cwd.join("no-sessions"))
                .env_remove("YINZ_SESSION_NAME")
                .arg("--data-dir")
                .arg(&data)
                .arg("--config")
                .arg(&config)
                .args(["plugins", "log", alias, "--json"])
                .output()
                .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["output"], api);
        assert_eq!(reply["historical"], true);
        assert!(reply["runtime"].as_str().unwrap().contains("unknown"));
    }
}

#[test]
fn reply_verification_standalone_both_faults() {
    standalone(&rv::BOTH, false);
}

#[test]
fn standalone_unwind_collects_live_task_and_mismatch() {
    standalone(&[rv::Fault::Model], true);
}

fn standalone(faults: &[rv::Fault], unwind: bool) {
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("task.scm");
    let source = r#"
(yinz-register-workers (hash "task" (lambda (name payload)
 (define ids (yinz-command "GetPluginIds"))
 (when (and (= (hash-ref ids "plugin_id") 1) (= (hash-ref ids "client_id") 1))
  (yinz-post-plugin "standalone" "checked")))))"#;
    std::fs::write(&path, source).unwrap();
    for &f in faults {
        let mut env = test_env();
        env.plugin_config.path = path.clone();
        env.resolved_source_path = Some(path.clone());
        let client = env.client_id;
        let instance = env.instance_id;
        let (tx, rx) = unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let mut task = Task::new();
        let workers = &task.workers;
        env.workers = Some(workers.clone());
        let w = task.owner.witness.clone();
        w.inject(f, Cmd::GetPluginIds, |o| {
            o.at("Job") && o.role == "worker:task"
        });
        {
            let _scope = task.owner.scope();
            workers
                .spawn(
                    "task".into(),
                    crate::steel::spec(source.into(), &path),
                    env,
                    None,
                )
                .unwrap();
        }
        let generation = workers.generations().unwrap()[0];
        workers
            .post("task", client, "start".into(), "".into())
            .unwrap();
        let marker = |msg: &crate::PluginInstruction| {
            matches!(
                msg,
                crate::PluginInstruction::PluginEvent(p,c,0,yinz_types::data::Event::CustomMessage(n,b))
                    if *p == crate::PluginId::new(1) && *c == client && n == "standalone" && b == "checked"
            )
        };
        if unwind {
            // Both records can precede the host reply. Wait for the job to finish
            // so cancellation during unwind cannot interrupt the guest before Exit.
            let prior = task.owner.wait(|r| {
                r.first.is_some() && !r.checked.is_empty() && r.marked(r.id("worker:task"), "idle")
            });
            let worker = prior.id("worker:task");
            assert_eq!(prior.joined(worker), None);
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _task = task;
                std::panic::panic_any("unrelated task assertion")
            }))
            .unwrap_err();
            assert_eq!(
                *panic.downcast::<&str>().unwrap(),
                "unrelated task assertion"
            );
            let r = w.snapshot();
            r.completed();
            assert_eq!(r.first, prior.first);
            assert_eq!(r.joined(worker), Some(true));
            assert_eq!(r.joined(r.id("stop")), Some(true));
            assert!(r
                .events
                .iter()
                .any(|e| matches!(e, rv::Event::Send(t, "worker exit", true) if *t == worker)));
            continue;
        }
        let end = std::time::Instant::now() + rv::remaining(std::time::Duration::from_secs(10));
        while !marker(&rx.recv_deadline(end).unwrap().0) {}
        let panic =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(task))).unwrap_err();
        let r = w.snapshot();
        r.completed();
        let o = r.fault(f, panic);
        assert_eq!(
            (
                o.thread,
                o.site().generation,
                o.site().parent,
                o.site().instance,
                o.site().actor
            ),
            (
                r.id("worker:task"),
                Some(generation),
                Some(0),
                instance,
                client
            )
        );
        assert!(!rx.try_iter().any(|(msg, _)| marker(&msg)));
    }
}
use serde_json::{json, Value};
use yinz_bus::ServerInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{Event, PipeMessage, PipeSource, PluginTag};

type Inbox<T> = channels::Receiver<(T, yinz_types::diagnostics::ErrorContext)>;

fn capture() -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE.get_or_init(|| Capture(Watched::new(Vec::new())))
}

fn install_capture() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        log::set_logger(capture()).unwrap();
        log::set_max_level(log::LevelFilter::Debug);
    });
}

fn records(tag: &str) -> Vec<String> {
    std::mem::take(&mut *capture().0.lock())
        .into_iter()
        .filter(|line| !line.starts_with("startup: "))
        .map(|line| {
            assert!(!line.contains(['\r', '\n']));
            line.strip_prefix(tag)
                .expect("missing plugin source tag")
                .to_owned()
        })
        .collect()
}

struct Host {
    plugin: PluginProcess,
    tag: String,
    ticks: Inbox<crate::PluginInstruction>,
    server: Inbox<ServerInstruction>,
    dir: tempfile::TempDir,
    // Release the verifier after the plugin, including on unwind.
    direct: rv::Direct,
}

impl Host {
    fn start(source: &str, repl: bool) -> Self {
        Self::start_with(source, repl, None)
    }

    fn start_with(source: &str, repl: bool, peer: Option<&SteelPeer>) -> Self {
        Self::start_mode(source, repl, peer, false)
    }

    // Standalone display eligibility requires the negotiated compact encoding.
    fn compatible(source: &str, repl: bool) -> Self {
        Self::start_mode(source, repl, None, true)
    }

    fn start_mode(source: &str, repl: bool, peer: Option<&SteelPeer>, native: bool) -> Self {
        install_capture();
        let direct = rv::direct().expect("fresh direct owner");
        direct
            .witness()
            .watch(&[Cmd::CliPipeOutput, Cmd::UnblockCliPipeInput]);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let path = cwd.join("main.scm");
        std::fs::write(&path, source).unwrap();
        let mut env = test_env();
        env.plugin_cwd = cwd;
        if repl {
            env.plugin_config = yinz_config::plugins::PluginConfig::from_run_plugin(&RunPlugin {
                location: RunPluginLocation::Yinz(PluginTag::new("repl")),
                ..Default::default()
            })
            .unwrap();
        } else {
            env.plugin_config.path = path.clone();
            env.plugin_config.location = RunPluginLocation::File(path.clone());
        }
        let tag = format!(
            "{} [steel:{}] ",
            env.log_identity(),
            env.plugin_config.path.display()
        );
        let (tx, ticks) = channels::unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let (tx, server) = channels::unbounded();
        env.senders.to_server = Some(SenderWithContext::new(tx));
        env.senders.session.register_attachment(env.client_id);
        if let Some(peer) = peer {
            peer.configure(&mut env, &path);
        }
        env.owned_steel = native;
        let plugin = PluginProcess::new(source, &path, env, Default::default()).unwrap();
        Self {
            plugin,
            tag,
            ticks,
            server,
            dir,
            direct,
        }
    }

    fn logs(&self) -> Vec<String> {
        records(&self.tag)
    }

    fn eval(&mut self, source: &str) -> Value {
        let pipe = "repl-check";
        let witness = self.direct.witness();
        let before = witness.snapshot().checked.len();
        let generation = self.plugin.generation();
        let pending = self.plugin.env().input_pipes_to_unblock.clone();
        pending.lock().unwrap().clear();
        assert!(!self
            .plugin
            .pipe(&PipeMessage::new(
                PipeSource::Cli(pipe.into()),
                "__yinz_repl_eval",
                &Some(source.into()),
                &None,
                true
            ))
            .unwrap());
        let (ServerInstruction::CliPipeOutput(bound, text), _) = self.server.try_recv().unwrap()
        else {
            panic!("expected CLI output")
        };
        let report = witness.snapshot();
        let calls = &report.checked[before..];
        assert_eq!(calls.len(), 2);
        for (check, expected) in calls
            .iter()
            .zip([Cmd::CliPipeOutput, Cmd::UnblockCliPipeInput])
        {
            assert_eq!(check.origin.command, expected);
            assert_eq!(check.origin.callbacks, ["Pipe", "Repl(repl-check)"]);
            assert_eq!(check.origin.site().generation, Some(generation));
        }
        assert!(calls[0].origin.sequence < calls[1].origin.sequence);
        assert_eq!(bound, pipe);
        assert!(self.server.is_empty());
        assert_eq!(
            *pending.lock().unwrap(),
            [pipe.to_owned()].into_iter().collect()
        );
        assert_eq!(self.plugin.generation(), generation);
        serde_json::from_str(&text).unwrap()
    }

    fn quiet(&mut self, source: &str, value: &str) {
        let reply = self.eval(source);
        assert_eq!(reply, json!({"output":"","values":[value]}));
        assert!(self.logs().is_empty());
    }
}

#[test]
fn steel_palette_returns_redraw_and_separate_logs() {
    let mut host = Host::start(
        r#"(yinz-declare-pane)
(define palette-first #t)
(define (palette message)
  (unless (equal? (hash-ref message "type") "disconnect") (error "wrong message"))
  (if palette-first
    (begin (set! palette-first #f) (display "palette display") (yinz-log "palette log") #t)
    #f))
(define (render rows cols) "clean")"#,
        false,
    );
    assert!(host.plugin.pane_declared(&Default::default()).unwrap());
    host.plugin.load(&Default::default(), true).unwrap();
    host.plugin.tick().unwrap();
    let message = yinz_types::command_palette::Message::Disconnect;
    assert!(host.plugin.palette(&message).unwrap());
    assert_eq!(host.logs(), ["palette display", "palette log"]);
    assert_eq!(host.plugin.render(10, 80).unwrap(), b"clean");
    assert!(!host.plugin.palette(&message).unwrap());
    host.plugin.dispose_with_cleanup(true);
    assert!(host.logs().is_empty());
}

#[test]
fn unload_failure_keeps_captures_through_disposal() {
    let host = Host::start(
        r#"(define (unload)
        (display "unload display") (yinz-log "unload log") (error "unload broke"))"#,
        false,
    );
    let mut plugin = host.plugin;
    plugin.dispose_with_cleanup(true);
    drop(plugin);
    let lines = records(&host.tag);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[..2], ["unload display", "unload log"]);
    assert!(
        lines[2].starts_with("unload failed: ") && lines[2].contains("unload broke"),
        "{lines:?}"
    );
}

#[test]
fn module_and_timer_diagnostics_keep_physical_source_tags() {
    install_capture();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let path = cwd.join("line\nbreak.scm");
    let mut env = test_env();
    env.plugin_cwd = cwd.clone();
    env.plugin_config.location = RunPluginLocation::File(path.clone());
    env.plugin_config.path = path.clone();
    let tag = format!(
        "{} [steel:{}/line\\nbreak.scm] ",
        env.log_identity(),
        cwd.display()
    );
    let source = r#"(display "init display") (yinz-log "init log") (error "init broke")"#;
    std::fs::write(&path, source).unwrap();
    let error = PluginProcess::new(source, &path, env, Default::default())
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("init broke"));
    let lines = std::mem::take(&mut *capture().0.lock());
    let tagged: Vec<_> = lines.iter().filter_map(|s| s.strip_prefix(&tag)).collect();
    assert_eq!(tagged, ["init display", "init log"]);
    let decoy = cwd.join("other").join(path.file_name().unwrap());
    std::fs::create_dir(cwd.join("other")).unwrap();
    std::fs::write(&decoy, source).unwrap();
    let mut other = test_env();
    other.plugin_config.path = decoy.clone();
    other.plugin_config.location = RunPluginLocation::File(decoy);
    let log_dir = cwd.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    std::fs::create_dir_all(&log_dir).unwrap();
    let file = log_dir.join("yinz.log");
    std::fs::write(
        &file,
        format!("{}\n{} decoy\n", lines.join("\n"), other.log_identity()),
    )
    .unwrap();
    let url = url::Url::from_file_path(&path).unwrap();
    assert!(url.as_str().contains("%0A"));
    let env = test_env();
    env.plugin_aliases.lock().unwrap().aliases.insert(
        "wrapped".into(),
        RunPlugin {
            location: RunPluginLocation::File(path.clone()),
            ..Default::default()
        },
    );
    let config = cwd.join("config.kdl");
    std::fs::write(
        &config,
        format!("plugins {{ wrapped location=\"{url}\"; }}\n"),
    )
    .unwrap();
    for target in [url.as_str(), "wrapped"] {
        let logs = plugin_log_lines(&env, target, 100, &file).unwrap();
        assert!(
            logs.contains("init display") && logs.contains("init log") && !logs.contains("decoy")
        );
        let cli = std::process::Command::new(std::env::var_os("YINZ_COMPILATION_WORKER").unwrap())
            .current_dir(&cwd)
            .env("TMPDIR", &cwd)
            .env("YINZ_SOCKET_DIR", cwd.join("no-sessions"))
            .env_remove("YINZ_SESSION_NAME")
            .arg("--config")
            .arg(&config)
            .args(["plugins", "log", target, "--json"])
            .output()
            .unwrap();
        assert!(
            cli.status.success(),
            "{}",
            String::from_utf8_lossy(&cli.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&cli.stdout).unwrap()["output"],
            logs
        );
    }
    let mut host = Host::start(
        r#"(display "module") (yinz-log "module log")
      (define (update event) (display "timer") (yinz-log "timer log") (error "timer broke"))
      (define (render rows cols) (yinz-log "render log") "frame")"#,
        false,
    );
    assert_eq!(host.logs(), ["module", "module log"]);
    let error = host
        .plugin
        .update(&Event::Timer(yinz_types::units::FractionalSeconds::new(
            0.0,
        )))
        .unwrap_err();
    assert!(format!("{error:#}").contains("timer broke"));
    assert_eq!(host.logs(), ["timer", "timer log"]);
    assert_eq!(host.plugin.render(10, 80).unwrap(), b"frame");
    assert_eq!(host.logs(), ["render log"]);
}

fn all_bytes(text: &str, n: usize, byte: u8) {
    assert_eq!(text.len(), n);
    assert!(text.bytes().all(|b| b == byte));
}

#[test]
fn large_module_initialization_keeps_generation() {
    let mut host = Host::start(
        r#"(yinz-declare-pane)
(define (render rows cols) "clean")
(display (make-string 1048576 #\d))
(yinz-log (make-string 3145728 #\l))
(string->symbol (make-string 16252928 (integer->char 0)))"#,
        false,
    );
    let generation = host.plugin.generation();
    let lines = host.logs();
    assert_eq!(lines.len(), 2);
    all_bytes(&lines[0], 1048576, b'd');
    all_bytes(&lines[1], 3145728, b'l');
    assert!(host.plugin.pane_declared(&Default::default()).unwrap());
    host.plugin.load(&Default::default(), true).unwrap();
    assert_eq!(host.plugin.render(10, 80).unwrap(), b"clean");
    assert_eq!(host.plugin.generation(), generation);
    assert!(host.logs().is_empty());
}

const OUTPUT_ERROR: &str="reading Steel plugin output: result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";

fn load_fixture(a: usize, b: usize, x: usize, ch: &str) -> Host {
    load_with_prelude(a, b, x, ch, 0)
}

// Load and its initial render request now share a typed operation. Exercise
// the same limits across two operations by writing during actor entry too.
fn load_with_prelude(a: usize, b: usize, x: usize, ch: &str, prelude: usize) -> Host {
    Host::compatible(
        &format!(
            r#"(yinz-declare-pane)
(define runs 0)
(define enter yinz-async-enter)
(define armed #t)
(set! yinz-async-enter (lambda (actor)
 (when armed (set! armed #f) (display (make-string {prelude} {ch})))
 (enter actor)))
(define (load config)
 (display (make-string {a} {ch})) (yinz-log "load log") (set! runs (+ runs 1)))
(define original yinz-request-render)
(set! yinz-request-render (lambda ()
 (display (make-string {b} {ch})) (display (make-string {x} #\x))
 (yinz-log "arm log") (set! runs (+ runs 1)) (original)))
(define (update event) (display (make-string 16777216 #\f)) #t)
(define (render rows cols) (number->string runs))"#
        ),
        false,
    )
}

#[test]
fn steel_load_preserves_shared_display_budget() {
    for extra in [0, 1] {
        let mut host = load_fixture(8388608, 8388608 + extra, 0, r"#\p");
        let result = host.plugin.load(&Default::default(), true);
        let lines = host.logs();
        all_bytes(&lines[0], 16777216 - extra * 8388608, b'p');
        if extra == 0 {
            result.unwrap();
            assert_eq!(lines[1..], ["load log", "arm log"]);
        } else {
            assert!(format!("{:#}", result.unwrap_err()).contains("unable to write string to port"));
            assert_eq!(lines[1..], ["load log"]);
        }
        assert_eq!(
            host.plugin.render(10, 80).unwrap(),
            if extra == 0 { b"2" } else { b"1" }
        );
        assert!(host
            .plugin
            .update(&Event::Timer(yinz_types::units::FractionalSeconds::new(
                0.0
            )))
            .unwrap());
        all_bytes(&host.logs()[0], 16777216, b'f');
    }
    let mut host = load_with_prelude(1, 8388608, 0, r"#\p", 8388608);
    let error = host.plugin.load(&Default::default(), true).unwrap_err();
    assert!(format!("{error:#}").contains("unable to write string to port"));
    let lines = host.logs();
    all_bytes(&lines[0], 8388609, b'p');
    assert_eq!(lines[1..], ["load log"]);
    assert_eq!(host.plugin.render(10, 80).unwrap(), b"1");
    drop(host);

    let mut host = load_fixture(1, 2, 3, r"#\p");
    host.plugin.load(&Default::default(), true).unwrap();
    assert_eq!(host.logs(), ["pppxxx", "load log", "arm log"]);
}

#[test]
fn steel_load_preserves_grouped_output_limit() {
    for (prelude, a, b, x, fit) in [
        (0, 8388608, 8388602, 5, true),
        (0, 8388608, 8388603, 0, false),
        (0, 16777211, 1, 0, false),
        (8388608, 1, 8388601, 5, true),
        (8388608, 1, 8388602, 0, false),
    ] {
        let mut host = load_with_prelude(a, b, x, "(integer->char 0)", prelude);
        let generation = host.plugin.generation();
        let result = host.plugin.load(&Default::default(), true);
        let lines = host.logs();
        if fit {
            result.unwrap();
            all_bytes(&lines[0][..prelude + a + b], prelude + a + b, 0);
            assert_eq!(&lines[0][prelude + a + b..], "xxxxx");
            assert_eq!(lines[1..], ["load log", "arm log"]);
            assert!(
                matches!(host.ticks.try_recv().unwrap().0,crate::PluginInstruction::PluginTick(_,_,g) if g==generation)
            );
        } else {
            assert_eq!(format!("{:#}", result.unwrap_err()), OUTPUT_ERROR);
            assert_eq!(lines, ["load log", "arm log"]);
        }
        assert!(host.ticks.is_empty());
        assert_eq!(host.plugin.render(10, 80).unwrap(), b"2");
        assert!(host.logs().is_empty());
    }
}

#[test]
fn steel_update_preserves_output_limit() {
    let mut host = Host::compatible(
        r#"(yinz-declare-pane)
(define runs 0)
(define (update event)
 (set! runs (+ runs 1))
 (define n (hash-ref event "Timer"))
 (display (make-string (if (= n 0) 1 (if (= n 1) 16777210 16777211)) (integer->char 0)))
 (when (= n 1) (display "xxxxx"))
 (yinz-log "separate")
 (when (or (= n 0) (= n 3)) (error "primary"))
 #t)
(define (render rows cols) (number->string runs))"#,
        false,
    );
    let generation = host.plugin.generation();
    let mut control = String::new();
    for n in 0..=4 {
        let result = host
            .plugin
            .update(&Event::Timer(yinz_types::units::FractionalSeconds::new(
                if n == 4 { 1.0 } else { n as _ },
            )));
        let lines = host.logs();
        if n == 0 || n == 3 {
            let err = format!("{:#}", result.unwrap_err());
            assert!(
                err.contains("main.scm:") && err.contains("primary"),
                "{err}"
            );
            if n == 0 {
                control = err;
            } else {
                assert_eq!(err, control);
            }
        } else if n == 2 {
            assert_eq!(format!("{:#}", result.unwrap_err()), OUTPUT_ERROR);
        } else {
            assert!(result.unwrap());
        }
        match n {
            0 => assert_eq!(lines, ["\0", "separate"]),
            1 | 4 => {
                assert_eq!(lines.len(), 2);
                all_bytes(lines[0].strip_suffix("xxxxx").unwrap(), 16777210, 0);
                assert_eq!(lines[1], "separate");
            },
            _ => assert_eq!(lines, ["separate"]),
        }
        assert_eq!(
            host.plugin.render(10, 80).unwrap(),
            (n + 1).to_string().as_bytes()
        );
        assert_eq!(host.plugin.generation(), generation);
        assert!(host.logs().is_empty());
    }
}

#[test]
fn steel_output_limit_stops_batch() {
    for fit in [true, false] {
        let host = Host::compatible(
            &format!(
                r#"(yinz-declare-pane)
(define runs 0)
(define (update event)
 (set! runs (+ runs 1))
 (when (= runs 2) (display (make-string {} (integer->char 0))) (display "{}"))
 (yinz-log (number->string runs)) #t)
(define (render rows cols) (yinz-log "render") "frame")"#,
                if fit { 16777210 } else { 16777211 },
                if fit { "xxxxx" } else { "" }
            ),
            false,
        );
        let mut plugin = crate::plugin_map::RunningPlugin::new(host.plugin, 10, 80);
        let env = plugin.env();
        let id = env.plugin_id;
        let client = env.client_id;
        let senders = env.senders.clone();
        let mut assets = vec![];
        let apply = |plugin: &mut crate::plugin_map::RunningPlugin, assets: &mut Vec<_>| {
            crate::plugin_bridge::apply_events_to_plugin(
                id,
                &[client],
                plugin,
                &vec![
                    (
                        client,
                        Event::Timer(yinz_types::units::FractionalSeconds::new(0.0)),
                        crate::plugin_process::EventAdmission::Standard
                    );
                    3
                ],
                assets,
                senders.clone(),
            )
        };
        let result = apply(&mut plugin, &mut assets);
        let lines = records(&host.tag);
        assert_eq!(plugin.failed, !fit);
        assert_eq!(plugin.is_unavailable(), !fit);
        if fit {
            result.unwrap();
            assert_eq!(lines[0], "1");
            all_bytes(lines[1].strip_suffix("xxxxx").unwrap(), 16777210, 0);
            assert_eq!(lines[2..], ["2", "3", "render"]);
            assert_eq!(assets.len(), 1);
            assert_eq!(assets[0].bytes, b"frame");
        } else {
            assert_eq!(
                format!("{:#}", result.unwrap_err()),
                format!("Failed to apply event to plugin {id}: {OUTPUT_ERROR}")
            );
            assert_eq!(lines, ["1", "2"]);
            apply(&mut plugin, &mut assets).unwrap();
            assert!(assets.is_empty() && records(&host.tag).is_empty());
        }
    }
}

const WORKER_LIMIT:&str="result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";
const IPC_LIMIT: &str = "REPL reply exceeds the 64 MiB IPC limit";

#[test]
fn connected_repl_keeps_eval_after_unsent_poll() {
    use yinz_plugin_protocol::frame::FrameError;

    fn reserve_error() -> anyhow::Error {
        let cause = Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err();
        anyhow::Error::new(FrameError::EncodeReserve(cause)).context("serialize Steel worker frame")
    }

    let mut host = Host::start("(define runs 0)", true);
    let generation = host.plugin.generation();
    for (last, values, runs) in [
        ("42", json!(["42"]), "1"),
        (r#"(error "eval failed")"#, json!([]), "2"),
    ] {
        // The transport test injects the reservation fault in the codec. Here
        // reproduce its outer error without sending Poll to the live worker.
        host.plugin.next_repl_poll = Some(|_, _| Err(reserve_error()));
        let reply = host.eval(&format!(
            r#"(begin (set! runs (+ runs 1)) (display "kept") (yinz-log "diagnostic") {last})"#
        ));
        assert_eq!(
            reply,
            json!({"values":values, "output":"kept", "error":format!("{:#}", reserve_error())})
        );
        assert_eq!(host.logs(), ["diagnostic"]);
        host.quiet("runs", runs);
        assert_eq!(host.plugin.generation(), generation);
    }
}

#[test]
fn connected_repl_propagates_worker_loss_before_poll() {
    let mut host = Host::start("", true);
    host.plugin.next_repl_poll = Some(|worker, entry| {
        worker.interruption_handle().interrupt();
        let result = worker.acting(entry).repl_poll();
        assert!(worker.failed());
        result
    });
    let message = PipeMessage::new(
        PipeSource::Cli("repl-check".into()),
        "__yinz_repl_eval",
        &Some(r#"(begin (yinz-log "before loss") 42)"#.into()),
        &None,
        true,
    );
    assert!(host.plugin.pipe(&message).is_err());
    assert!(host.server.is_empty());
    let pending = &host.plugin.env().input_pipes_to_unblock;
    assert!(pending.lock().unwrap().is_empty());
    assert_eq!(host.logs(), ["before loss"]);
}

#[test]
fn connected_repl_combined_overflow_recovers() {
    let mut host = Host::start("(define runs 0)", true);
    for (i, failure) in ["42", r#"(error "eval failed")"#].into_iter().enumerate() {
        let reply = host.eval(&format!(
            r#"(begin
          (display (make-string 6291456 (integer->char 0)))
          (%async-enqueue %async-client #f (lambda ()
             (set! runs (+ runs 1)) (display (make-string 6291456 (integer->char 0)))))
          {failure})"#
        ));
        assert_eq!(reply, json!({"values":[],"output":"","error":IPC_LIMIT}));
        assert!(host.logs().is_empty());
        host.quiet("runs", &(i + 1).to_string());
    }
}

#[test]
fn connected_repl_preserves_legacy_replies() {
    let mut host = Host::compatible(
        r#"(define runs 0)
(define (huge) (display (make-string 16777216 (integer->char 0))))
(define (fail) (error "poll-failed"))
(define (schedule large)
  (%async-enqueue %async-client #f (lambda ()
    (set! runs (+ runs 1))
    (if large (huge) (display "poll-ok"))
    (yinz-log "poll diagnostic") (fail))))"#,
        true,
    );
    let reply = host.eval(
        r#"(begin (display "kept") (%async-enqueue %async-client #f
     (lambda () (set! runs (+ runs 1)) (huge))) 42)"#,
    );
    assert_eq!(reply, json!({"values":["42"],"output":"kept"}));
    host.quiet("runs", "1");
    let mut control = Value::Null;
    for (i, expr) in [
        "(begin (schedule #f) 42)",
        "(begin (schedule #f) (huge) 42)",
        r#"(begin (schedule #f) (huge) (error "eval failure"))"#,
        r#"(begin (schedule #t) (display "kept") 42)"#,
    ]
    .into_iter()
    .enumerate()
    {
        let reply = host.eval(expr);
        assert_eq!(
            reply["values"],
            if i == 0 || i == 3 {
                json!(["42"])
            } else {
                json!([])
            }
        );
        assert_eq!(reply["output"], if i == 3 { "kept" } else { "poll-ok" });
        if i == 0 {
            control = reply["error"].clone();
            let text = control.as_str().unwrap();
            assert!(
                text.contains("poll-failed") && text.contains("main.scm:"),
                "{text}"
            );
        }
        assert_eq!(reply["error"], control);
        assert_eq!(host.logs(), ["poll diagnostic"]);
        host.quiet("runs", &(i + 2).to_string());
    }
    let reply=host.eval(r#"(begin (set! runs (+ runs 1)) (display "hidden") (string->symbol (make-string 16777216 (integer->char 0))))"#);
    assert_eq!(reply, json!({"values":[],"output":"","error":WORKER_LIMIT}));
    host.quiet("runs", "6");
    let reply = host.eval(
        r#"(begin (%async-enqueue %async-client #f (lambda () (display "poll-only")))
        (huge) (error "kept failure"))"#,
    );
    assert_eq!(reply["output"], "poll-only");
    assert!(reply["error"].as_str().unwrap().contains("kept failure"));
    host.quiet("runs", "6");

    let setup=host.eval(r#"(set! runs 0) (define armed #f) (define emissions 0)
(define saved-enter yinz-async-enter)
(set! yinz-async-enter (lambda (actor)
 (when armed (set! armed #f) (set! emissions (+ emissions 1)) (display (make-string 1 (integer->char 0))))
 (saved-enter actor)))"#);
    assert!(setup.get("error").is_none(), "{setup}");
    for (i, (display, error)) in [
        (
            r#"(display (make-string 16777205 (integer->char 0))) (display "xx")"#,
            Some(IPC_LIMIT),
        ),
        (
            r#"(display (make-string 16777205 (integer->char 0))) (display "xxx")"#,
            Some(WORKER_LIMIT),
        ),
        (r#"(display "visible")"#, None),
    ]
    .into_iter()
    .enumerate()
    {
        host.quiet("(begin (set! armed #t) 0)", "0");
        let reply = host.eval(&format!("(begin (set! runs (+ runs 1)) {display} 42)"));
        if let Some(message) = error {
            assert_eq!(reply, json!({"values":[],"output":"","error":message}));
        } else {
            assert_eq!(reply, json!({"values":["42"],"output":"\0visible"}));
        }
        assert!(host.logs().is_empty());
        host.quiet(
            "(if (and (= runs emissions) (not armed)) runs -1)",
            &(i + 1).to_string(),
        );
    }
    host.plugin.dispose_with_cleanup(true);
    assert!(host.logs().is_empty());
}

#[test]
fn connected_repl_preserves_shared_log_budget() {
    let mut host = Host::start("(define completed 0)", true);
    for (len, queued, failed) in [
        (2097152, true, false),
        (2097152, false, false),
        (2097150, true, false),
        (2097151, true, false),
        (2097152, true, true),
    ] {
        let enqueue = if queued {
            "%async-enqueue %async-client #f (lambda ()"
        } else {
            "yinz-then 0 (lambda (_)"
        };
        let last = if failed {
            r#"(error "eval lost")"#
        } else {
            "42"
        };
        let reply = host.eval(&format!(
            r#"(begin (set! completed 0)
           (yinz-log (make-string 2097152 #\a))
           ({enqueue} (yinz-log (make-string {len} #\b)) (set! completed 1)))
           {last})"#
        ));
        assert_eq!(reply["output"], "");
        let lines = host.logs();
        all_bytes(&lines[0], 2097152, b'a');
        if len == 2097152 {
            assert_eq!(lines.len(), 1);
        } else {
            assert_eq!(lines.len(), 2);
            all_bytes(&lines[1], len, b'b');
        }
        if len == 2097150 {
            assert!(reply.get("error").is_none());
        } else if queued {
            assert!(
                reply["error"]
                    .as_str()
                    .unwrap()
                    .contains("unable to write string to port"),
                "{reply}"
            );
        }
        host.quiet("completed", if len == 2097150 { "1" } else { "0" });
    }
    let reply = host.eval(r#"(begin (yinz-log (make-string 4194303 #\c)) 42)"#);
    assert_eq!(reply["values"], json!(["42"]));
    all_bytes(&host.logs()[0], 4194303, b'c');
    for last in ["42", r#"(error "failed")"#] {
        let reply=host.eval(&format!(r#"(begin (display (make-string 9437184 #\a))
           (%async-enqueue %async-client #f (lambda () (display (make-string 9437184 #\b)))) {last})"#));
        let stdout = reply["output"].as_str().unwrap();
        all_bytes(&stdout[..9437184], 9437184, b'a');
        all_bytes(&stdout[9437184..], 9437184, b'b');
        assert_eq!(reply.get("error").is_some(), last != "42");
        assert!(host.logs().is_empty());
    }
    for (token, filler) in [
        ("delayed", ""),
        ("displaced", r"(yinz-log (make-string 4194245 #\q))"),
    ] {
        let reply = host.eval(&format!(
            r#"(begin (set! completed 0)
         (display "first") (yinz-log "eval-raw") (%web-diagnostic "{token}")
         (%async-enqueue %async-client #f (lambda ()
          (display "second") (yinz-log "poll-raw") {filler}
          (set! completed (+ completed 1)) (error "poll-failed"))) 42)"#
        ));
        assert_eq!(reply["values"], json!(["42"]));
        assert_eq!(reply["output"], "firstsecond");
        assert!(reply["error"].as_str().unwrap().contains("poll-failed"));
        let lines = host.logs();
        assert_eq!(lines[..2], ["eval-raw", "poll-raw"]);
        if filler.is_empty() {
            assert_eq!(
                lines[2..],
                [
                    "web handler: Error: Generic: delayed",
                    "Error: Generic: delayed"
                ]
            );
            let log = host.dir.path().join("web.log");
            std::fs::write(
                &log,
                lines
                    .iter()
                    .map(|line| format!("{}{line}\n", host.tag))
                    .collect::<String>(),
            )
            .unwrap();
            let queried = plugin_log_lines(&test_env(), "yinz:repl", 100, &log).unwrap();
            for line in lines {
                assert!(queried.contains(&line));
            }
        } else {
            all_bytes(&lines[2], 4194245, b'q');
            assert_eq!(lines[3..], ["", "[web diagnostics truncated or dropped]"]);
        }
        host.quiet("completed", "1");
    }
    host.plugin.dispose_with_cleanup(true);
    assert!(host.logs().is_empty());
}

#[test]
fn typed_worker_ops_actor_and_job_share_capture_boundary() {
    let mut w = Live::new(
        r#"
        (define enter yinz-async-enter)
        (set! yinz-async-enter (lambda (actor)
          (set! yinz-async-enter enter)
          (yinz-raw-display "log " yinz-log-port)
          (display "display ")
          (enter actor)))
        (yinz-register-workers (hash "task" (lambda (name payload)
          (yinz-log name)
          (display name))))"#,
    );
    w.bind();
    w.post("A");
    w.enter(Step::Job("A".into()));
    w.idle();
    assert_eq!(w.lines(), ["display A", "log A"]);
    w.finish(true);
}

#[test]
fn typed_worker_ops_rejected_job_drains_fifo() {
    let mut w = Live::new(
        r#"
        (define gate (yinz-deferred))
        (define state "")
        (yinz-register-workers (hash "task" (lambda (name payload)
          (set! state (string-append state name))
          (yinz-log state)
          (if (equal? name "A") gate (void)))))
        (yinz-register-worker-events (lambda (_)
          (yinz-log "reject")
          (yinz-reject! gate "rejected A") #f))"#,
    );
    w.queue();
    w.send(Message::Event(
        w.other,
        yinz_types::data::Event::InputReceived,
        None,
    ));
    w.turn(true, 1, BOTH);
    assert_eq!(w.lines(), ["A"]);
    w.resolve();
    let gate = w.hold(Step::Job("B".into()));
    w.charge(B_BYTES);
    assert_eq!(w.lines(), ["A", "reject", "worker failed: rejected A"]);
    gate.send(()).unwrap();
    w.idle();
    assert_eq!(
        w.lines(),
        ["A", "reject", "worker failed: rejected A", "AB"]
    );
    w.finish(true);
}

#[test]
fn typed_worker_ops_admitted_message_ignores_loaded() {
    let mut w = Live::new(
        r#"
        (define state "")
        (yinz-register-workers (hash "task" (lambda (name payload)
          (set! %async-loaded (lambda () #f))
          (set! state (string-append state name))
          (yinz-log state))))"#,
    );
    w.bind();
    w.post("A");
    let a = w.hold(Step::Job("A".into()));
    w.post("B");
    w.charge(BOTH);
    a.send(()).unwrap();
    w.turn(false, 0, B_BYTES);
    w.successor();
    w.idle();
    assert_eq!(w.lines(), ["A", "AB"]);
    w.finish(true);
}

#[test]
fn typed_worker_ops_bind_has_no_host_authority() {
    let mut w = Live::new(
        r#"
        (set! yinz-worker-bind (lambda (_) (yinz-command "GetPluginIds")))"#,
    );
    w.enter(Step::Bind);
    w.failed("host commands are unavailable during module initialization");
    assert!(w.finish(false).checked.is_empty());
}

mod worker_frames {
    use super::*;
    use log::Level::{Error, Info};

    const LIMIT: &str =
        "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";

    fn wrapped(callback: &str, body: &str) -> Live {
        Live::with_transport(
            &format!(
                r#"
            (define state "")
            (define gate (yinz-deferred))
            (define (unload) (yinz-log "guest unload"))
            (yinz-register-workers (hash "task" (lambda (name payload)
              (set! state (string-append state name))
              (if (equal? name "B")
                  (yinz-log (string-append "successor " state))
                  (if (equal? "{callback}" "event") gate (void))))))
            (yinz-register-worker-events (lambda (event)
              (yinz-resolve! gate json-null) #f))
            (define original yinz-worker-{callback})
            (set! yinz-worker-{callback} (lambda args
              (set! yinz-worker-{callback} original)
              (apply original args)
              (unless (and (equal? (yinz-worker-name) "task") (not yinz-worker-pending))
                (error "delegate did not complete"))
              {body}))"#
            ),
            true,
        )
    }

    fn boundary(callback: &str, over: bool) {
        let suffix = if over { "ABC" } else { "AB" };
        let mut w = wrapped(
            callback,
            &format!(
                r#"
            (yinz-log "diagnostic")
            (display (string-append "display " state))
            (list (string-append (make-string 16777210 (integer->char 0)) "{suffix}"))"#
            ),
        );
        let prior = if callback == "bind" { "" } else { "A" };
        let pause = match callback {
            "bind" => {
                let bind = w.hold(Step::Bind);
                w.post("B");
                w.charge(B_BYTES);
                let arrival = w.pause();
                bind.send(()).unwrap();
                if !over {
                    w.bound(false);
                }
                arrival
            },
            "message" => {
                w.bind();
                w.post("A");
                let a = w.hold(Step::Job("A".into()));
                w.charge(A_BYTES);
                w.post("B");
                w.charge(BOTH);
                let arrival = w.pause();
                a.send(()).unwrap();
                if !over {
                    w.turn(false, 0, B_BYTES);
                }
                arrival
            },
            "event" => {
                w.queue();
                let arrival = w.pause();
                w.turn(true, 1, BOTH);
                w.resolve();
                arrival
            },
            _ => unreachable!(),
        };
        let mut expected = vec![
            (Info, format!("{} display {prior}", w.tag)),
            (Info, format!("{} diagnostic", w.tag)),
        ];
        if over {
            w.failed(LIMIT);
            assert!(matches!(
                pause.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            ));
            expected.push((
                Error,
                format!("{} Plugin worker task failed: {LIMIT}", w.identity),
            ));
        } else {
            w.successor();
            if callback == "event" {
                w.resume_after(pause);
                w.idle();
            } else {
                w.idle();
                w.resume_after(pause);
                w.turn(false, 0, 0);
            }
            expected.push((Info, format!("{} successor {prior}B", w.tag)));
        }
        assert_eq!(w.records(), expected);
        w.finish(!over);
    }

    #[test]
    fn typed_worker_ops_bind_frame_fit() {
        boundary("bind", false)
    }
    #[test]
    fn typed_worker_ops_bind_frame_over() {
        boundary("bind", true)
    }
    #[test]
    fn typed_worker_ops_message_frame_fit() {
        boundary("message", false)
    }
    #[test]
    fn typed_worker_ops_message_frame_over() {
        boundary("message", true)
    }
    #[test]
    fn typed_worker_ops_event_frame_fit() {
        boundary("event", false)
    }
    #[test]
    fn typed_worker_ops_event_frame_over() {
        boundary("event", true)
    }

    #[test]
    fn typed_worker_ops_drain_failure_stops_worker() {
        for (result, reason) in [
            ("(void)", format!("reading Steel plugin output: {LIMIT}")),
            (
                "(lambda () 1)",
                "Scheme value cannot cross the JSON bridge".to_string(),
            ),
        ] {
            let mut w = wrapped(
                "event",
                &format!(
                    r#"
              (display (make-string 16777216 (integer->char 0)))
              (yinz-log "survived")
              {result}"#
                ),
            );
            w.queue();
            let pause = w.pause();
            w.turn(true, 1, BOTH);
            w.resolve();
            w.failed(&reason);
            assert_eq!(
                w.records(),
                [
                    (Info, format!("{} survived", w.tag)),
                    (
                        Error,
                        format!("{} Plugin worker task failed: {reason}", w.identity)
                    )
                ]
            );
            assert!(matches!(
                pause.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            ));
            w.finish(false);
        }
    }
}

use crate::plugin_map::PluginEnv;
use std::{
    fs,
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// The direct child records milestones outside the protocol pipes. Every
// receipt precedes the response it authorizes. No parent-side reader thread.
const STEEL_PEER: &str = r#"
import os,signal
signal.signal(signal.SIGALRM,signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK,{signal.SIGALRM})
signal.alarm(40)
import json,socket
os.chdir(os.path.dirname(__file__))
control=socket.socket(socket.AF_UNIX,socket.SOCK_DGRAM)
control.bind("exit")
with open("child","w") as f:
    json.dump([os.getppid(),os.getpid(),os.getpgrp()],f)
mode,entry,location,name=json.load(open("case"))
def receipt(phase):
    with open("phases","a") as f:
        print(phase,file=f)
def stderr(phase,data):
    assert os.write(2,data)==len(data)
    receipt(phase)
def send(body):
    assert len(body)<508
    assert os.write(1,len(body).to_bytes(4,"big")+body)==len(body)+4
def finish(value,output="",logs="",error=False):
    result={"Err" if error else "Ok":value}
    send(json.dumps({"Finished":dict(result=result,output=output,logs=logs)}).encode())
def read(n):
    assert 0<n<=65536
    data=b""
    while len(data)<n:
        chunk=os.read(0,n-len(data))
        assert chunk
        data+=chunk
    return data
def request(group,op,actor=None):
    word=read(4)
    if actor is not None:
        assert word==b"YZA1", (op,word)
        tag,client,generation=actor
        assert read(21)==bytes([tag])+client.to_bytes(4,"big")+bytes([generation])*16
        word=read(4)
    req=json.loads(read(int.from_bytes(word,"big")))
    assert list(req)==[group],req
    if req[group]==op:
        return None
    assert list(req[group])==[op],req
    return req[group][op]
def hold():
    assert control.recv(1)==b"x"
    os._exit(25)
def fail(phase):
    stderr(phase,phase.encode()+b"-fd2\r\n\nbad\xff\rend")
    send(b"{")
    hold()
def update():
    request("Call","Update",(1,1,0))
def state(**extra):
    finish({"Lifecycle":dict(render_requested=False,loaded=False,**extra)})
if mode in ("before","named-before"):
    fail(mode)
finish("Ready")
assert isinstance(request("Call","Metadata"),dict)
finish("Unit")
ev=request("Call","Eval")
assert ev==dict(source="module",path=entry,root=dict(entry=entry,repository_root=None,location=location)),ev
receipt("rooted")
if mode=="old":
    stderr("old",b"old-fd2\n")
finish({"Eval":[]})
if mode=="old":
    hold()
if mode=="named-bind":
    assert request("Call","BindNamedSteelWorkerToHandler")==name
    fail(mode)
if mode=="repl":
    for source in ("first","second"):
        assert request("Call","Eval",(1,1,0))==dict(source=source,path=None,root=None)
        first=source=="first"
        finish({"Eval":["eval-value" if first else "quiet"]},"eval-display/" if first else "","eval-log\n" if first else "")
        request("Poll","Tick",(3,1,0))
        if first:
            stderr("poll",b"repl-fd2\n")
            finish("poll-error","poll-display","poll-log\n",True)
        else:
            receipt("reuse")
            finish({"Lifecycle":{"render_requested":False,"loaded":False}})
    hold()
a=(2,2,1)
b=(2,2,2)
n=(1,7,0)
if mode=="wire":
    assert request("Call","DescribePaneV1")=={"configuration":{}}
    finish({"Value":True})
    request("Call","DescribeNames")
    finish({"Value":[]})
    request("Call","Ldr1",a)
    state()
    request("Call","Update",b)
    state()
    request("Call","Pipe",b)
    state()
    request("Call","Web",b)
    state()
    # This recipient is outside the session. Its swept retirement is
    # pure and completes before the fresh acting Next.
    assert request("Call","RetireClient")==dict(id=2,generation="02020202-0202-0202-0202-020202020202")
    state()
    assert request("Next","Render",b)==[3,10]
    receipt("wire")
    finish({"Rld1":"visible"})
    hold()
if mode=="group":
    request("Call","Update",b)
    state()
    assert request("Next","PermissionResult",(4,2,1))["id"]=="one"
    state()
    assert request("Call","PermissionResult",a)["id"]=="two"
    state()
    request("Next","Tick",(4,2,2))
    receipt("group")
    state()
    hold()
if mode=="cleanup":
    request("Call","Unload",(1,1,0))
    state()
    for client in [a,n,b]:
        request("Next","UnloadStatus")
        state(unloaded=False)
        request("Next","Update",client)
        state()
    request("Next","UnloadStatus")
    state(unloaded=True)
    request("Next","Cancel",(3,1,0))
    receipt("cleanup")
    state()
    hold()
if mode=="named":
    assert request("Call","BindNamedSteelWorkerToHandler")==name
    state()
    assert request("Call","WorkerMessage",a)==dict(name="one",payload="data")
    state(busy=True)
    request("Call","DeliverEventToNamedSteelWorker",b)
    state(busy=True)
    request("Call","Tick",b)
    state(busy=True)
    assert request("Call","PermissionResult",a)["id"]=="answer"
    state()
    assert request("Call","WorkerMessage",b)["name"]=="two"
    receipt("named")
    finish({"Lifecycle":dict(render_requested=False,loaded=False)},logs="completed named wire")
    hold()
update()
if mode=="invalid":
    receipt("invalid")
    finish({"Lifecycle":dict(render_requested=True,loaded=True,unloaded=True)},"partial","partial log")
    hold()
if mode=="exit":
    stderr("exit",b"exit-fd2")
    os._exit(23)
if mode=="terminal":
    stderr("terminal-prefix",b"term-")
    # The host can reap us as soon as it reads the record. Send the suffix
    # in the same small write and require no receipt after it.
    terminal=b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError first\x1f\nfd2"
    assert os.write(2,terminal)==len(terminal)
    hold()
assert mode=="after"
stderr("guest",b"guest-fd2\n")
finish("guest-error","guest-display","guest-log\n",True)
assert request("Call","Render",(1,1,0))==[3,10]
receipt("render")
finish({"Rld0":"visible"},"","render-log\n")
update()
fail(mode)
"#;

const WORKER_NAME: &str = "n]é\"\\\n\t";
const WORKER_LABEL: &str = r#" [worker="n\u{5d}é\"\\\n\t"]"#;
const CASE_LIMIT: Duration = Duration::from_secs(20);

struct SteelPeer {
    _dir: tempfile::TempDir,
    root: PathBuf,
    mode: &'static str,
    started: Instant,
    worker: Option<rv::Witness>,
}

impl SteelPeer {
    fn new(mode: &'static str) -> Self {
        install_capture();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("main.scm"), "module").unwrap();
        fs::write(root.join("peer.py"), STEEL_PEER).unwrap();
        yinz_test_support::write_warm_script(&root.join("peer"), r#"exec python3 -I -S "$0.py""#);
        Self {
            _dir: dir,
            root,
            mode,
            started: Instant::now(),
            worker: None,
        }
    }

    fn configure(&self, env: &mut PluginEnv, entry: &Path) {
        env.steel_fixture = Some(self.root.join("peer"));
        let case = json!([self.mode, entry, env.plugin_config.location, WORKER_NAME]);
        fs::write(self.root.join("case"), case.to_string()).unwrap();
    }

    fn env(&self) -> PluginEnv {
        let mut env = test_env();
        let path = self.root.join("main.scm");
        env.plugin_cwd = self.root.clone();
        env.resolved_source_path = Some(path.clone());
        env.plugin_config.path = self.root.join("configured\npath.scm");
        env.plugin_config.location = RunPluginLocation::Git(GitPlugin {
            repo: format!("https://example.com/{}.git", self.mode),
            entrypoint: "main.scm".into(),
            revision: None,
        });
        env.senders.session.register_attachment(env.client_id);
        env
    }

    fn start(&self) -> anyhow::Result<PluginProcess> {
        let mut env = self.env();
        self.configure(&mut env, &self.root.join("main.scm"));
        PluginProcess::new(
            "module",
            &self.root.join("main.scm"),
            env,
            Default::default(),
        )
    }

    fn child(&self) -> Option<i32> {
        let [parent, pid, group]: [i32; 3] =
            serde_json::from_slice(&fs::read(self.root.join("child")).ok()?).ok()?;
        (pid > 1 && parent == std::process::id() as i32 && group == pid).then_some(pid)
    }

    fn phases(&self, expected: &[&str]) -> i32 {
        assert!(self.started.elapsed() < CASE_LIMIT);
        let pid = self.child().expect("direct peer and process group");
        let phases = fs::read_to_string(self.root.join("phases")).unwrap();
        assert_eq!(phases.lines().collect::<Vec<_>>(), expected);
        pid
    }

    fn live(&self, phases: &[&str]) -> i32 {
        let pid = self.phases(phases);
        assert_eq!(peek_child(pid), Ok(true));
        assert_eq!(unsafe { libc::getpgid(pid) }, pid);
        pid
    }

    fn reaped(&self, phases: &[&str]) {
        assert_eq!(peek_child(self.phases(phases)), Err(libc::ECHILD));
    }

    fn tag(&self) -> String {
        let env = self.env();
        let marker = crate::plugin_authoring::LogIdentity::new(
            &env.plugin_config.location,
            &self.root.join("main.scm"),
            &self.root,
        )
        .marker();
        format!(
            "{marker} [steel:{}/configured\\npath.scm]",
            self.root.display()
        )
    }

    fn check(&self, generation: u64, named: bool, payloads: &[&str]) {
        let name = if named { WORKER_LABEL } else { "" };
        let tag = self.tag();
        let expected: Vec<_> = payloads
            .iter()
            .map(|line| format!("{tag} [generation={generation}]{name} [stderr] {line}"))
            .collect();
        let env = self.env();
        env.plugin_aliases.lock().unwrap().aliases.insert(
            "current".into(),
            RunPlugin {
                location: env.plugin_config.location.clone(),
                ..Default::default()
            },
        );
        let RunPluginLocation::Git(repo) = &env.plugin_config.location else {
            unreachable!()
        };
        let records = capture().0.get();
        let actual: Vec<_> = records
            .iter()
            .filter(|line| line.starts_with(&tag) && line.contains(" [stderr] "))
            .collect();
        assert_eq!(actual, expected.iter().collect::<Vec<_>>(), "{records:?}");
        let file = self.root.join("log");
        fs::write(&file, records.join("\n")).unwrap();
        for target in ["current", "./main.scm", &repo.descriptor()] {
            let logs = plugin_log_lines(&env, target, 100, &file).unwrap();
            assert_eq!(
                logs.lines()
                    .filter(|line| line.contains(" [stderr] "))
                    .collect::<Vec<_>>(),
                expected,
                "{target}"
            );
        }
        for decoy in ["./other/main.scm", "./configured\npath.scm"] {
            assert!(plugin_log_lines(&env, decoy, 100, &file)
                .unwrap()
                .is_empty());
        }
    }
}

// Ok(true) means still running. Leave every status for the process owner.
fn peek_child(pid: i32) -> Result<bool, i32> {
    for _ in 0..8 {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } == 0
        {
            return Ok(info.si_signo == 0);
        }
        let e = std::io::Error::last_os_error().raw_os_error().unwrap();
        if e != libc::EINTR {
            return Err(e);
        }
    }
    Err(libc::EINTR)
}

impl Drop for SteelPeer {
    fn drop(&mut self) {
        // Declared before the owner. Never race a timed-out named worker.
        if let Some(witness) = &self.worker {
            let report = witness.snapshot();
            if !report.events.iter().any(|e| matches!(e, rv::Event::Spawn(id,role,_) if role.starts_with("worker:") && report.joined(*id).is_some())) {
                return;
            }
        }
        let Some(pid) = self.child() else { return };
        if peek_child(pid).is_err() {
            return;
        }
        if let Ok(socket) = UnixDatagram::unbound() {
            let _ = socket.set_nonblocking(true);
            let _ = socket.send_to(b"x", self.root.join("exit"));
        }
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            let n = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
            if n == pid
                || (n < 0
                    && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted)
            {
                break;
            }
            std::thread::yield_now();
        }
        if !std::thread::panicking() {
            panic!("required fixture rescue for {pid}");
        }
    }
}

fn decode_failure(error: anyhow::Error) {
    assert_eq!(
        error.to_string(),
        "decode Steel worker response",
        "{error:#}"
    );
    assert_eq!(error.chain().count(), 2);
    let cause = error.downcast_ref::<serde_json::Error>().unwrap();
    assert!(cause.is_eof());
    assert_eq!((cause.line(), cause.column()), (1, 1));
}

fn stderr_records() -> Vec<String> {
    capture()
        .0
        .get()
        .into_iter()
        .filter(|s| s.contains(" [stderr] "))
        .collect()
}

#[test]
fn steel_stderr_before_ready() {
    let peer = SteelPeer::new("before");
    let count = crate::plugin_process::runtime_count();
    decode_failure(peer.start().err().unwrap());
    assert_eq!(crate::plugin_process::runtime_count(), count);
    peer.reaped(&["before"]);
    let records = capture().0.get();
    let ready = records
        .iter()
        .find(|s| s.contains("phase=worker_ready") && s.ends_with("ok=false"))
        .unwrap();
    let generation = ready
        .split_once("generation=")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    peer.check(generation, false, &["before-fd2", "", "bad�\\rend"]);
    assert_eq!(stderr_records().len(), 3);
}

#[test]
fn steel_stderr_after_ready() {
    let old = SteelPeer::new("old");
    let peer = SteelPeer::new("after");
    let mut first = old.start().unwrap();
    let mut plugin = peer.start().unwrap();
    assert_eq!(first.env().plugin_id, plugin.env().plugin_id);
    let generation = plugin.generation();
    assert_ne!(first.generation(), generation);
    assert!(stderr_records().is_empty());
    first.dispose_with_cleanup(false);
    old.reaped(&["rooted", "old"]);
    old.check(first.generation(), false, &["old-fd2"]);
    let event = Event::CustomMessage("input".into(), "".into());
    let err = plugin.update(&event).unwrap_err();
    assert_eq!(err.to_string(), "guest-error");
    let pid = peer.live(&["rooted", "guest"]);
    peer.check(generation, false, &["guest-fd2"]);
    assert_eq!(plugin.render(3, 10).unwrap(), b"visible");
    assert_eq!(peer.live(&["rooted", "guest", "render"]), pid);
    assert_eq!(plugin.generation(), generation);
    let base = peer.tag() + " ";
    let lines: Vec<_> = capture()
        .0
        .get()
        .into_iter()
        .filter_map(|s| s.strip_prefix(&base).map(str::to_owned))
        .collect();
    assert_eq!(
        lines,
        [
            format!("[generation={generation}] [stderr] guest-fd2"),
            "guest-display".into(),
            "guest-log".into(),
            "render-log".into()
        ]
    );
    decode_failure(plugin.update(&event).unwrap_err());
    peer.reaped(&["rooted", "guest", "render", "after"]);
    let expected = ["guest-fd2", "after-fd2", "", "bad�\\rend"];
    peer.check(generation, false, &expected);
    assert!(plugin.update(&event).is_err());
    plugin.dispose_with_cleanup(false);
    peer.check(generation, false, &expected);
    assert_eq!(stderr_records().len(), 5);
}

#[test]
fn named_worker_stderr_source() {
    let mut generations = vec![];
    for mode in ["named-before", "named-bind"] {
        let mut peer = SteelPeer::new(mode);
        let mut task = Task::new();
        task.owner.deadline = peer.started + CASE_LIMIT;
        let witness = task.owner.witness.clone();
        peer.worker = Some(witness.clone());
        let workers = &task.workers;
        let mut env = peer.env();
        peer.configure(&mut env, &peer.root.join("main.scm"));
        env.workers = Some(workers.clone());
        let identity = env.log_identity();
        let scope = task.owner.scope();
        workers
            .spawn(
                WORKER_NAME.into(),
                crate::steel::spec("module".into(), &peer.root.join("main.scm")),
                env,
                None,
            )
            .unwrap();
        drop(scope);
        let ids = workers.generations().unwrap();
        assert_eq!(ids.len(), 1);
        let generation = ids[0];
        assert_ne!(generation, workers.parent_generation);
        assert!(!generations.contains(&generation));
        generations.push(generation);
        let sentinel = format!("{mode}-fd2");
        let error = format!("{identity} \t failed: decode Steel worker response: EOF while parsing a value at line 1 column 1");
        let line = format!(
            "{} [generation={generation}]{WORKER_LABEL} [stderr] {sentinel}",
            peer.tag()
        );
        capture().0.wait_until_described(
            "worker decode failure and stderr",
            Duration::from_secs(10),
            |lines| {
                (lines.contains(&line)
                    && lines.iter().any(|s| {
                        s.contains(&identity) && s.contains("decode Steel worker response")
                    }))
                .then_some(())
            },
            |lines| format!("{lines:#?}"),
        );
        assert!(
            capture().0.get().contains(&error),
            "{:?}",
            capture().0.get()
        );
        peer.check(generation, true, &[&sentinel, "", "bad�\\rend"]);
        drop(task);
        let report = witness.snapshot();
        report.clean();
        assert_eq!(
            report.joined(report.id(&format!("worker:{WORKER_NAME}"))),
            Some(true)
        );
        peer.reaped(if mode == "named-before" {
            &["named-before"]
        } else {
            &["rooted", "named-bind"]
        });
        peer.check(generation, true, &[&sentinel, "", "bad�\\rend"]);
    }
    assert_eq!(stderr_records().len(), 6);
}

#[test]
fn steel_stderr_exit_and_terminal() {
    for (mode, phase) in [("exit", "exit"), ("terminal", "terminal-prefix")] {
        let peer = SteelPeer::new(mode);
        let mut plugin = peer.start().unwrap();
        let error = plugin
            .update(&Event::CustomMessage("input".into(), "".into()))
            .unwrap_err();
        let stderr = if mode == "exit" {
            assert!(
                matches!(
                    error.to_string().as_str(),
                    "Steel worker exited: exit-fd2"
                        | "Steel worker exited with exit status: 23: exit-fd2"
                ),
                "{error:#}"
            );
            "exit-fd2"
        } else {
            assert_eq!(error.to_string(),"Steel worker CallbackRequest HostCall: serialize Steel worker frame: reserve frame encoding buffer (EncodeReserve): TryReserveError: first\nstderr: term-fd2");
            "term-fd2"
        };
        peer.reaped(&["rooted", phase]);
        peer.check(plugin.generation(), false, &[stderr]);
        plugin.dispose_with_cleanup(false);
        peer.check(plugin.generation(), false, &[stderr]);
    }
    assert_eq!(stderr_records().len(), 2);
}

#[test]
fn connected_repl_stderr_at_poll_error() {
    let peer = SteelPeer::new("repl");
    let mut host = Host::start_with("module", true, Some(&peer));
    let generation = host.plugin.generation();
    assert_eq!(
        host.eval("first"),
        json!({"values":["eval-value"],"output":"eval-display/poll-display","error":"poll-error"})
    );
    let pid = peer.live(&["rooted", "poll"]);
    let stderr = format!("{}[generation={generation}] [stderr] repl-fd2", host.tag);
    let lines = capture().0.get();
    assert_eq!(
        lines
            .iter()
            .filter(|s| s.starts_with(&host.tag))
            .cloned()
            .collect::<Vec<_>>(),
        [
            stderr.clone(),
            format!("{}eval-log", host.tag),
            format!("{}poll-log", host.tag)
        ]
    );
    assert!(!lines.iter().any(|s| s.contains("-display")));
    let file = host.dir.path().join("log");
    fs::write(&file, lines.join("\n")).unwrap();
    let logs = plugin_log_lines(host.plugin.env(), "yinz:repl", 100, &file).unwrap();
    assert_eq!(
        logs.lines()
            .filter(|s| s.contains("repl-fd2"))
            .collect::<Vec<_>>(),
        [&stderr]
    );
    assert!(
        !plugin_log_lines(host.plugin.env(), "yinz:other", 100, &file)
            .unwrap()
            .contains("repl-fd2")
    );
    assert_eq!(host.eval("second"), json!({"values":["quiet"],"output":""}));
    assert_eq!(host.plugin.generation(), generation);
    assert_eq!(peer.live(&["rooted", "poll", "reuse"]), pid);
    host.plugin.dispose_with_cleanup(false);
    peer.reaped(&["rooted", "poll", "reuse"]);
    assert_eq!(stderr_records(), [stderr]);
    assert_eq!(
        capture()
            .0
            .get()
            .iter()
            .filter(|s| s.contains("repl-fd2"))
            .count(),
        1
    );
}

fn description_host(pane: &str, names: &str) -> Host {
    Host::compatible(
        &format!(
            r#"
        (set! yinz-pane-declared? (lambda (cfg) {pane}))
        (set! yinz-worker-names (lambda () {names}))
        (define (load cfg) (void))"#
        ),
        false,
    )
}

#[test]
fn describe_source_order_and_partial_lines() {
    let mut host = description_host(
        r#"(display "p1\np2") (yinz-raw-display "P1\nP2" yinz-log-port) #t"#,
        r#"(display "n1\nn2") (yinz-raw-display "N1\nN2" yinz-log-port) '()"#,
    );
    assert!(host.plugin.pane_declared(&Default::default()).unwrap());
    assert_eq!(host.logs(), ["p1", "p2", "P1", "P2"]);
    assert!(host.plugin.worker_names().unwrap().is_empty());
    assert_eq!(host.logs(), ["n1", "n2", "N1", "N2"]);
    host.plugin.load(&Default::default(), false).unwrap();
    host.plugin.dispose_with_cleanup(true);
    assert!(host.logs().is_empty());
}

#[test]
fn describe_independent_port_budgets() {
    for (extra, failed) in [
        ("", false),
        (r#"(display "x")"#, true),
        (r#"(yinz-raw-display "x" yinz-log-port)"#, true),
    ] {
        let body = |a, b, end| {
            format!(
                r#"(display (make-string 16777216 #\{a}))
            (yinz-raw-display (make-string 4194304 #\{b}) yinz-log-port) {extra} {end}"#
            )
        };
        let mut host = description_host(&body('p', 'P', "#t"), &body('n', 'N', "'()"));
        // Exercise each port directly, including recovery on the same parent.
        for (pane, a, b) in [(true, b'p', b'P'), (false, b'n', b'N')] {
            let result = if pane {
                host.plugin
                    .pane_declared(&Default::default())
                    .map(|v| assert!(v))
            } else {
                host.plugin.worker_names().map(|v| assert!(v.is_empty()))
            };
            if failed {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("unable to write string to port"));
            } else {
                result.unwrap();
            }
            let lines = host.logs();
            assert_eq!(lines.len(), 2);
            all_bytes(&lines[0], 16777216, a);
            all_bytes(&lines[1], 4194304, b);
        }
    }
}

fn display_edge(pane: bool, extra: usize, result: &str) -> anyhow::Result<()> {
    let suffix = "x".repeat(5 + extra);
    assert_eq!(31 + 6 * 16_777_210 + suffix.len(), 100_663_296 + extra);
    let body = format!(
        r#"(display (make-string 16777210 (integer->char 27))) (display "{suffix}")
        (yinz-raw-display "diagnostic" yinz-log-port) {result}"#
    );
    let mut host = if pane {
        description_host(&body, "(error \"unexpected discovery\")")
    } else {
        description_host("(display \"ready\") #t", &body)
    };
    let answer = if pane {
        host.plugin
            .pane_declared(&Default::default())
            .map(|v| assert!(v))
    } else {
        assert!(host.plugin.pane_declared(&Default::default()).unwrap());
        assert_eq!(host.logs(), ["ready"]);
        host.plugin.worker_names().map(|v| assert!(v.is_empty()))
    };
    let lines = host.logs();
    if extra == 0 {
        all_bytes(&lines[0][..16_777_210], 16_777_210, 27);
        assert_eq!(&lines[0][16_777_210..], suffix);
        assert_eq!(lines[1..], ["diagnostic"]);
    } else {
        assert_eq!(lines, ["diagnostic"]);
    }
    host.plugin.dispose_with_cleanup(false);
    assert!(host.logs().is_empty());
    answer
}

#[test]
fn describe_pane_display_eligibility() {
    display_edge(true, 0, "#t").unwrap();
    assert_eq!(
        format!("{:#}", display_edge(true, 1, "#t").unwrap_err()),
        OUTPUT_ERROR
    );
}

#[test]
fn describe_names_display_eligibility() {
    display_edge(false, 0, "'()").unwrap();
    assert_eq!(
        format!("{:#}", display_edge(false, 1, r#"'("")"#).unwrap_err()),
        OUTPUT_ERROR
    );
}

#[test]
fn describe_capture_failure_precedence() {
    for (pane, body, reason) in [
        (true, "(error \"pane failure\")", "pane failure"),
        (true, "'()", "reading the Steel pane declaration"),
        (
            false,
            "(lambda () #t)",
            "Scheme value cannot cross the JSON bridge",
        ),
        (false, "#f", "reading Steel worker names"),
    ] {
        let error = display_edge(pane, 1, body).unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
    }
}

fn wire_actor(byte: u8) -> crate::ClientId {
    crate::ClientId::for_attachment(
        2,
        yinz_types::render_negotiation::AttachmentGeneration([byte; 16]),
    )
}

#[test]
fn actor_call_host_wire() {
    let peer = SteelPeer::new("wire");
    let mut host = Host::start_with("module", false, Some(&peer));
    let p = &mut host.plugin;
    assert!(p.pane_declared(&Default::default()).unwrap());
    assert!(p.worker_names().unwrap().is_empty());
    p.env_mut().client_id = wire_actor(1);
    p.load(&Default::default(), true).unwrap();
    p.env_mut().client_id = wire_actor(2);
    p.update(&Event::BeforeClose).unwrap();
    p.pipe(&PipeMessage::new(
        PipeSource::Keybind,
        "x",
        &None,
        &None,
        false,
    ))
    .unwrap();
    p.web(json!({"id":1})).unwrap();
    assert_eq!(p.render(3, 10).unwrap(), b"visible");
    p.dispose_with_cleanup(false);
    peer.reaped(&["rooted", "wire"]);
}

#[test]
fn actor_call_host_group() {
    use yinz_types::data::PermissionStatus;
    let peer = SteelPeer::new("group");
    let mut host = Host::start_with("module", false, Some(&peer));
    let p = &mut host.plugin;
    p.env_mut().client_id = wire_actor(2);
    for id in ["one", "two"] {
        {
            let mut queue = p
                .env()
                .workers
                .as_ref()
                .unwrap()
                .permissions
                .lock()
                .unwrap();
            queue
                .enqueue(crate::permissions::Request::new(
                    p.generation(),
                    wire_actor(1),
                    vec![],
                    id.into(),
                ))
                .unwrap();
            assert_eq!(queue.next().unwrap().id, id);
            assert!(queue.answered(&[], PermissionStatus::Granted));
        }
        if id == "one" {
            p.update(&Event::PermissionRequestResult(PermissionStatus::Granted))
                .unwrap();
        } else {
            p.tick().unwrap();
        }
        assert_eq!(p.env().client_id, wire_actor(2));
    }
    p.dispose_with_cleanup(false);
    peer.reaped(&["rooted", "group"]);
}

#[test]
fn actor_call_cleanup_wire() {
    let peer = SteelPeer::new("cleanup");
    let mut host = Host::start_with("module", false, Some(&peer));
    let p = &mut host.plugin;
    for client in [wire_actor(1), crate::ClientId::new(7), wire_actor(2)] {
        p.env()
            .senders
            .send_plugin_event(
                p.env().plugin_id,
                client,
                Some(p.generation()),
                Event::BeforeClose,
            )
            .unwrap();
    }
    p.dispose_with_cleanup(true);
    peer.reaped(&["rooted", "cleanup"]);
}

#[test]
fn actor_call_named_wire() {
    let mut peer = SteelPeer::new("named");
    let task = Task::new();
    let witness = task.owner.witness.clone();
    peer.worker = Some(witness.clone());
    let workers = &task.workers;
    let mut env = peer.env();
    let path = peer.root.join("main.scm");
    peer.configure(&mut env, &path);
    env.workers = Some(workers.clone());
    let scope = task.owner.scope();
    workers
        .spawn(
            WORKER_NAME.into(),
            crate::steel::spec("module".into(), &path),
            env,
            None,
        )
        .unwrap();
    drop(scope);
    let generation = workers.generations().unwrap()[0];
    let (a, b) = (wire_actor(1), wire_actor(2));
    workers
        .post(WORKER_NAME, a, "one".into(), "data".into())
        .unwrap();
    workers
        .post(WORKER_NAME, b, "two".into(), "data".into())
        .unwrap();
    workers.send(generation, Message::Event(b, Event::BeforeClose, None));
    workers.send(generation, Message::Tick);
    workers.send(
        generation,
        Message::Permission(crate::permissions::Completion {
            request: crate::permissions::Request::new(generation, a, vec![], "answer".into()),
            result: Ok(yinz_types::data::PermissionStatus::Granted),
        }),
    );
    capture().0.wait_until(
        "second job after private settlement",
        Duration::from_secs(10),
        |lines| {
            lines
                .iter()
                .any(|line| line.ends_with("completed named wire"))
                .then_some(())
        },
    );
    drop(task);
    witness.snapshot().clean();
    peer.reaped(&["rooted", "named"]);
}

#[test]
fn actor_call_terminal_publication() {
    let peer = SteelPeer::new("invalid");
    use yinz_types::input::layout::RunPluginOrAlias;
    use yinz_types::web::{SiteHandle, StaticFile};
    let mut env = peer.env();
    let path = peer.root.join("main.scm");
    peer.configure(&mut env, &path);
    let id = env.plugin_id;
    let site = SiteHandle::default();
    let web = crate::web_host::WebHost::new(Some(site.clone()));
    web.configure(&yinz_bus::web::WebPluginParams {
        plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
            location: env.plugin_config.location.clone(),
            ..Default::default()
        }),
        site,
        application: Default::default(),
    });
    web.reserve(id);
    web.begin_load(id, 608);
    env.web = web.clone();
    let mut plugin = PluginProcess::new("module", &path, env, Default::default()).unwrap();
    web.publish_page(
        id,
        plugin.generation(),
        "/".into(),
        StaticFile {
            bytes: b"ready".as_slice().into(),
            content_type: "text/plain",
            etag: "\"test\"".into(),
        },
    )
    .unwrap();
    assert!(!web.status().unwrap().ready());
    let error = plugin.update(&Event::BeforeClose).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unexpected Steel operation response"),
        "{error:#}"
    );
    assert!(!web.status().unwrap().ready());
    assert!(!capture()
        .0
        .get()
        .iter()
        .any(|line| line.contains("partial")));
    plugin.dispose_with_cleanup(false);
    peer.reaped(&["rooted", "invalid"]);
}

#[test]
fn actor_call_load_entry_writes() {
    let mut host = load_with_prelude(1, 2, 3, r"#\p", 4);
    assert!(host
        .plugin
        .env()
        .runner
        .as_ref()
        .unwrap()
        .capabilities
        .iter()
        .any(|cap| cap == yinz_plugin_protocol::v1::NATIVE));
    host.plugin.load(&Default::default(), true).unwrap();
    assert_eq!(host.logs(), ["pppppppxxx", "load log", "arm log"]);
    assert_eq!(host.plugin.render(3, 10).unwrap(), b"2");
}

#[test]
fn actor_call_armed_repl() {
    let mut host = Host::start("(define runs 0)", true);
    let setup = host.eval(
        r#"(define armed #f) (define emissions 0)
      (define saved-enter yinz-async-enter)
      (set! yinz-async-enter (lambda (actor)
        (when armed (set! armed #f) (set! emissions (+ emissions 1))
          (display (make-string 1 (integer->char 0))))
        (saved-enter actor)))"#,
    );
    assert!(setup.get("error").is_none(), "{setup}");
    // This idle Poll has no queued Scheme jobs that switch their own origins.
    host.quiet("(begin (set! armed #t) 0)", "0");
    let reply = host.eval(r#"(begin (set! runs (+ runs 1)) (display "visible") 42)"#);
    assert_eq!(reply, json!({"values":["42"],"output":"\0visible"}));
    host.quiet("(if (and (= runs emissions) (not armed)) runs -1)", "1");
    assert!(host.logs().is_empty());
}

#[test]
fn v1_reporter_phases_and_source_tags() {
    let mut host = Host::start(
        r#"(display "module") (yinz-log "initial") (define (update e) (display "update") (yinz-log "diagnostic") (error "stopped"))"#,
        false,
    );
    assert_eq!(host.logs(), ["module", "initial"]);
    let error = host
        .plugin
        .update(&yinz_types::data::Event::BeforeClose)
        .unwrap_err();
    assert!(format!("{error:#}").contains("stopped"));
    assert_eq!(host.logs(), ["update", "diagnostic"]);
    host.plugin.dispose_with_cleanup(false);
    assert!(host.logs().is_empty());
}

#[test]
fn manifest_log_host_and_offline_cli_select_only_the_declared_marker() {
    use crate::plugin_authoring::LogIdentity;
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let log_dir = cwd.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    let log = log_dir.join("yinz.log");
    let data = cwd.join("data");
    let config = cwd.join("config.kdl");
    let user = cwd.join("user");
    let site = cwd.join("site");
    let custom = cwd.join("custom");
    let mut env = test_env();
    env.plugin_cwd = cwd.clone();
    for (name, url) in [("example", "file:tools"), ("script", "file:keys.scm")] {
        env.plugin_aliases.lock().unwrap().aliases.insert(
            name.into(),
            yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(url, Some(cwd.clone()))
                .unwrap(),
        );
    }
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(data.join("plugins")).unwrap();
    let mut markers = std::collections::HashMap::new();
    for base in [&site, &user, &custom, &cwd] {
        fs::create_dir_all(base.join("tools")).unwrap();
        let file = base.join("tools/plugin.kdl");
        fs::write(&file, "invalid").unwrap();
        let location = RunPluginLocation::File(file.clone());
        markers.insert(
            file.clone(),
            LogIdentity::manifest(&location, &file).marker(),
        );
        let script = base.join("keys.scm");
        fs::write(&script, "").unwrap();
        markers.insert(
            script.clone(),
            LogIdentity::new(&location, &script, &cwd).marker(),
        );
    }
    fs::remove_file(cwd.join("keys.scm")).unwrap();
    for name in ["current", "current.v2"] {
        std::os::unix::fs::symlink(user.join("keys.scm"), cwd.join(name)).unwrap();
    }
    fs::rename(cwd.join("tools"), cwd.join("original")).unwrap();
    fs::write(
        &log,
        markers.values().cloned().collect::<Vec<_>>().join("\n"),
    )
    .unwrap();
    let cli_log = |name: &str| -> serde_json::Value {
        let output =
            std::process::Command::new(std::env::var_os("YINZ_COMPILATION_WORKER").unwrap())
                .current_dir(&cwd)
                .env("TMPDIR", &cwd)
                .env("YINZ_SOCKET_DIR", cwd.join("no-sessions"))
                .env_remove("YINZ_SESSION_NAME")
                .env_remove("YINZ_PANE_REF")
                .arg("--data-dir")
                .arg(&data)
                .arg("--config")
                .arg(&config)
                .args(["plugins", "log", name, "--json"])
                .output()
                .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let missing = cwd.join("missing");
    for (user_root, site_root, selected, linked) in [
        (&missing, Some(&site), &site, false),
        (&user, Some(&site), &user, false),
        (&custom, None, &custom, false),
        (&custom, None, &custom, true),
    ] {
        if linked {
            std::os::unix::fs::symlink(user.join("tools"), cwd.join("tools")).unwrap();
        }
        *env.log_roots.lock().unwrap() = crate::LogRoots {
            user: Some(user_root.clone()),
            site: site_root.cloned(),
        };
        fs::write(&config,format!(
            "user_plugin_dir {selected:?}\nplugins {{ example location=\"file:tools\"; script location=\"file:keys.scm\"; }}\n"
        )).unwrap();
        let manifest = if linked { &user } else { selected }.join("tools/plugin.kdl");
        for (name, path) in [
            ("./tools", manifest.clone()),
            ("./tools/plugin.kdl", manifest.clone()),
            ("example", manifest),
            ("./keys.scm", cwd.join("keys.scm")),
            ("./current", user.join("keys.scm")),
            ("file:current", user.join("keys.scm")),
            ("./current.v2", user.join("keys.scm")),
            ("file:current.v2", user.join("keys.scm")),
            ("script", selected.join("keys.scm")),
        ] {
            let api = plugin_log_lines(&env, name, 100, &log).unwrap();
            assert_eq!(api, markers[&path].clone() + "\n", "{name} {selected:?}");
            let result = cli_log(name);
            assert_eq!(result["output"], api);
            assert_eq!(result["historical"], true);
            assert!(result["runtime"].as_str().unwrap().contains("unknown"));
        }
    }
    let source = custom.join("agent-policy.scm");
    fs::write(&source, "").unwrap();
    let file = LogIdentity::new(&RunPluginLocation::File(source.clone()), &source, &cwd).marker();
    let builtin = LogIdentity::new(
        &RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("agent-policy")),
        &source,
        &cwd,
    )
    .marker();
    fs::write(&log, format!("{file} managed\n{builtin} builtin\n")).unwrap();
    assert_eq!(
        plugin_log_lines(&env, "agent-policy", 100, &log).unwrap(),
        format!("{file} managed\n{builtin} builtin\n"),
    );
    assert_eq!(
        cli_log("agent-policy")["output"],
        format!("{builtin} builtin\n")
    );
    assert_eq!(
        cli_log("agent-policy.scm")["output"],
        format!("{file} managed\n")
    );
}

impl crate::plugin_map::PluginEnv {
    pub(crate) fn test_log_lines(
        &self,
        name: &str,
        log: &std::path::Path,
    ) -> anyhow::Result<String> {
        plugin_log_lines(self, name, 100, log)
    }
}
