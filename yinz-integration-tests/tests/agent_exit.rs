#![forbid(unsafe_code)]
#![cfg(unix)]
//! The default `agent_exit` hook over a held agent pane, with real Git repositories.
//! The view runs from the verified server image, as it does for users.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    default_timeout, keys, GridSnapshot, LayoutInfo, TestRunner, TestSession,
};
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
use yinz_test_support::write_warm_script;
use yinz_types::{
    agent::{
        control::{AgentOutcome, AgentPlacement, AgentRequest, AgentResponse, AgentRestartSession},
        AgentSpawnSpec,
    },
    pane_size::Size,
};

const DELETE: &[u8] = b"\x1b[3~";
const OFFER: &str = "Delete: Delete worktree & branch and close pane";
const CONFIRM: &str = "Delete again: confirm deletion. Esc: cancel.";
const OTHER_PANE: &str = "other pane$";

/// A repository whose `topic` branch is checked out in a secondary worktree.
struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let fixture = Self { root };
        fs::create_dir(fixture.repo()).unwrap();
        fixture.git(&["init", "--quiet", "--initial-branch=main"]);
        // The plugin's own Git commands read these too.
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            fixture.git(&["config", key, value]);
        }
        fixture.git(&["commit", "--quiet", "--allow-empty", "-m", "base"]);
        let topic = fixture.topic();
        fixture.git(&[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "topic",
            topic.to_str().unwrap(),
        ]);
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().canonicalize().unwrap().join(name)
    }

    fn repo(&self) -> PathBuf {
        self.path("repo")
    }

    fn topic(&self) -> PathBuf {
        self.path("topic")
    }

    fn run_git(&self, directory: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) {
        let output = self.run_git(&self.repo(), args);
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    fn commit_topic(&self) {
        let args = ["commit", "--quiet", "--allow-empty", "-m", "topic"];
        let output = self.run_git(&self.topic(), &args);
        assert!(output.status.success(), "{output:?}");
    }

    fn revision(&self, reference: &str) -> Option<String> {
        let output = self.run_git(
            &self.repo(),
            &["rev-parse", "--verify", "--quiet", reference],
        );
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).unwrap())
    }

    fn assert_preserved(&self, revision: &Option<String>) {
        assert!(revision.is_some());
        assert!(self.topic().join(".git").is_file(), "the worktree is gone");
        assert_eq!(self.revision("refs/heads/topic"), *revision);
    }

    /// An agent that ends with its first line of input. A question for its version is not a run.
    fn agent(&self) -> PathBuf {
        // The host restarts only commands that it recognizes as agents.
        let agent = self.path("claude");
        let runs = self.runs_file();
        write_warm_script(
            &agent,
            &format!(
                "[ \"$1\" != --version ] || exit 0\n\
                 printf 'agent running\\n'\n\
                 echo \"$YINZ_PANE_ID\" >> '{}'\n\
                 read -r _",
                runs.display()
            ),
        );
        agent
    }

    /// Start a session whose agent has exited, with the hook's view over its pane.
    fn exited_agent(&self) -> TestSession {
        let agent = self.agent();
        let layout = format!(
            "layout {{\n pane command=\"{}\" cwd=\"{}\" focus=true\n pane\n}}",
            agent.display(),
            self.topic().display()
        );
        let size = Size {
            rows: 50,
            cols: 150,
        };
        let yinz = TestRunner::new(size)
            .with_layout(LayoutInfo::Stringified(layout))
            .start_with_plugin_server(&format!("printf '{OTHER_PANE} '\nexec cat"));
        yinz.wait_until("the agent and the other pane run", |screen| {
            screen.contains("agent running") && screen.contains(OTHER_PANE)
        });
        wait_for("the first run marker", || self.runs().len() == 1);
        let pane_id = self.agent_pane();
        let (code, reported) = yinz.run_cli_action_reporting(CliAction::AgentReport {
            pane_id: Some(format!("terminal_{pane_id}")),
            kind: Some("claude".into()),
            state: Some("idle".into()),
            detail: None,
            cwd: None,
            hook_json: false,
            clear: false,
            run_id: None,
        });
        assert_eq!(code, 0, "{reported}");
        let listed = terminals(&yinz);
        let pane = listed.iter().find(|pane| pane["id"] == pane_id).unwrap();
        assert_eq!(pane["agent"]["kind"], "claude", "{pane}");
        yinz.send_stdin(&keys::ENTER);
        wait_for_text(&yinz, OFFER);
        yinz
    }

    fn runs_file(&self) -> PathBuf {
        self.path("runs")
    }

    /// The pane ID of every run of the agent.
    fn runs(&self) -> Vec<String> {
        fs::read_to_string(self.runs_file())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn agent_pane(&self) -> u64 {
        self.runs()[0].parse().unwrap()
    }
}

/// Wait for a change outside the screen.
fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + default_timeout();
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Compare letters and digits only, so wrapping and pane frames do not matter.
fn shows(screen: &GridSnapshot, text: &str) -> bool {
    let plain = |text: &str| -> String { text.chars().filter(|c| c.is_alphanumeric()).collect() };
    plain(&screen.lines().concat()).contains(&plain(text))
}

fn wait_for_text(yinz: &TestSession, text: &str) {
    yinz.wait_until(text, |screen| shows(screen, text));
}

fn confirm_deletion(yinz: &TestSession) {
    yinz.send_stdin(DELETE);
    wait_for_text(yinz, CONFIRM);
    yinz.send_stdin(DELETE);
}

fn terminals(yinz: &TestSession) -> Vec<serde_json::Value> {
    let (code, listed) = yinz.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{listed}");
    let panes: Vec<serde_json::Value> = serde_json::from_str(&listed).unwrap();
    panes
        .into_iter()
        .filter(|pane| pane["is_plugin"] == false)
        .collect()
}

#[test]
fn refused_cleanup_keeps_the_worktree_and_restarts_the_same_pane() {
    let fixture = Fixture::new();
    fixture.commit_topic();
    let revision = fixture.revision("refs/heads/topic");
    let untracked = fixture.topic().join("untracked");
    fs::write(&untracked, "work in progress").unwrap();
    let mut yinz = fixture.exited_agent();

    confirm_deletion(&yinz);
    wait_for_text(&yinz, "Worktree has uncommitted changes");
    fixture.assert_preserved(&revision);
    assert_eq!(fs::read_to_string(&untracked).unwrap(), "work in progress");

    fs::remove_file(&untracked).unwrap();
    confirm_deletion(&yinz);
    wait_for_text(&yinz, "Cannot verify commits merged into local main");
    fixture.assert_preserved(&revision);

    assert_eq!(fixture.runs().len(), 1);
    yinz.send_stdin(&keys::ENTER);
    wait_for("the second run marker", || fixture.runs().len() == 2);
    let runs = fixture.runs();
    assert_eq!(runs[0], runs[1], "the agent must restart in its own pane");
    yinz.wait_until("the restarted agent replaces the view", |screen| {
        screen.contains("agent running") && !shows(screen, "retry cleanup")
    });
    yinz.quit();
}

fn ask(yinz: &TestSession, request: AgentRequest) -> AgentResponse {
    let paths = yinz_integration_tests::test_env::paths();
    let socket = paths.socket_dir().join(yinz.session_name());
    let socket = yinz_ipc::consts::ipc_connect(&socket).unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(socket);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    receiver.set_recv_timeout(Some(default_timeout())).unwrap();
    sender
        .send_client_msg(ClientToServerMsg::AgentControl(request))
        .unwrap();
    loop {
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::AgentControl(response), _) => return response,
            IpcRecv::Msg(..) => {},
            _ => panic!("the session did not answer"),
        }
    }
}

/// A launched agent never starts outside its own folder. When that folder is gone, a restart has
/// to say so in the pane, which must stay ready for another restart.
#[test]
fn a_restart_without_the_agents_folder_names_it_and_can_be_repeated() {
    let fixture = Fixture::new();
    let agent = fixture.agent();
    let mut yinz = TestRunner::new(Size {
        rows: 50,
        cols: 150,
    })
    .start_with_plugin_server(&format!("printf '{OTHER_PANE} '\nexec cat"));
    yinz.wait_until("the shell runs", |screen| screen.contains(OTHER_PANE));
    let launched = ask(
        &yinz,
        AgentRequest::Spawn {
            placement: AgentPlacement::Automatic,
            spec: AgentSpawnSpec {
                kind: Some("claude".into()),
                command: Some(agent.to_str().unwrap().into()),
                ..Default::default()
            },
            cwd: Some(fixture.topic()),
            project: None,
            remote_host: None,
        },
    );
    assert_eq!(launched.outcome, AgentOutcome::Ok, "{launched:?}");
    let pane_id = launched.spawned.unwrap().pane_id;
    wait_for("the first run marker", || fixture.runs().len() == 1);
    let state = || {
        let listed = terminals(&yinz);
        let pane = listed
            .iter()
            .find(|pane| pane["id"] == fixture.agent_pane());
        pane.unwrap().clone()
    };
    let end_run = || {
        let (code, answer) = yinz.run_cli_action_reporting(CliAction::WriteChars {
            chars: "\n".into(),
            pane_id: Some(pane_id.to_string()),
        });
        assert_eq!(code, 0, "{answer}");
        wait_for("the agent to exit", || state()["exit_status"] == 0);
    };
    let restart = || {
        let session = AgentRestartSession::Fresh;
        let answer = ask(
            &yinz,
            AgentRequest::Restart {
                pane_id,
                prompt: None,
                session,
            },
        );
        assert_eq!(answer.outcome, AgentOutcome::Ok, "{answer:?}");
    };
    end_run();

    let moved = fixture.path("moved");
    fs::rename(fixture.topic(), &moved).unwrap();
    // The second attempt finds the pane as ready as the first one did.
    for _ in 0..2 {
        restart();
        wait_for("the pane to be held again", || state()["exit_status"] == 2);
        let pane = state();
        assert_eq!(pane["is_held"], true, "{pane}");
        assert_eq!(pane["agent"]["state"], "Exited", "{pane}");
        let (code, shown) = yinz.run_cli_action_reporting(CliAction::DumpScreen {
            path: None,
            full: true,
            pane_id: Some(pane_id.to_string()),
            ansi: false,
        });
        assert_eq!(code, 0, "{shown}");
        let shown: String = shown.split_whitespace().collect();
        let reason = format!(
            "theworkingdirectoryismissingorisnotadirectory:{}",
            fixture.topic().display()
        );
        assert!(shown.contains(&reason), "{shown}");
    }
    assert_eq!(fixture.runs().len(), 1, "the agent ran in another folder");

    fs::rename(&moved, fixture.topic()).unwrap();
    restart();
    wait_for("the second run marker", || fixture.runs().len() == 2);
    end_run();
    yinz.quit();
}

#[test]
fn ignored_files_that_change_after_the_confirmation_keep_the_worktree() {
    let fixture = Fixture::new();
    let revision = fixture.revision("refs/heads/topic");
    fs::write(fixture.repo().join(".git/info/exclude"), "*.env\n").unwrap();
    let (local, other) = (
        fixture.topic().join("local.env"),
        fixture.topic().join("other.env"),
    );
    fs::write(&local, "only here").unwrap();
    let mut yinz = fixture.exited_agent();

    yinz.send_stdin(DELETE);
    wait_for_text(&yinz, "Also deletes 1 ignored entry: local.env");
    wait_for_text(&yinz, CONFIRM);
    fs::write(&other, "also only here").unwrap();
    yinz.send_stdin(DELETE);
    wait_for_text(&yinz, "The ignored files changed");
    fixture.assert_preserved(&revision);
    assert_eq!(fs::read_to_string(&local).unwrap(), "only here");
    assert_eq!(fs::read_to_string(&other).unwrap(), "also only here");

    yinz.send_stdin(DELETE);
    wait_for_text(
        &yinz,
        "Also deletes 2 ignored entries: local.env, other.env",
    );
    wait_for_text(&yinz, CONFIRM);
    yinz.send_stdin(DELETE);
    wait_for("the worktree to be removed", || !fixture.topic().exists());
    yinz.quit();
}

#[test]
fn a_base_that_is_another_name_of_the_branch_proves_nothing() {
    let fixture = Fixture::new();
    fixture.commit_topic();
    fixture.git(&["checkout", "--quiet", "--detach"]);
    fixture.git(&["branch", "--quiet", "-D", "main"]);
    fixture.git(&["symbolic-ref", "refs/heads/main", "refs/heads/topic"]);
    let revision = fixture.revision("refs/heads/topic");
    let mut yinz = fixture.exited_agent();

    confirm_deletion(&yinz);
    yinz.wait_until("the deletion to end", |screen| !shows(screen, CONFIRM));
    fixture.assert_preserved(&revision);
    wait_for_text(&yinz, "This worktree has the base branch main checked out");
    yinz.quit();
}

#[test]
fn verified_cleanup_removes_the_worktree_and_closes_only_the_agent_pane() {
    let fixture = Fixture::new();
    let agent = fixture.topic();
    let mut yinz = fixture.exited_agent();
    let pane_id = fixture.agent_pane();
    assert!(terminals(&yinz).iter().any(|pane| pane["id"] == pane_id));

    confirm_deletion(&yinz);
    yinz.wait_until("the view closes", |screen| {
        !shows(screen, CONFIRM) && screen.contains(OTHER_PANE)
    });
    wait_for("the agent pane to close", || {
        !terminals(&yinz).iter().any(|pane| pane["id"] == pane_id)
    });
    assert!(!agent.exists());
    assert_eq!(fixture.revision("refs/heads/topic"), None);
    assert_eq!(fixture.runs().len(), 1);

    // The other pane keeps the session usable.
    assert_eq!(terminals(&yinz).len(), 1);
    yinz.send_stdin(b"still here");
    yinz.wait_until("the other pane takes input", |screen| {
        screen.contains("still here")
    });
    yinz.quit();
}

/// Lets the blocked fetch finish, also when the test fails, so that no Git process outlives it.
struct Release(PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, "");
    }
}

#[test]
fn fetch_that_finishes_after_its_deadline_proves_nothing() {
    let fixture = Fixture::new();
    fixture.commit_topic();
    let revision = fixture.revision("refs/heads/topic");
    // Only the remote's main contains the topic. A late fetch would prove the merge.
    let origin = fixture.path("origin.git");
    let origin = origin.to_str().unwrap();
    fixture.git(&["init", "--quiet", "--bare", origin]);
    fixture.git(&["push", "--quiet", origin, "topic:main"]);
    fixture.git(&["remote", "add", "origin", origin]);
    let upload_pack = fixture.path("upload-pack");
    let (blocked, release) = (fixture.path("blocked"), fixture.path("release"));
    write_warm_script(
        &upload_pack,
        &format!(
            "touch '{}'\n\
             attempts=0\n\
             while [ ! -e '{}' ]; do\n\
             attempts=$((attempts + 1))\n\
             [ \"$attempts\" -le 1200 ] || exit 1\n\
             sleep 0.05\n\
             done\n\
             exec git upload-pack \"$@\"",
            blocked.display(),
            release.display()
        ),
    );
    let upload_pack = upload_pack.to_str().unwrap();
    fixture.git(&["config", "remote.origin.uploadpack", upload_pack]);
    let mut yinz = fixture.exited_agent();
    // Dropped before the session, which waits for its processes.
    let release = Release(release);

    confirm_deletion(&yinz);
    wait_for("the fetch to block", || blocked.exists());
    wait_for_text(&yinz, "git timed out after 10000 ms");
    wait_for_text(&yinz, "Cannot verify commits merged into local main");
    fixture.assert_preserved(&revision);
    assert_eq!(fixture.revision("refs/remotes/origin/main"), None);

    drop(release);
    wait_for("the late fetch to finish", || {
        fixture.revision("refs/remotes/origin/main") == revision
    });
    yinz.send_stdin(DELETE);
    wait_for_text(&yinz, CONFIRM);
    fixture.assert_preserved(&revision);
    yinz.quit();
}
