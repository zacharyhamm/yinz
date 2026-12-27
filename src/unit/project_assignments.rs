//! The project assigned to a tab, and the kind registered for a pane, belong to one session. They
//! follow it through a rename and end with it, whatever the next session is called.
use super::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};

const PANE: &str = "terminal_0";

/// Ask again while the session is still starting or being renamed.
fn eventually<T>(what: &str, mut ask: impl FnMut() -> Result<T, String>) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match ask() {
            Ok(answer) => return answer,
            Err(error) => assert!(std::time::Instant::now() < deadline, "{what}: {error}"),
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn configured() -> Session {
    let session = Session::new();
    fs::create_dir(session.0.path().join("project")).unwrap();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes false\nplugins { project-store location=\"yinz:project-store\" { shared true; }; agent-service location=\"yinz:agent-service\" { shared true; }; }\nload_plugins clear-defaults=true { project-store; agent-service; }\n",
    )
    .unwrap();
    session
}

/// Start, recreate or resurrect a session, with one shell outside of the project.
fn start(session: &Session, name: &str, more: &[&str]) {
    let mut args = more.to_vec();
    args.extend([
        "--layout-string",
        "layout { pane command=\"/bin/cat\"; }",
        "attach",
        "--create-background",
        name,
    ]);
    session.success(&args);
    session.wait_for_pane_list_in(name, "the terminal of the layout", |panes| {
        panes.iter().any(|pane| pane["is_plugin"] == false)
    });
}

fn ask(session: &Session, name: &str, args: &[&str]) -> Result<Value, String> {
    let out = session
        .command()
        .args(["--session", name])
        .args(args)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|error| error.to_string())
}

fn context(session: &Session, name: &str) -> Value {
    eventually("the context of the pane", || {
        ask(session, name, &["action", "context", "--pane-id", "0"])
    })
}

fn is_listed(session: &Session, name: &str) -> bool {
    // It refuses until the folders of all panes are probed.
    let listed = eventually("the agents of the project", || {
        ask(
            session,
            name,
            &["agent", "list", "--project", "work", "--json"],
        )
    });
    let agents = listed["agents"].as_array().unwrap();
    agents.iter().any(|agent| agent["pane_id"] == PANE)
}

fn report(session: &Session, name: &str, state: &str) {
    eventually("the agent of the pane", || {
        let out = session
            .command()
            .args(["--session", name, "action", "agent-report"])
            .args(["--pane-id", PANE, "--kind", "codex", "--state", state])
            .output()
            .unwrap();
        out.status
            .success()
            .then_some(())
            .ok_or_else(|| String::from_utf8_lossy(&out.stderr).into_owned())
    });
}

/// Assign the pane's tab to the project, and register a kind for the pane.
fn assign(session: &Session, name: &str) {
    let tab = context(session, name)["tab_id"].to_string();
    let root = session.0.path().join("project");
    for args in [
        &[
            "action",
            "project-remember",
            "work",
            "--root",
            root.to_str().unwrap(),
        ][..],
        &["action", "project-assign", "work", "--tab-id", &tab],
        &["agent", "register", "0", "reviewer"],
    ] {
        eventually("the setup of the session", || ask(session, name, args));
    }
    assert_assigned(session, name);
}

fn assert_assigned(session: &Session, name: &str) {
    assert_eq!(context(session, name)["project"], "work");
    assert!(is_listed(session, name));
}

/// The session has the pane and tab ids of an earlier one, and nothing else of it.
fn assert_inherits_nothing(session: &Session, name: &str) {
    let context = context(session, name);
    assert_eq!(context["pane"]["pane_id"], 0, "{context}");
    assert_eq!(context["tab_id"], 0, "{context}");
    assert_eq!(context["project"], Value::Null, "{context}");
    report(session, name, "idle");
    assert!(!is_listed(session, name));
}

/// Every stored assignment and kind, as (incarnation, tab or pane id).
fn stored(session: &Session) -> [Vec<(String, i64)>; 2] {
    use yinz_types::plugin_data::{DataValue, FetchRequest};
    let data = session.0.path().join("data/yinz");
    let store = yinz_storage::plugin_data_store::PluginDataStore::new(&data);
    [
        ("session_tab_project", "tab_id"),
        ("session_agent_kind", "pane_id"),
    ]
    .map(|(entity, id)| {
        let request = FetchRequest::entity(entity).select(["incarnation", id]);
        let rows = store.fetch("shared:yinz", &request).unwrap().rows;
        rows.into_iter()
            .map(|row| match <[DataValue; 2]>::try_from(row).unwrap() {
                [DataValue::Text(incarnation), DataValue::Int(id)] => (incarnation, id),
                row => panic!("unexpected row {row:?}"),
            })
            .collect()
    })
}

/// The events of `agent watch --project work --json`, from its start on.
struct Watch {
    process: std::process::Child,
    events: yinz_test_support::Watched<Vec<Value>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    fn start(session: &Session, name: &str) -> Self {
        let mut process = session
            .command()
            .args(["--session", name, "agent", "watch"])
            .args(["--project", "work", "--json"])
            .spawn()
            .unwrap();
        let events = yinz_test_support::Watched::new(Vec::new());
        let (seen, output) = (events.clone(), process.stdout.take().unwrap());
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let event: Value = serde_json::from_str(&line).unwrap();
                seen.lock().push(event["payload"].clone());
            }
        });
        let watch = Self {
            process,
            events,
            reader: Some(reader),
        };
        watch.wait_for("the start of the stream", |event| {
            event["event_type"] == "ready"
        });
        watch
    }
    fn wait_for(&self, what: &str, wanted: impl Fn(&Value) -> bool) {
        self.events.wait_until_described(
            what,
            Duration::from_secs(30),
            |events| events.iter().any(&wanted).then_some(()),
            |events| format!("{events:#?}"),
        );
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = self.reader.take().unwrap().join();
    }
}

#[test]
fn a_rename_keeps_them_and_frees_the_name() {
    let session = configured();
    start(&session, NAME, &[]);
    assign(&session, NAME);
    let rows = stored(&session);
    assert_eq!([rows[0].len(), rows[1].len()], [1, 1]);
    let watch = Watch::start(&session, NAME);

    eventually("rename after the checkpoint", || {
        let out = session.run(&["--session", NAME, "action", "rename-session", "renamed"]);
        if out.status.success() {
            return Ok(());
        }
        let error = String::from_utf8(out.stderr).unwrap();
        let busy = yinz_bus::background_jobs::CheckpointBusy;
        assert_eq!(error.trim(), format!("Failed to rename session: {busy}"));
        Err(error)
    });
    assert_assigned(&session, "renamed");
    assert_eq!(stored(&session), rows);
    report(&session, "renamed", "busy");
    watch.wait_for("the agent's next state under the new name", |event| {
        event["event_type"] == "state_changed"
            && event["session"] == "renamed"
            && event["pane_id"] == PANE
            && event["projects_resolved_for"] == json!(["work"])
    });

    // Another session takes the name while the first one lives.
    start(&session, NAME, &[]);
    assert_inherits_nothing(&session, NAME);
    assert_assigned(&session, "renamed");

    session.success(&[
        "--session",
        "renamed",
        "plugins",
        "reload",
        "yinz:agent-service",
    ]);
    assert_assigned(&session, "renamed");
    assert_eq!(stored(&session), rows);
}

#[test]
fn a_later_session_with_the_name_inherits_nothing() {
    let session = configured();
    start(&session, NAME, &[]);
    assign(&session, NAME);

    session.success(&["--session", NAME, "action", "save-session"]);
    session.success(&["kill-session", NAME]);
    assert!(session.checkpoint().contains("/bin/cat"));
    start(&session, NAME, &[]);
    assert_inherits_nothing(&session, NAME);

    assign(&session, NAME);
    session.success(&["delete-session", "--force", NAME]);
    start(&session, NAME, &[]);
    assert_inherits_nothing(&session, NAME);

    // A session can also get the name of an ended one by a rename.
    assign(&session, NAME);
    session.success(&["delete-session", "--force", NAME]);
    start(&session, "other", &[]);
    assert_inherits_nothing(&session, "other");
    session.success(&["--session", "other", "action", "rename-session", NAME]);
    assert_inherits_nothing(&session, NAME);
}

#[test]
fn servers_with_one_data_directory_and_name_keep_their_own() {
    let first = configured();
    let data = first.0.path().join("data/yinz");
    let second = configured();
    start(&first, NAME, &[]);
    assign(&first, NAME);
    // Another socket directory, so nothing says that the name is in use.
    start(&second, NAME, &["--data-dir", data.to_str().unwrap()]);
    let host = |session: &Session| context(session, NAME)["host_id"].clone();
    assert_eq!(host(&first), host(&second));
    assert_inherits_nothing(&second, NAME);

    second.success(&["kill-session", NAME]);
    assert_assigned(&first, NAME);
}
