use crate::background_worker::{
    tests::{Live, Step, Task, A_BYTES, BOTH, B_BYTES},
    Message,
};

use super::plugins::plugin_log_lines;
use crate::reply_verifier as rv;
use crate::steel::SteelPlugin;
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
    let mut plugin = SteelPlugin::new(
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
            .spawn("task".into(), &source, &path, worker_env, None)
            .unwrap();
        drop(scope);
        let generation = workers.generations().unwrap()[0];
        workers
            .post("task", env.client_id, "job".into(), "".into())
            .unwrap();
        let client = env.client_id;
        let _plugin = SteelPlugin::new(&source, &path, env, Default::default()).unwrap();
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
    env.user_plugin_dir = Some(scripts);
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
                .spawn("task".into(), source, &path, env, None)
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
    plugin: SteelPlugin,
    tag: String,
    ticks: Inbox<crate::PluginInstruction>,
    server: Inbox<ServerInstruction>,
    dir: tempfile::TempDir,
    // Release the verifier after the plugin, including on unwind.
    direct: rv::Direct,
}

impl Host {
    fn start(source: &str, repl: bool) -> Self {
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
        let plugin = SteelPlugin::new(source, &path, env, Default::default()).unwrap();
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
    let error = SteelPlugin::new(source, &path, env, Default::default())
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
    Host::start(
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
    let mut host = Host::start(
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
        let host = Host::start(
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
                        Event::Timer(yinz_types::units::FractionalSeconds::new(0.0))
                    );
                    3
                ],
                assets,
                senders.clone(),
                &Default::default(),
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
        host.plugin.next_repl_poll = Some(|_| Err(reserve_error()));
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
    host.plugin.next_repl_poll = Some(|worker| {
        worker.interruption_handle().interrupt();
        let result = worker.repl_poll();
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
    let mut host = Host::start(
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
        Live::new(&format!(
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
        ))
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
