//! Exercise the public commands as processes with redirected stdin and a real session.
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_yinz"));
    cmd.arg("--data-dir")
        .arg(dir.join("yinz"))
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_DATA_HOME", dir)
        .env("XDG_CACHE_HOME", dir)
        .env("YINZ_SOCKET_DIR", dir)
        .env("TMPDIR", dir)
        // Keep plugin caches and grants in one place across server restarts.
        .env("YINZ_TEST_CACHE_DIR", dir.join("cache"))
        // SDK builtins run from the server's own verified image, not from these.
        .env_remove("YINZ_COMPILATION_WORKER")
        .env_remove("YINZ_TEST_WORKER_GENERATION")
        .env_remove("YINZ")
        .env_remove("YINZ_SESSION_NAME")
        .env_remove("YINZ_PANE_ID")
        .env_remove("YINZ_PANE_REF")
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("one JSON value on stdout")
}

fn failure(output: Output, reason: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(reason), "{error}");
}

const SESSION: &str = "projects-test";
const OTHER_SESSION: &str = "projects-other";
const STORE: &str = "project-store location=\"yinz:project-store\" { shared true; }";

struct Session(tempfile::TempDir);
impl Session {
    fn new() -> Self {
        let session = Self::installed();
        session.start(SESSION, &format!("{STORE};"), "\"project-store\";");
        session
    }
    /// An installation without a running session.
    fn installed() -> Self {
        let session = Self(tempfile::tempdir().unwrap());
        let data = session.0.path().join("yinz");
        yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), &data).unwrap();
        assert!(!session.entrypoint().try_exists().unwrap());
        session
    }
    /// Where a release before the Rust plugin installed its Scheme entrypoint.
    fn entrypoint(&self) -> std::path::PathBuf {
        self.0
            .path()
            .join("yinz/plugins/builtins/project-store.scm")
    }
    fn log(&self) -> std::path::PathBuf {
        let user = nix::unistd::Uid::current();
        self.0.path().join(format!("yinz-{user}/yinz-log/yinz.log"))
    }
    fn start(&self, name: &str, plugins: &str, loaded: &str) {
        let dir = self.0.path();
        let config = dir.join("config.kdl");
        let layout = dir.join("layout.kdl");
        std::fs::write(&config, format!("plugins {{ {plugins} }}\nload_plugins clear-defaults=true {{ {loaded} }}\ndetachable_panes false\n")).unwrap();
        std::fs::write(&layout, "layout { pane command=\"/bin/sh\"; }\n").unwrap();
        let started = command(dir)
            .arg("--config")
            .arg(&config)
            .arg("--layout")
            .arg(&layout)
            .args(["attach", "--create-background", name])
            .output()
            .unwrap();
        assert!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
    }
    fn stop(&self, name: &str) {
        let stopped = command(self.0.path())
            .args(["kill-session", name])
            .output()
            .unwrap();
        assert!(stopped.status.success(), "{stopped:?}");
    }
    fn run(&self, name: &str, args: &[&str]) -> Output {
        command(self.0.path())
            .args(["--session", name])
            .args(args)
            .output()
            .unwrap()
    }
    fn action(&self, args: &[&str]) -> Output {
        self.action_in(SESSION, args)
    }
    fn action_in(&self, name: &str, args: &[&str]) -> Output {
        self.run(name, &[&["action"], args].concat())
    }
    fn projects(&self) -> Value {
        success(self.action(&["project-list"]))["projects"].take()
    }
    fn names(&self) -> Vec<String> {
        let projects = self.projects();
        let names = projects.as_array().unwrap().iter();
        names
            .map(|project| project["name"].as_str().unwrap().to_owned())
            .collect()
    }
    /// `yinz data fetch` or `yinz data apply` on the shared store.
    fn data(&self, operation: &str, request: &Value) -> Value {
        let mut child = command(self.0.path())
            .args(["--session", SESSION, "data", operation])
            .args(["--namespace", "shared:yinz", "--file", "-"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(request.to_string().as_bytes()).unwrap();
        drop(input);
        success(child.wait_with_output().unwrap())
    }
    fn rows(&self, entity: &str, columns: &[&str]) -> Value {
        let request =
            yinz_types::plugin_data::FetchRequest::entity(entity).select(columns.iter().copied());
        self.data("fetch", &serde_json::to_value(request).unwrap())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        for name in [SESSION, OTHER_SESSION] {
            let _ = command(self.0.path()).args(["kill-session", name]).output();
        }
    }
}

#[test]
fn projects_commands_return_json_and_failures_with_redirected_stdin() {
    let session = Session::new();
    success(session.action(&["project-remember", "work", "--root", "/work"]));
    assert_eq!(session.names(), ["work"]);
    success(session.action(&["project-rename", "work", "renamed"]));
    assert_eq!(session.names(), ["renamed"]);
    failure(
        session.action(&["project-forget", "missing"]),
        "unknown project",
    );
    success(session.action(&["project-forget", "renamed"]));
    assert_eq!(session.projects(), json!([]));
}

#[test]
fn projects_commands_report_a_missing_service() {
    let session = Session::installed();
    session.start(SESSION, "", "");
    for args in [
        &["project-list"][..],
        &["project-remember", "work", "--root", "/work"],
    ] {
        failure(
            session.action(args),
            "No running project-store instance; load it as a background plugin",
        );
    }
}

#[test]
fn projects_ignore_a_scheme_entrypoint_left_by_an_older_installation() {
    let session = Session::installed();
    // Loading this would fail, and so would every command below.
    std::fs::write(session.entrypoint(), "(error \"obsolete entrypoint\")").unwrap();
    session.start(SESSION, &format!("{STORE};"), "\"project-store\";");
    success(session.action(&["project-remember", "work", "--root", "/work"]));
    assert_eq!(session.names(), ["work"]);
}

/// Sends project-store requests as another plugin, and lists the messages that plugins sent it.
const PLUGIN_CALLER: &str = r#"
(define received "")
(define (load configuration)
  (yinz-wait-for-permissions '("ReadCliPipes" "MessageAndLaunchOtherPlugins")))
(define (request name op args)
  (yinz-command (hash "MessageToPlugin" (hash
    "plugin_url" "yinz:project-store" "destination_plugin_id" json-null
    "plugin_config" (hash "shared" "true")
    "message_name" name
    "message_payload" (yinz-json-string (hash "op" op "args" args "structured_reply" #t))
    "message_args" (hash) "new_plugin_args" json-null "floating_pane_coordinates" json-null))))
(define (pipe message)
  (define source (hash-ref message "source"))
  (if (and (hash? source) (hash-contains? source "Cli"))
    (let ([id (hash-ref source "Cli")])
      (when (equal? (hash-ref message "name") "send")
        (request "store_mutate" "project_remember" (hash "name" "intruder" "root" "/intruder"))
        (request "store_mutate" "project_forget" (hash "name" "work"))
        (request "store_query" "project_list" (hash)))
      (yinz-command (hash "CliPipeOutput" (list id received)))
      (yinz-command (hash "UnblockCliPipeInput" id)))
    (set! received (string-append received (hash-ref message "name") " ")))
  #f)
"#;

#[test]
fn projects_requests_from_plugins_get_no_reply_and_write_nothing() {
    let session = Session::installed();
    let caller = session.0.path().join("caller.scm");
    std::fs::write(&caller, PLUGIN_CALLER).unwrap();
    let location = format!("file:{}", caller.canonicalize().unwrap().display());
    let cache = session.0.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        cache.join("permissions.kdl"),
        format!("\"{location}\" {{\n    ReadCliPipes\n    MessageAndLaunchOtherPlugins\n}}\n"),
    )
    .unwrap();
    session.start(
        SESSION,
        &format!("{STORE}; caller location=\"{location}\" {{ shared true; }};"),
        "\"project-store\"; \"caller\";",
    );
    success(session.action(&["project-remember", "work", "--root", "/work"]));
    let before = session.rows("project", &["id", "rev", "name", "root"]);
    let pipe = |name| {
        let output = session.action(&["pipe", "--plugin", "caller", "--name", name, "--", ""]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    // project-store announces itself to every plugin when it loads.
    let announced = pipe("received");
    pipe("send");
    // project-store handles messages in order, so this answer follows the plugin's three.
    assert_eq!(session.names(), ["work"]);
    assert_eq!(
        session.rows("project", &["id", "rev", "name", "root"]),
        before
    );
    assert_eq!(pipe("received"), announced, "the plugin got a reply");
    let log = std::fs::read_to_string(session.log()).unwrap();
    assert!(!log.contains("failed to resolve pipe destination"), "{log}");
}

/// Two servers share one database, so their edits race outside any one plugin's queue.
#[test]
fn projects_edits_from_concurrent_clients_persist_or_report_a_conflict() {
    const CLIENTS: usize = 8;
    let session = Session::new();
    session.start(OTHER_SESSION, &format!("{STORE};"), "\"project-store\";");
    success(session.action(&["project-remember", "shared", "--root", "/shared"]));
    let barrier = std::sync::Barrier::new(CLIENTS);
    let edits: Vec<_> = std::thread::scope(|scope| {
        let clients: Vec<_> = (0..CLIENTS)
            .map(|client| {
                let (session, barrier) = (&session, &barrier);
                scope.spawn(move || {
                    let server = [SESSION, OTHER_SESSION][client % 2];
                    barrier.wait();
                    ["shared".to_owned(), format!("own-{client}")].map(|name| {
                        let (root, trees) = (format!("/{name}"), format!("trees-{client}"));
                        let args = [
                            "project-remember",
                            &name,
                            "--root",
                            &root,
                            "--worktree-dir",
                            &trees,
                        ];
                        (
                            name.clone(),
                            trees.clone(),
                            session.action_in(server, &args),
                        )
                    })
                })
            })
            .collect();
        clients
            .into_iter()
            .flat_map(|client| client.join().unwrap())
            .collect()
    });
    let projects = session.rows("project", &["name", "worktree_dir"]);
    let stored = |name: &str| {
        let rows = projects["rows"].as_array().unwrap().iter();
        let mut values = rows.map(|row| row.as_array().unwrap_or_else(|| panic!("{projects}")));
        values
            .find(|row| row[0]["Text"] == name)
            .map(|row| row[1]["Text"].as_str().unwrap())
    };
    let mut shared = Vec::new();
    for (name, trees, output) in edits {
        if !output.status.success() {
            failure(output, "the row was written by somebody else first");
            if name != "shared" {
                assert_eq!(stored(&name), None, "a refused edit of {name} was stored");
            }
            continue;
        }
        success(output);
        if name == "shared" {
            shared.push(trees);
        } else {
            assert_eq!(stored(&name), Some(trees.as_str()), "{name} was lost");
        }
    }
    let last = stored("shared").unwrap();
    assert!(
        shared.iter().any(|trees| trees == last),
        "{last:?} is not from one of the accepted edits {shared:?}"
    );
    // Whichever server wrote last, both serve the same registry.
    assert_eq!(
        success(session.action_in(OTHER_SESSION, &["project-list"]))["projects"],
        session.projects()
    );
}

#[test]
fn projects_legacy_runs_and_import_markers_survive_a_restart() {
    let session = Session::installed();
    // The file that held the registry before the database.
    let cache = session
        .0
        .path()
        .join("cache/yinz:project-store/plugin_cache");
    std::fs::create_dir_all(&cache).unwrap();
    let legacy_file = |name: &str| {
        let projects = json!({ name: {"name": name, "root": format!("/{name}")} });
        std::fs::write(cache.join("projects.json"), projects.to_string()).unwrap();
    };
    legacy_file("imported");
    let start = || session.start(SESSION, &format!("{STORE};"), "\"project-store\";");
    start();
    assert_eq!(session.names(), ["imported"]);
    success(session.action(&["project-remember", "work", "--root", "/work"]));
    success(session.action(&["project-forget", "imported"]));

    // Rows from before runs and markers named their host, with the timeline in the payload.
    let mut run = json!({
        "id": "legacy-run", "pane_id": 1, "yinz_session_name": SESSION, "session_id": "conversation",
        "kind": "codex", "cwd": "/work", "started_at_ms": 1, "ended_at_ms": 2,
        "outcome": "completed", "revision": 1,
    });
    let header = run.to_string();
    run["entries"] = json!([{"revision": 1, "kind": "prompt", "text": "legacy words"}]);
    let put = |entity: &str, uid: &str, values: Value| json!({"Put": {"entity": entity, "uid": uid, "values": values, "expect_rev": 0}});
    session.data(
        "apply",
        &json!([
            put(
                "agent_run",
                "legacy-run",
                json!([
                    ["pane_id", {"Int": 1}], ["session_id", {"Text": "conversation"}],
                    ["yinz_session_name", {"Text": SESSION}], ["host_id", {"Text": ""}],
                    ["kind", {"Text": "codex"}], ["active", {"Bool": false}],
                    ["started_at_ms", {"Int": 1}], ["header", {"Text": header}],
                    ["payload", {"Text": run.to_string()}],
                ])
            ),
            put(
                "import_marker",
                "projects",
                json!([["what", {"Text": "projects"}], ["host_id", {"Text": ""}]])
            ),
        ]),
    );
    let stored = || {
        [
            session.rows("project", &["id", "rev", "name", "root"]),
            session.rows("agent_run", &["id", "rev", "uid", "host_id", "payload"]),
            session.rows("import_marker", &["id", "rev", "uid", "what", "host_id"]),
        ]
    };
    let before = stored();
    assert_eq!(before[2]["rows"].as_array().unwrap().len(), 2);

    session.stop(SESSION);
    legacy_file("imported-again");
    start();
    assert_eq!(session.names(), ["work"]);
    assert_eq!(stored(), before);
    let runs = success(session.run(SESSION, &["agent", "runs"]));
    assert_eq!(runs["runs"][0]["run_id"], "legacy-run", "{runs}");
    let run = success(session.run(SESSION, &["agent", "run", "legacy-run"]));
    assert!(run.to_string().contains("legacy words"), "{run}");
}

#[test]
fn projects_skill_install_defaults_and_all_preserve_retired_files() {
    for selection in [&[][..], &["--agent", "all"][..]] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let install = |args: &[&str]| {
            command(root)
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("PI_CODING_AGENT_DIR")
                .env("HOME", root)
                .env("XDG_CONFIG_HOME", root)
                .env("CODEX_HOME", root.join("custom codex"))
                .args(["skills", "install", "yinz-sessions"])
                .args(selection)
                .args(args)
                .output()
                .unwrap()
        };
        if selection.is_empty() {
            assert!(!install(&["--agent", "opencode"]).status.success());
            assert!(!String::from_utf8_lossy(&install(&["--help"]).stdout).contains("opencode"));
        }
        let relative = "skills/yinz-sessions/SKILL.md";
        let paths = [".claude", "custom codex", ".pi/agent", "muse", ".gemini"]
            .map(|d| root.join(d).join(relative));
        let dry = install(&["--dry-run"]);
        assert!(dry.status.success());
        let text = String::from_utf8(dry.stdout).unwrap();
        assert_eq!(text.lines().count(), paths.len(), "{text}");
        for p in &paths {
            assert!(!p.exists());
            assert!(
                text.lines()
                    .any(|line| line == format!("Would install: {}", p.display())),
                "{text}"
            );
        }
        assert!(install(&[]).status.success());
        assert!(!root.join("opencode").exists());
        let old = root.join("opencode").join(relative);
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, "old").unwrap();
        let unrelated = root.join("opencode/custom");
        std::fs::write(&unrelated, "keep").unwrap();
        let expected = include_bytes!("../../assets/skills/yinz-sessions/SKILL.md");
        for p in &paths {
            assert_eq!(std::fs::read(p).unwrap(), expected);
        }
        assert!(install(&[]).status.success());
        std::fs::write(&paths[1], "custom").unwrap();
        assert!(!install(&[]).status.success());
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"custom");
        let forced = install(&["--force"]);
        assert!(forced.status.success());
        assert!(!String::from_utf8_lossy(&forced.stdout).contains("opencode"));
        assert_eq!(std::fs::read(&paths[1]).unwrap(), expected);
        assert_eq!(std::fs::read(old).unwrap(), b"old");
        assert_eq!(std::fs::read(unrelated).unwrap(), b"keep");
    }
}
