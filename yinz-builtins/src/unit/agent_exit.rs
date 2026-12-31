use super::*;
use std::{cell::Cell, rc::Rc};
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::project_config::{ProjectConfig, Snapshot},
    v1::{Operation, Retire, Value},
    Actor,
};

const HEAD: &str = "0123456789012345678901234567890123456789";
const MOVED: &str = "1111111111111111111111111111111111111111";
const CONFIRM: &str = "Delete again: confirm deletion. Esc: cancel.";
const OFFER: &str = "Delete: Delete worktree & branch and close pane";
const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

/// A command the plugin must send next, and the host's answer.
type Scripted = (PluginCommand, Result<TypedReply, String>);

fn accepted(command: PluginCommand) -> Scripted {
    (command, Ok(TypedReply::Unit(())))
}

fn refused((command, _): Scripted) -> Scripted {
    (command, Err("not now".into()))
}

/// The harness fills in the context, which counts the commands sent so far.
fn git(args: &[&str]) -> Scripted {
    accepted(PluginCommand::RunCommand(
        ["git"]
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .collect(),
        BTreeMap::new(),
        "/".into(),
        BTreeMap::new(),
        Some(1_048_576),
        None,
    ))
}

fn root(directory: &str) -> Scripted {
    git(&[
        "-C",
        directory,
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
    ])
}

fn list(directory: &str) -> Scripted {
    git(&["-C", directory, "worktree", "list", "--porcelain", "-z"])
}

fn resolve(base: &str) -> Scripted {
    let reference = format!("refs/heads/{base}");
    git(&[
        "-C",
        "/repo",
        "rev-parse",
        "--symbolic-full-name",
        &reference,
    ])
}

fn fetch(base: &str) -> Scripted {
    let refspec = format!("+refs/heads/{base}:refs/remotes/origin/{base}");
    git(&["-C", "/repo", "fetch", "--no-tags", "origin", &refspec])
}

fn status() -> Scripted {
    git(&[
        "-C",
        "/repo/topic",
        "status",
        "--porcelain",
        "--untracked-files=all",
    ])
}

fn unmerged(reference: &str, head: &str) -> Scripted {
    let range = format!("{reference}..{head}");
    git(&["-C", "/repo", "rev-list", "--max-count=1", &range, "--"])
}

fn ignored() -> Scripted {
    git(&[
        "-C",
        "/repo/topic",
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "--no-empty-directory",
        "-z",
    ])
}

fn remove() -> Scripted {
    git(&["-C", "/repo", "worktree", "remove", "--", "/repo/topic"])
}

fn delete_branch(branch: &str, head: &str) -> Scripted {
    let reference = format!("refs/heads/{branch}");
    git(&["-C", "/repo", "update-ref", "-d", &reference, head])
}

fn timeout(seconds: f64) -> Scripted {
    accepted(PluginCommand::SetTimeout(FractionalSeconds::new(seconds)))
}

fn project(directory: &str, branch: Option<&str>, error: Option<&str>) -> Scripted {
    let snapshot = Snapshot {
        root: "/repo".into(),
        source: None,
        config: ProjectConfig {
            default_branch: branch.map(str::to_owned),
            ..Default::default()
        },
        error: error.map(str::to_owned),
    };
    let command = PluginCommand::ProjectConfigRead {
        directory: directory.into(),
    };
    (command, Ok(TypedReply::ProjectConfig(snapshot)))
}

fn subscribe() -> Scripted {
    let events = [
        EventType::Key,
        EventType::RunCommandResult,
        EventType::Timer,
        EventType::ModeUpdate,
    ];
    accepted(PluginCommand::Subscribe(events.into()))
}

fn close_pane() -> Scripted {
    accepted(PluginCommand::CloseTerminalPane(TerminalId::new(7)))
}

fn rerun_pane() -> Scripted {
    accepted(PluginCommand::RerunCommandPane(TerminalId::new(7)))
}

fn close_self() -> Scripted {
    accepted(PluginCommand::CloseSelf)
}

fn listing_of(head: &str, branch: &str) -> String {
    format!(
        "worktree /repo\0HEAD {HEAD}\0branch refs/heads/main\0\0\
         worktree /repo/topic\0HEAD {head}\0{branch}\0\0"
    )
}

fn listing() -> String {
    listing_of(HEAD, "branch refs/heads/topic")
}

fn primary_only() -> String {
    format!("worktree /repo\0HEAD {HEAD}\0branch refs/heads/main\0\0")
}

fn configuration(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn local(target: &str) -> BTreeMap<String, String> {
    configuration(&[
        ("agent_cwd", "/repo/topic"),
        ("agent_target", target),
        ("agent_pane_id", "7"),
    ])
}

struct View {
    test: Harness<AgentExit>,
    now: Rc<Cell<Duration>>,
    /// Commands scripted so far. The last one is the one that runs.
    runs: u64,
}

impl View {
    fn load(configuration: BTreeMap<String, String>, script: Vec<Scripted>) -> Self {
        let now = Rc::new(Cell::new(Duration::ZERO));
        let (start, time) = (Instant::now(), now.clone());
        let plugin = AgentExit::with_clock(move || start + time.get());
        assert!(AgentExit::pane(&configuration));
        let mut view = Self {
            test: Harness::start(plugin, parent()).unwrap(),
            now,
            runs: 0,
        };
        view.script(script);
        view.test.load(CLIENT, configuration, false).unwrap();
        view.test.verify().unwrap();
        view
    }

    /// A view that offers to delete `/repo/topic`.
    fn open(target: &str, listed: &str) -> Self {
        let mut view = Self::load(
            local(target),
            vec![
                subscribe(),
                project("/repo/topic", Some("main"), None),
                root("/repo/topic"),
            ],
        );
        view.succeed("/repo/topic\n", false, vec![list("/repo/topic")]);
        view.succeed(listed, true, vec![]);
        assert!(view.text().contains(OFFER));
        view
    }

    /// A view that shows the whole confirmation.
    fn confirming() -> Self {
        let mut view = Self::open("local", &listing());
        view.confirm(&listing());
        view
    }

    /// A view that waits for `git fetch`.
    fn fetching() -> Self {
        let mut view = Self::confirming();
        view.start_fetch("main");
        view
    }

    fn confirm(&mut self, listed: &str) {
        self.list_for_confirmation(listed, Some(""));
        assert!(self.text().contains(CONFIRM));
    }

    /// The first Delete. `files` is Git's list of ignored files, or None if that fails.
    fn list_for_confirmation(&mut self, listed: &str, files: Option<&str>) {
        self.key("Delete", vec![list("/repo")]);
        self.succeed(listed, false, vec![ignored()]);
        match files {
            Some(files) => self.succeed(files, true, vec![]),
            None => self.fail(128, "cannot list", true, vec![]),
        }
    }

    /// The commits are merged and there are still no ignored files, so the removal starts.
    fn prove(&mut self) {
        self.succeed("", false, vec![ignored()]);
        self.succeed("", false, vec![remove()]);
    }

    fn start_fetch(&mut self, base: &str) {
        self.resolve_base(Some(base), base, vec![fetch(base), timeout(10.0)]);
    }

    /// The second Delete, up to the commands that follow once the base is known to be a branch
    /// of its own.
    fn resolve_base(&mut self, configured: Option<&str>, base: &str, next: Vec<Scripted>) {
        let read = project("/repo/topic", configured, None);
        self.key("Delete", vec![read, resolve(base)]);
        self.succeed(&format!("refs/heads/{base}\n"), false, next);
    }

    /// Go from a running fetch, which fails, to the question whether local main has `head`.
    fn fail_fetch_and_verify(&mut self, listed: &str, head: &str) {
        self.fail(128, "origin unavailable", false, vec![list("/repo")]);
        self.succeed(listed, false, vec![status()]);
        self.succeed("", false, vec![unmerged("refs/heads/main", head)]);
    }

    fn script(&mut self, script: Vec<Scripted>) {
        for (mut command, reply) in script {
            if let PluginCommand::RunCommand(_, _, _, context, ..) = &mut command {
                self.runs += 1;
                context.insert("agent-exit".into(), self.runs.to_string());
            }
            match reply {
                Ok(reply) => self.test.expect(command, reply).unwrap(),
                Err(error) => self.test.expect_refused(command, &error).unwrap(),
            }
        }
    }

    /// Deliver an event, which must send exactly the scripted commands.
    fn deliver(&mut self, event: Event, redraw: bool, script: Vec<Scripted>) {
        self.script(script);
        let done = self.test.update(CLIENT, event.clone()).unwrap();
        self.test.verify().unwrap();
        assert_eq!(done.render_requested, redraw, "{event:?}");
    }

    fn key(&mut self, key: &str, script: Vec<Scripted>) {
        self.deliver(Event::Key(key.parse().unwrap()), true, script);
    }

    fn result(run: u64, code: Option<i32>, stdout: &str, stderr: &str) -> Event {
        Event::RunCommandResult(
            code,
            stdout.into(),
            stderr.into(),
            configuration(&[("agent-exit", &run.to_string())]),
        )
    }

    fn succeed(&mut self, stdout: &str, redraw: bool, script: Vec<Scripted>) {
        let event = Self::result(self.runs, Some(0), stdout, "");
        self.deliver(event, redraw, script);
    }

    fn fail(&mut self, code: i32, stderr: &str, redraw: bool, script: Vec<Scripted>) {
        let event = Self::result(self.runs, Some(code), "", stderr);
        self.deliver(event, redraw, script);
    }

    fn tick(&mut self, milliseconds: u64, redraw: bool, script: Vec<Scripted>) {
        self.now.set(Duration::from_millis(milliseconds));
        self.deliver(Event::Timer(FractionalSeconds::new(0.0)), redraw, script);
    }

    /// The text of every row. Each must be a positioned line inside the viewport.
    fn rows(&mut self, rows: usize, columns: usize) -> Vec<String> {
        let done = self.test.render(CLIENT, rows, columns).unwrap();
        self.test.verify().unwrap();
        let Ok(Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        let lines: Vec<_> = frame
            .split_terminator("\u{1b}\\")
            .enumerate()
            .map(|(row, line)| {
                let prefix = format!("\u{1b}Pytext;0/{row}/{columns}/1;");
                let bytes = line
                    .strip_prefix(&prefix)
                    .unwrap_or_else(|| panic!("unexpected component {line:?}"))
                    .split(',')
                    .filter(|byte| !byte.is_empty())
                    .map(|byte| byte.parse().unwrap())
                    .collect();
                String::from_utf8(bytes).unwrap()
            })
            .collect();
        assert!(lines.len() <= rows, "{lines:?}");
        lines
    }

    fn text(&mut self) -> String {
        self.rows(30, 200).join("\n")
    }

    fn assert_shows(&mut self, expected: &str) {
        let text = self.text();
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    /// Nothing was deleted and the agent's pane can still be restarted.
    fn assert_preserved(&mut self) {
        for recorded in self.test.commands() {
            match recorded.decoded.as_ref().unwrap() {
                PluginCommand::RunCommand(argv, ..) => {
                    assert!(
                        !argv
                            .iter()
                            .any(|arg| arg == "remove" || arg == "update-ref"),
                        "{argv:?}"
                    );
                },
                command => assert!(
                    !matches!(
                        command,
                        PluginCommand::CloseSelf | PluginCommand::CloseTerminalPane(_)
                    ),
                    "{command:?}"
                ),
            }
        }
        self.assert_shows("Enter: restart agent");
        self.key("Enter", vec![rerun_pane(), close_self()]);
    }

    /// Queued input must not reach the panes once they are closing.
    fn assert_closed(&mut self) {
        for key in ["Enter", "Esc", "Delete", "x"] {
            self.deliver(Event::Key(key.parse().unwrap()), false, vec![]);
        }
        self.rows(30, 200);
    }
}

#[test]
fn merge_proof_requires_local_or_freshly_fetched_base() {
    const PROVEN: Result<&str, i32> = Ok("");
    const AHEAD: Result<&str, i32> = Ok(HEAD);
    const BROKEN: Result<&str, i32> = Err(128);
    for (fetched, local, remote) in [
        (true, AHEAD, PROVEN),
        (true, PROVEN, AHEAD),
        (true, AHEAD, AHEAD),
        (false, PROVEN, PROVEN),
        (false, AHEAD, PROVEN),
        (true, BROKEN, PROVEN),
        (true, BROKEN, BROKEN),
    ] {
        let mut view = View::fetching();
        if fetched {
            view.succeed("", false, vec![list("/repo")]);
        } else {
            view.fail(128, "fetch unavailable", false, vec![list("/repo")]);
        }
        view.succeed(&listing(), false, vec![status()]);
        view.succeed("", false, vec![unmerged("refs/heads/main", HEAD)]);

        // A failed fetch leaves local main as the only proof, whatever origin/main says.
        let mut candidates = vec![(local, "local unavailable")];
        if fetched {
            candidates.push((remote, "remote unavailable"));
        }
        let proven = candidates.iter().position(|(answer, _)| *answer == PROVEN);
        let asked = proven.map_or(candidates.len(), |index| index + 1);
        for (index, (answer, stderr)) in candidates[..asked].iter().enumerate() {
            let last = index + 1 == asked;
            let next = match (last, proven) {
                (false, _) => vec![unmerged("refs/remotes/origin/main", HEAD)],
                (true, Some(_)) => vec![ignored()],
                (true, None) => vec![],
            };
            let redraw = last && proven.is_none();
            match answer {
                Ok(stdout) => view.succeed(stdout, redraw, next),
                Err(code) => view.fail(*code, stderr, redraw, next),
            }
        }
        if proven.is_some() {
            view.succeed("", false, vec![remove()]);
            view.succeed("", false, vec![delete_branch("topic", HEAD)]);
            view.succeed("", false, vec![close_pane(), close_self()]);
            view.assert_closed();
            continue;
        }
        view.assert_shows(
            "Deletion failed: Error: Cannot verify commits merged into local main or freshly \
             fetched origin/main; worktree and branch preserved.",
        );
        if !fetched {
            view.assert_shows("Fetch origin/main: Error: git failed (128): fetch unavailable");
        }
        if local == BROKEN {
            view.assert_shows("refs/heads/main: Error: git failed (128): local unavailable");
            view.assert_shows(
                "refs/remotes/origin/main: Error: git failed (128): remote unavailable",
            );
        }
        view.assert_preserved();
    }
}

#[test]
fn fetch_deadline_ignores_late_results_and_never_uses_stale_remote_proof() {
    for local_proof in [true, false] {
        let mut view = View::fetching();
        let fetch = View::result(view.runs, Some(0), "", "");
        // An early hint waits for the rest of the deadline.
        view.tick(9_999, false, vec![timeout(0.001)]);
        view.key("Esc", vec![]);
        view.tick(10_000, false, vec![list("/repo")]);
        view.deliver(fetch.clone(), false, vec![]);
        view.tick(20_000, false, vec![]);
        view.succeed(&listing(), false, vec![status()]);
        view.deliver(fetch.clone(), false, vec![]);
        view.succeed("", false, vec![unmerged("refs/heads/main", HEAD)]);
        if local_proof {
            view.prove();
            view.succeed("", false, vec![delete_branch("topic", HEAD)]);
            view.succeed("", false, vec![close_pane(), close_self()]);
            continue;
        }
        view.succeed(HEAD, true, vec![]);
        let failure = view.text();
        for expected in [
            "Fetch origin/main: Error: git timed out after 10000 ms",
            "worktree and branch preserved",
            "Delete: retry cleanup  Esc: close pane",
        ] {
            assert!(failure.contains(expected), "{failure}");
        }
        view.deliver(fetch, false, vec![]);
        assert_eq!(view.text(), failure);
        // Another attempt starts over, and the first Esc only cancels it.
        view.confirm(&listing());
        view.key("Esc", vec![]);
        view.assert_shows(EXITED);
        view.assert_preserved();
    }
}

#[test]
fn completed_fetch_cancels_its_deadline() {
    for code in [0, 128] {
        let mut view = View::fetching();
        let fetch = View::result(view.runs, Some(code), "", "");
        view.deliver(fetch.clone(), false, vec![list("/repo")]);
        view.tick(9_999, false, vec![]);
        view.tick(10_000, false, vec![]);
        view.deliver(fetch, false, vec![]);
        view.succeed(&listing(), false, vec![status()]);
        view.succeed("", false, vec![unmerged("refs/heads/main", HEAD)]);
        view.prove();
        view.succeed("", false, vec![delete_branch("topic", HEAD)]);
        view.succeed("", false, vec![close_pane(), close_self()]);
    }
}

#[test]
fn dirty_changed_and_missing_checkouts_are_preserved() {
    const DIRTY: &str = "Worktree has uncommitted changes (including untracked files); \
                         worktree and branch preserved.";
    const CHANGED: &str = "The worktree identity changed; deletion was refused.";
    let moved = listing_of(MOVED, "branch refs/heads/topic");
    let renamed = listing_of(HEAD, "branch refs/heads/other");
    let detached = listing_of(HEAD, "detached");
    let promoted = listing().replace("/repo\0", "/elsewhere\0");
    let promoted = promoted.split_once("\0\0").unwrap().1.to_owned();
    for target in ["local", "bubblewrap"] {
        for fetched in [true, false] {
            for (listed, changes, expected) in [
                (listing(), " M tracked\n", DIRTY),
                (listing(), "M  staged\n", DIRTY),
                (listing(), "?? untracked\n", DIRTY),
                (moved.clone(), "", CHANGED),
                (renamed.clone(), "", CHANGED),
                (detached.clone(), "", CHANGED),
                (promoted.clone(), "", CHANGED),
                (
                    primary_only(),
                    "",
                    "The worktree disappeared; deletion was refused.",
                ),
            ] {
                let mut view = View::open(target, &listing());
                view.confirm(&listing());
                view.start_fetch("main");
                if fetched {
                    view.succeed("", false, vec![list("/repo")]);
                } else {
                    view.fail(128, "origin unavailable", false, vec![list("/repo")]);
                }
                if changes.is_empty() {
                    view.succeed(&listed, true, vec![]);
                } else {
                    view.succeed(&listed, false, vec![status()]);
                    view.succeed(changes, true, vec![]);
                }
                view.assert_shows(&format!("Deletion failed: Error: {expected}"));
                view.assert_shows("Worktree cleanup is incomplete.");
                view.assert_preserved();
            }
        }
    }
}

#[test]
fn partial_cleanup_keeps_its_error_and_retries_only_the_branch() {
    let mut view = View::fetching();
    view.fail_fetch_and_verify(&listing(), HEAD);
    view.prove();
    view.succeed("", false, vec![delete_branch("topic", HEAD)]);
    view.fail(
        128,
        "cannot lock ref: is at another head but expected original\n",
        true,
        vec![],
    );
    for _ in 0..2 {
        let failure = view.text();
        assert!(failure.contains(
            "Deletion failed: Error: git failed (128): cannot lock ref: is at another head but \
             expected original"
        ));
        assert!(failure.contains("Worktree removed; branch cleanup remains."));
        assert!(!failure.contains("restart agent"), "{failure}");
        view.key("Enter", vec![]);
        // The worktree is gone, so there is nothing to inspect before asking again.
        view.key("Delete", vec![]);
        view.assert_shows("Worktree removed. Delete remaining branch?");
        view.key("Enter", vec![]);
        view.key("Esc", vec![]);
        assert_eq!(view.text(), failure);
    }
    view.key("Delete", vec![]);
    view.assert_shows(CONFIRM);
    view.key("Delete", vec![delete_branch("topic", HEAD)]);
    view.succeed("", false, vec![close_pane(), close_self()]);
    view.assert_closed();
}

#[test]
fn failed_worktree_removal_never_touches_the_branch() {
    let mut view = View::fetching();
    view.fail_fetch_and_verify(&listing(), HEAD);
    view.prove();
    view.fail(128, "worktree is locked", true, vec![]);
    view.assert_shows("Deletion failed: Error: git failed (128): worktree is locked");
    view.assert_shows("Enter: restart agent");
    view.key("Enter", vec![rerun_pane(), close_self()]);
}

#[test]
fn detached_checkout_never_deletes_a_branch() {
    let detached = listing_of(HEAD, "detached");
    let mut view = View::open("local", &detached);
    view.confirm(&detached);
    view.assert_shows("Branch: detached HEAD (checkout only)");
    view.start_fetch("main");
    view.fail_fetch_and_verify(&detached, HEAD);
    view.prove();
    view.succeed("", false, vec![close_pane(), close_self()]);
    view.assert_closed();
}

#[test]
fn confirmation_shows_and_deletes_the_refreshed_checkout() {
    let rebased = listing_of(MOVED, "branch refs/heads/rebased");
    let mut view = View::open("local", &listing());
    view.key("Delete", vec![list("/repo")]);
    view.assert_shows("Checking current checkout before deletion...");
    view.assert_shows("Waiting for this operation to finish...");
    view.key("Delete", vec![]);
    view.succeed(&rebased, false, vec![ignored()]);
    view.key("Delete", vec![]);
    view.succeed("", true, vec![]);
    // The confirmation is not on screen yet.
    view.key("Delete", vec![]);
    assert_eq!(
        view.rows(24, 200),
        [
            "Delete worktree and branch?",
            "Worktree: /repo/topic",
            "Branch: rebased",
            &format!("Revision: {MOVED}"),
            "Deletion requires a clean worktree and commits merged into the local base branch or \
             its freshly fetched origin branch.",
            CONFIRM,
        ]
    );
    view.start_fetch("main");
    view.fail_fetch_and_verify(&rebased, MOVED);
    view.prove();
    view.succeed("", false, vec![delete_branch("rebased", MOVED)]);
    view.succeed("", false, vec![close_pane(), close_self()]);
}

#[test]
fn deletion_needs_the_whole_confirmation_on_screen() {
    let mut view = View::confirming();
    for (rows, columns) in [(1, 1), (2, 8), (8, 24), (24, 0), (0, 80), (5, 200)] {
        view.rows(rows, columns);
        view.key("Delete", vec![]);
    }
    let clipped = view.rows(8, 24);
    assert_eq!(clipped.len(), 8);
    assert_eq!(
        clipped[5..],
        [
            "Deletion disabled:",
            "enlarge pane to review.",
            "Esc: cancel."
        ]
    );
    view.key("Enter", vec![]);
    view.key("x", vec![]);
    view.rows(6, 200);
    view.start_fetch("main");
}

#[test]
fn unavailable_worktree_is_refused_before_the_confirmation() {
    for listed in [primary_only(), String::new()] {
        let mut view = View::open("local", &listing());
        view.key("Delete", vec![list("/repo")]);
        view.succeed(&listed, true, vec![]);
        view.assert_shows(
            "Deletion failed: Error: The secondary worktree is unavailable; deletion was refused.",
        );
        view.assert_preserved();
    }
}

#[test]
fn views_without_a_local_checkout_only_restart_or_close() {
    let pane = ("agent_pane_id", "7");
    let cwd = ("agent_cwd", "/repo/topic");
    let local_text = "No local checkout is available.";
    let read = || project("/repo/topic", Some("main"), None);
    for (entries, script, expected) in [
        (vec![pane], vec![subscribe()], local_text),
        (
            vec![pane, ("agent_cwd", ""), ("agent_target", "local")],
            vec![subscribe()],
            local_text,
        ),
        (
            vec![pane, cwd, ("agent_target", "ssh")],
            vec![subscribe()],
            local_text,
        ),
        (
            vec![pane, cwd, ("agent_target", "unknown")],
            vec![subscribe(), read()],
            "Checkout identity is unavailable.",
        ),
        (
            vec![pane, cwd],
            vec![subscribe(), read()],
            "Checkout identity is unavailable.",
        ),
    ] {
        let mut view = View::load(configuration(&entries), script);
        view.assert_shows(expected);
        assert!(!view.text().contains(OFFER));
        for key in ["Delete", "Ctrl Enter", "Alt Esc", "Shift Delete", "x"] {
            view.key(key, vec![]);
        }
        view.key("Enter", vec![rerun_pane(), close_self()]);
        view.assert_closed();
    }
    let mut view = View::load(configuration(&[pane]), vec![subscribe()]);
    view.key("Esc", vec![close_pane(), close_self()]);
    view.assert_closed();
    // Without an agent pane only the view itself closes.
    for key in ["Enter", "Esc"] {
        let mut view = View::load(BTreeMap::new(), vec![subscribe()]);
        view.assert_shows("Directory: unknown");
        view.key(key, vec![close_self()]);
        view.assert_closed();
    }
}

#[test]
fn escape_closes_both_panes_in_any_checkout() {
    for confirmed in [false, true] {
        let mut view = View::open("local", &listing());
        if confirmed {
            view.confirm(&listing());
            view.key("Esc", vec![]);
            assert!(!view.text().contains(CONFIRM));
        }
        view.key("Esc", vec![close_pane(), close_self()]);
        view.assert_closed();
    }
}

#[test]
fn primary_and_missing_repositories_never_offer_deletion() {
    let load = || {
        View::load(
            configuration(&[("agent_cwd", "/repo"), ("agent_target", "local")]),
            vec![
                subscribe(),
                project("/repo", Some("main"), None),
                root("/repo"),
            ],
        )
    };
    let mut primary = load();
    primary.succeed("/repo\n", false, vec![list("/repo")]);
    primary.succeed(&listing(), true, vec![]);
    let mut missing = load();
    missing.fail(128, "not a repository", true, vec![]);
    let mut unlisted = load();
    unlisted.succeed("/repo\n", false, vec![list("/repo")]);
    unlisted.fail(128, "cannot list", true, vec![]);
    for mut view in [primary, missing, unlisted] {
        assert_eq!(
            view.rows(24, 200),
            [
                EXITED,
                "Directory: /repo",
                "Enter: restart agent  Esc: close pane"
            ]
        );
        view.key("Delete", vec![]);
    }
}

/// A listing whose secondary worktree `/repo/topic` is on `branch`, with a feature branch in
/// the primary checkout.
fn beside_a_feature(branch: &str) -> String {
    let secondary = format!("branch refs/heads/{branch}");
    listing_of(MOVED, &secondary).replacen("refs/heads/main", "refs/heads/feature", 1)
}

#[test]
fn the_base_branch_worktree_never_offers_deletion() {
    for (configured, branch) in [
        (None, "main"),
        (Some("main"), "main"),
        (Some("trunk"), "trunk"),
    ] {
        let mut view = View::load(
            local("local"),
            vec![
                subscribe(),
                project("/repo/topic", configured, None),
                root("/repo/topic"),
            ],
        );
        view.succeed("/repo/topic\n", false, vec![list("/repo/topic")]);
        view.succeed(&beside_a_feature(branch), true, vec![]);
        assert!(!view.text().contains(OFFER), "{configured:?}");
        view.key("Delete", vec![]);
        view.assert_preserved();
    }
}

#[test]
fn a_worktree_that_became_the_base_after_opening_is_refused() {
    let refusal = |view: &mut View, base: &str| {
        // Its commits cannot be checked against the branch that holds them, so Git never runs.
        view.key("Delete", vec![project("/repo/topic", Some(base), None)]);
        view.assert_shows(&format!(
            "Deletion failed: Error: This worktree has the base branch {base} checked out; \
             worktree and branch preserved."
        ));
        view.assert_preserved();
    };
    // The project names another base.
    let listed = beside_a_feature("trunk");
    let mut view = View::open("local", &listed);
    view.confirm(&listed);
    refusal(&mut view, "trunk");

    // The worktree switched branches.
    let listed = beside_a_feature("main");
    let mut view = View::open("local", &beside_a_feature("topic"));
    view.confirm(&listed);
    refusal(&mut view, "main");

    // The base was unknown when the view opened.
    let broken = project("/repo/topic", None, Some("malformed config"));
    let mut view = View::load(
        local("local"),
        vec![subscribe(), broken, root("/repo/topic")],
    );
    view.succeed("/repo/topic\n", false, vec![list("/repo/topic")]);
    view.succeed(&listed, true, vec![]);
    view.assert_shows(OFFER);
    view.confirm(&listed);
    refusal(&mut view, "main");
}

/// `git symbolic-ref refs/heads/main refs/heads/master` makes `main` an alias of `master`. Git
/// lists the worktree under the name of the branch itself.
#[test]
fn a_worktree_on_the_branch_that_the_base_names_is_refused() {
    let listed = beside_a_feature("master");
    let mut view = View::open("local", &listed);
    view.confirm(&listed);
    let read = project("/repo/topic", Some("main"), None);
    view.key("Delete", vec![read, resolve("main")]);
    view.succeed("refs/heads/master\n", true, vec![]);
    view.assert_shows(
        "Deletion failed: Error: This worktree has the base branch main checked out; \
         worktree and branch preserved.",
    );
    view.assert_preserved();

    // An alias of another branch, or a detached checkout, can still be proven.
    for branch in ["branch refs/heads/topic", "detached"] {
        let listed = listing_of(HEAD, branch);
        let mut view = View::open("local", &listed);
        view.confirm(&listed);
        let read = project("/repo/topic", Some("main"), None);
        view.key("Delete", vec![read, resolve("main")]);
        let next = vec![fetch("main"), timeout(10.0)];
        view.succeed("refs/heads/master\n", false, next);
        view.fail_fetch_and_verify(&listed, HEAD);
        view.prove();
    }
}

#[test]
fn a_base_that_cannot_be_resolved_leaves_only_the_fetched_one_as_proof() {
    for fetched in [true, false] {
        let mut view = View::confirming();
        let read = project("/repo/topic", Some("main"), None);
        view.key("Delete", vec![read, resolve("main")]);
        let next = vec![fetch("main"), timeout(10.0)];
        view.fail(128, "unknown revision", false, next);
        if fetched {
            view.succeed("", false, vec![list("/repo")]);
            view.succeed(&listing(), false, vec![status()]);
            let remote = unmerged("refs/remotes/origin/main", HEAD);
            view.succeed("", false, vec![remote]);
            view.prove();
            continue;
        }
        view.fail(128, "origin unavailable", false, vec![list("/repo")]);
        view.succeed(&listing(), false, vec![status()]);
        view.succeed("", true, vec![]);
        view.assert_shows("refs/heads/main: Error: git failed (128): unknown revision");
        view.assert_shows("Fetch origin/main: Error: git failed (128): origin unavailable");
        view.assert_preserved();
    }
}

#[test]
fn a_topic_beside_a_feature_checkout_is_still_deleted() {
    let listed = beside_a_feature("topic");
    let mut view = View::open("local", &listed);
    view.confirm(&listed);
    view.start_fetch("main");
    view.fail_fetch_and_verify(&listed, MOVED);
    view.prove();
    view.succeed("", false, vec![delete_branch("topic", MOVED)]);
    view.succeed("", false, vec![close_pane(), close_self()]);
    view.assert_closed();
}

#[test]
fn project_errors_stay_visible_while_git_is_inspected() {
    let broken = || project("/repo/topic", Some("main"), Some("malformed config"));
    let unread = || refused(project("/repo/topic", None, None));
    for (read, expected) in [(broken(), "malformed config"), (unread(), "Error: not now")] {
        let mut view = View::load(local("local"), vec![subscribe(), read, root("/repo/topic")]);
        view.succeed("/repo/topic\n", false, vec![list("/repo/topic")]);
        view.succeed(&listing(), true, vec![]);
        assert_eq!(view.rows(24, 200)[0], expected);
        view.assert_shows(OFFER);
    }
    // The same errors stop a confirmed deletion before any Git command runs.
    for (read, expected) in [
        (broken(), "Deletion failed: Error: malformed config"),
        (unread(), "Deletion failed: Error: not now"),
    ] {
        let mut view = View::confirming();
        view.key("Delete", vec![read]);
        view.assert_shows(expected);
        view.assert_preserved();
    }
}

#[test]
fn configured_base_is_fetched_and_proven() {
    let mut view = View::confirming();
    view.start_fetch("trunk");
    view.succeed("", false, vec![list("/repo")]);
    view.succeed(&listing(), false, vec![status()]);
    view.succeed("", false, vec![unmerged("refs/heads/trunk", HEAD)]);
    let remote = unmerged("refs/remotes/origin/trunk", HEAD);
    view.succeed(HEAD, false, vec![remote]);
    view.succeed(HEAD, true, vec![]);
    view.assert_shows("merged into local trunk or freshly fetched origin/trunk");
    view.assert_preserved();

    // A project that clears the branch falls back to main.
    let mut view = View::confirming();
    view.resolve_base(None, "main", vec![fetch("main"), timeout(10.0)]);
}

#[test]
fn refused_git_commands_become_visible_failures() {
    let shown = "Deletion failed: Error: not now";
    let mut view = View::open("local", &listing());
    view.key("Delete", vec![refused(list("/repo"))]);
    view.assert_shows(shown);
    view.assert_preserved();

    // Without a list of ignored files, the confirmation says so.
    let mut view = View::open("local", &listing());
    view.key("Delete", vec![list("/repo")]);
    view.succeed(&listing(), true, vec![refused(ignored())]);
    view.assert_shows("Ignored files could not be checked.");
    view.assert_shows(CONFIRM);

    let verify = |view: &mut View| view.succeed("", false, vec![list("/repo")]);
    let mut view = View::fetching();
    view.succeed("", true, vec![refused(list("/repo"))]);
    view.assert_shows(shown);
    view.assert_preserved();

    let mut view = View::fetching();
    verify(&mut view);
    view.succeed(&listing(), true, vec![refused(status())]);
    view.assert_shows(shown);
    view.assert_preserved();

    // Neither proof can be read.
    let mut view = View::fetching();
    verify(&mut view);
    view.succeed(&listing(), false, vec![status()]);
    let proofs = ["refs/heads/main", "refs/remotes/origin/main"];
    let script = proofs.map(|reference| refused(unmerged(reference, HEAD)));
    view.succeed("", true, script.into());
    for reference in proofs {
        view.assert_shows(&format!("{reference}: Error: not now"));
    }
    view.assert_preserved();

    let mut view = View::fetching();
    view.fail_fetch_and_verify(&listing(), HEAD);
    view.succeed("", false, vec![ignored()]);
    view.succeed("", true, vec![refused(remove())]);
    view.assert_shows(shown);
    view.assert_shows("Worktree cleanup is incomplete.");

    let mut view = View::fetching();
    view.fail_fetch_and_verify(&listing(), HEAD);
    view.prove();
    view.succeed("", true, vec![refused(delete_branch("topic", HEAD))]);
    view.assert_shows(shown);
    view.assert_shows("Worktree removed; branch cleanup remains.");
}

#[test]
fn fetch_that_cannot_start_or_be_timed_leaves_only_local_proof() {
    let mut unstarted = View::confirming();
    let script = vec![refused(fetch("main")), list("/repo")];
    unstarted.resolve_base(Some("main"), "main", script);
    let mut untimed = View::confirming();
    let script = vec![fetch("main"), refused(timeout(10.0)), list("/repo")];
    untimed.resolve_base(Some("main"), "main", script);
    // The untimed fetch still runs, and its result must not count.
    let fetched = View::result(untimed.runs - 1, Some(0), "", "");
    untimed.deliver(fetched, false, vec![]);
    let mut unextended = View::fetching();
    let script = vec![refused(timeout(1.0)), list("/repo")];
    unextended.tick(9_000, false, script);
    for mut view in [unstarted, untimed, unextended] {
        view.succeed(&listing(), false, vec![status()]);
        view.succeed("", false, vec![unmerged("refs/heads/main", HEAD)]);
        view.succeed(HEAD, true, vec![]);
        view.assert_shows("Fetch origin/main: Error: not now");
        view.assert_preserved();
    }
}

#[test]
fn refused_restart_or_close_keeps_the_view_open() {
    let mut view = View::open("local", &listing());
    for (key, command) in [("Enter", rerun_pane()), ("Esc", close_pane())] {
        view.key(key, vec![refused(command)]);
        assert_eq!(view.rows(24, 200)[0], "Error: not now");
        view.assert_shows("Enter: restart agent  Esc: close pane");
        view.assert_shows(OFFER);
    }
    view.key("Enter", vec![rerun_pane(), close_self()]);
    view.assert_closed();

    // Everything is deleted, so the view offers only to close the pane again.
    let mut view = View::fetching();
    view.fail_fetch_and_verify(&listing(), HEAD);
    view.prove();
    view.succeed("", false, vec![delete_branch("topic", HEAD)]);
    view.succeed("", true, vec![refused(close_pane())]);
    assert_eq!(
        view.rows(24, 200),
        [
            "Error: not now",
            "Directory: /repo/topic",
            "Esc: close pane"
        ]
    );
    view.key("Enter", vec![]);
    view.key("Delete", vec![]);
    view.key("Esc", vec![close_pane(), close_self()]);
    view.assert_closed();

    // A refusal while the branch remains does not give up the retry.
    let mut view = View::fetching();
    view.fail_fetch_and_verify(&listing(), HEAD);
    view.prove();
    view.succeed("", false, vec![delete_branch("topic", HEAD)]);
    view.fail(128, "branch is locked", true, vec![]);
    view.key("Esc", vec![refused(close_pane())]);
    view.assert_shows("Error: not now");
    view.assert_shows("Delete: retry cleanup  Esc: close pane");
    view.key("Delete", vec![]);
    view.assert_shows(CONFIRM);
}

#[test]
fn refused_close_of_the_view_is_logged_and_final() {
    let mut view = View::open("local", &listing());
    view.script(vec![rerun_pane(), refused(close_self())]);
    let enter = Event::Key("Enter".parse().unwrap());
    let done = view.test.update(CLIENT, enter).unwrap();
    view.test.verify().unwrap();
    let log = format!("{:?}", done.diagnostics);
    assert!(log.contains("not now"), "{log}");
    view.assert_closed();
}

#[test]
fn confirmation_stays_on_screen_during_and_after_deletion() {
    let mut view = View::confirming();
    let confirmation = view.text();
    view.start_fetch("main");
    assert_eq!(view.text(), confirmation);
    view.succeed("", false, vec![list("/repo")]);
    assert_eq!(view.text(), confirmation);
    view.succeed(&listing(), false, vec![status()]);
    assert_eq!(view.text(), confirmation);
    view.succeed("", false, vec![unmerged("refs/heads/main", HEAD)]);
    assert_eq!(view.text(), confirmation);
    let remote = unmerged("refs/remotes/origin/main", HEAD);
    view.succeed(HEAD, false, vec![remote]);
    assert_eq!(view.text(), confirmation);
    view.prove();
    assert_eq!(view.text(), confirmation);
    for key in ["Enter", "Esc", "Delete"] {
        view.key(key, vec![]);
    }
    view.succeed("", false, vec![delete_branch("topic", HEAD)]);
    let remaining = confirmation.replace(
        "Delete worktree and branch?",
        "Worktree removed. Delete remaining branch?",
    );
    assert_eq!(view.text(), remaining);
    view.succeed("", false, vec![close_pane(), close_self()]);
    assert_eq!(view.text(), remaining);
    view.assert_closed();
}

#[test]
fn results_still_count_after_the_initiating_client_retires() {
    let mut view = View::fetching();
    let retire = Operation::RetireClient(Retire { client: CLIENT });
    view.test.call(None, retire).unwrap();
    view.test.verify().unwrap();
    let other = Actor {
        id: 2,
        generation: None,
    };
    let run = view.runs;
    view.script(vec![list("/repo")]);
    view.test
        .update(other, View::result(run, Some(0), "", ""))
        .unwrap();
    view.test.verify().unwrap();
    view.succeed(&primary_only(), true, vec![]);
    view.assert_shows("The worktree disappeared; deletion was refused.");
}

#[test]
fn unrelated_and_repeated_results_are_ignored() {
    let mut view = View::open("local", &listing());
    let stale = View::result(view.runs, Some(0), &primary_only(), "");
    view.deliver(stale.clone(), false, vec![]);
    view.key("Delete", vec![list("/repo")]);
    view.deliver(stale, false, vec![]);
    let foreign = Event::RunCommandResult(Some(0), vec![], vec![], BTreeMap::new());
    view.deliver(foreign, false, vec![]);
    view.deliver(Event::InputReceived, false, vec![]);
    view.succeed(&listing(), false, vec![ignored()]);
    view.succeed("", true, vec![]);
    view.assert_shows(CONFIRM);
}

#[test]
fn failures_describe_signals_and_fall_back_to_standard_output() {
    let mut view = View::open("local", &listing());
    view.key("Delete", vec![list("/repo")]);
    let killed = View::result(view.runs, None, " partial output\n", " \n");
    view.deliver(killed, true, vec![]);
    view.assert_shows("Deletion failed: Error: git failed (signal): partial output");
    // A long error must not push the controls off the screen.
    assert_eq!(
        view.rows(4, 60),
        [
            "Deletion failed: Error: git failed (signal): partial output",
            "Worktree cleanup is incomplete.",
            "Enter: restart agent",
            "Delete: retry cleanup  Esc: close pane",
        ]
    );
    assert_eq!(view.rows(1, 60), ["Worktree cleanup is incomplete."]);
}

#[test]
fn view_that_cannot_receive_events_says_so() {
    let mut view = View::load(local("local"), vec![refused(subscribe())]);
    // On the next call, the SDK withdraws each event it tracks that it could not confirm.
    let withdraw = |event| accepted(PluginCommand::Unsubscribe([event].into()));
    view.script(vec![
        withdraw(EventType::RunCommandResult),
        withdraw(EventType::Timer),
    ]);
    assert_eq!(view.rows(24, 200)[0], "Error: not now");
}

#[test]
fn worktree_list_skips_entries_without_a_head() {
    let output = format!(
        "worktree /bare\0bare\0\0worktree /one\0HEAD {HEAD}\0branch refs/heads/a/b\0\0\
         worktree /two\nlines\0HEAD {MOVED}\0detached\0locked reason"
    );
    let listed: Vec<_> = worktrees(&output)
        .into_iter()
        .map(|entry| (entry.path, entry.head, entry.branch))
        .collect();
    assert_eq!(
        listed,
        [
            ("/one".into(), HEAD.into(), Some("a/b".into())),
            ("/two\nlines".into(), MOVED.into(), None),
        ]
    );
    assert!(worktrees("").is_empty());
}

/// Run Git without the user's configuration.
fn run_git(argv: &[String]) -> std::process::Output {
    let (program, args) = argv.split_first().unwrap();
    std::process::Command::new(program)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .output()
        .unwrap()
}

/// A view over a real `topic` worktree. Its Git commands run.
struct RealCheckout {
    view: View,
    topic: std::path::PathBuf,
    results: Rc<std::cell::RefCell<std::collections::VecDeque<Event>>>,
    _temp: tempfile::TempDir,
}

impl RealCheckout {
    fn open(gitignore: &str, files: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().canonicalize().unwrap().join("repo");
        let topic = temp.path().canonicalize().unwrap().join("topic");
        let run = |args: &[&str]| {
            let mut argv = ["git", "-C", primary.to_str().unwrap()]
                .map(str::to_owned)
                .to_vec();
            argv.extend(args.iter().map(|arg| arg.to_string()));
            let output = run_git(&argv);
            assert!(output.status.success(), "{argv:?}: {output:?}");
        };
        let cwd = topic.to_str().unwrap();
        std::fs::create_dir(&primary).unwrap();
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        std::fs::write(primary.join(".gitignore"), gitignore).unwrap();
        run(&["add", ".gitignore"]);
        run(&["commit", "-q", "-m", "initial"]);
        run(&["worktree", "add", "-q", "-b", "topic", cwd]);

        let results = Rc::new(std::cell::RefCell::new(std::collections::VecDeque::new()));
        let mut view = View {
            test: Harness::start(AgentExit::with_clock(Instant::now), parent()).unwrap(),
            now: Rc::default(),
            runs: 0,
        };
        let (sent, root) = (results.clone(), primary.clone());
        view.test.respond_with(move |command| {
            Ok(match command {
                PluginCommand::RunCommand(argv, _, _, context, ..) => {
                    let output = run_git(argv);
                    sent.borrow_mut().push_back(Event::RunCommandResult(
                        output.status.code(),
                        output.stdout,
                        output.stderr,
                        context.clone(),
                    ));
                    yinz_plugin_sdk::Json::Null
                },
                PluginCommand::ProjectConfigRead { .. } => yinz_plugin_sdk::json!({
                    "root": root, "source": null, "config": {"default_branch": null}, "error": null,
                }),
                _ => yinz_plugin_sdk::Json::Null,
            })
        });
        let configuration = configuration(&[
            ("agent_cwd", cwd),
            ("agent_target", "local"),
            ("agent_pane_id", "7"),
        ]);
        view.test.load(CLIENT, configuration, false).unwrap();
        let mut checkout = Self {
            view,
            topic,
            results,
            _temp: temp,
        };
        for file in files {
            checkout.write(file);
        }
        checkout.settle();
        checkout.view.assert_shows(OFFER);
        checkout
    }

    /// Write a file of the worktree. A `.gitignore` ignores the folder that holds it.
    fn write(&self, name: &str) {
        let file = self.topic.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "*\n").unwrap();
    }

    fn settle(&mut self) {
        while let Some(event) = { self.results.borrow_mut().pop_front() } {
            self.view.test.update(CLIENT, event).unwrap();
        }
    }

    /// Press Delete, and return what the view shows when Git is done.
    fn delete(&mut self) -> String {
        let key = Event::Key("Delete".parse().unwrap());
        self.view.test.update(CLIENT, key).unwrap();
        self.settle();
        self.view.text()
    }
}

/// `git status` does not list ignored files, so the worktree reads as clean, and removing it
/// deletes them. They are in no commit: the user must be told of them first.
#[test]
fn ignored_files_are_shown_before_they_are_deleted() {
    let mut checkout = RealCheckout::open("local.env\n", &["local.env"]);
    let shown = checkout.delete();
    assert!(
        shown.contains("Also deletes 1 ignored entry: local.env\n"),
        "{shown}"
    );
    assert!(checkout.topic.join("local.env").exists());
    checkout.delete();
    assert!(!checkout.topic.exists(), "{}", checkout.view.text());
}

/// Caches such as these write their own `.gitignore`, and may change at any time.
#[test]
fn a_folder_that_ignores_itself_counts_as_one_entry() {
    let open = || {
        let mut checkout = RealCheckout::open(
            "target/\n*.env\n",
            &[
                ".pytest_cache/.gitignore",
                ".pytest_cache/README",
                ".pytest_cache/v/nodeids",
                ".venv/.gitignore",
                ".venv/bin/python",
                "local.env",
                "target/debug/app",
            ],
        );
        let shown = checkout.delete();
        assert!(
            shown.contains("Also deletes 4 ignored entries: .pytest_cache/, .venv/, local.env\n"),
            "{shown}"
        );
        checkout
    };
    let mut checkout = open();
    checkout.write(".pytest_cache/CACHEDIR.TAG");
    checkout.write(".venv/bin/pip");
    checkout.delete();
    assert!(!checkout.topic.exists(), "{}", checkout.view.text());

    let mut checkout = open();
    checkout.write("other.env");
    let refused = checkout.delete();
    assert!(refused.contains(IGNORED_CHANGED), "{refused}");
    assert!(checkout.topic.join("other.env").exists());
}

const IGNORED_CHANGED: &str =
    "Deletion failed: Error: The ignored files changed; worktree and branch preserved.";

#[test]
fn ignored_files_must_be_the_confirmed_ones_when_the_worktree_is_removed() {
    const UNREADABLE: &str = "Deletion failed: Error: The ignored files can no longer be \
                              checked; worktree and branch preserved.";
    const CUT: &str = "a.env\0b.en\n[truncated]";
    // None stands for a listing that fails.
    for (confirmed, current, refusal) in [
        (Some("a.env\0"), Some("a.env\0"), None),
        (Some(CUT), Some(CUT), None),
        (None, None, None),
        (None, Some(""), None),
        (Some(""), Some("a.env\0"), Some(IGNORED_CHANGED)),
        (Some("a.env\0"), Some(""), Some(IGNORED_CHANGED)),
        (Some("a.env\0"), Some("b.env\0"), Some(IGNORED_CHANGED)),
        (Some("a.env\0"), Some(CUT), Some(IGNORED_CHANGED)),
        (None, Some("a.env\0"), Some(IGNORED_CHANGED)),
        (Some(""), None, Some(UNREADABLE)),
        (Some("a.env\0"), None, Some(UNREADABLE)),
    ] {
        let mut view = View::open("local", &listing());
        view.list_for_confirmation(&listing(), confirmed);
        view.assert_shows(CONFIRM);
        view.start_fetch("main");
        view.fail_fetch_and_verify(&listing(), HEAD);
        view.succeed("", false, vec![ignored()]);
        let next = match refusal {
            Some(_) => vec![],
            None => vec![remove()],
        };
        match current {
            Some(current) => view.succeed(current, refusal.is_some(), next),
            None => view.fail(128, "cannot list", refusal.is_some(), next),
        }
        if let Some(refusal) = refusal {
            view.assert_shows(refusal);
            // The next confirmation shows what is there now.
            view.list_for_confirmation(&listing(), Some("new.env\0"));
            view.assert_shows("Also deletes 1 ignored entry: new.env");
            view.key("Esc", vec![]);
            view.assert_preserved();
            continue;
        }
        // Only the branch is left, so the retry has no ignored files to name.
        view.succeed("", false, vec![delete_branch("topic", HEAD)]);
        view.fail(128, "branch is locked", true, vec![]);
        view.key("Delete", vec![]);
        view.assert_shows("Worktree removed. Delete remaining branch?");
        assert!(!view.text().to_lowercase().contains("ignored"));
    }
}

#[test]
fn the_confirmation_names_the_ignored_files_that_fit() {
    let long = format!("{}/", "x".repeat(40));
    let shortened = format!("{}…", "x".repeat(29));
    let one_long = format!("Also deletes 1 ignored entry: {shortened}");
    let four = "a/\0b.env\0c\0d\0";
    let settings = ".claude/settings.local.json\0.env\0";
    let cut = "a/\0b.en\n[truncated]";
    // The pane has rows to spare.
    for (listed, columns, expected) in [
        (Some(""), 100, vec![]),
        (
            Some(four),
            100,
            vec!["Also deletes 4 ignored entries: a/, b.env, c"],
        ),
        (
            Some(four),
            40,
            vec!["Also deletes 4 ignored entries: a/,", "b.env, c"],
        ),
        // A side-by-side pane in a terminal of 100 columns, and one of 80.
        (
            Some(settings),
            49,
            vec![
                "Also deletes 2 ignored entries:",
                ".claude/settings.local.json, .env",
            ],
        ),
        (
            Some(settings),
            39,
            vec![
                "Also deletes 2 ignored entries:",
                ".claude/settings.local.json, .env",
            ],
        ),
        // The count alone takes two rows.
        (
            Some(settings),
            20,
            vec!["Also deletes 2", "ignored entries:", ".claude/settings.lo…"],
        ),
        (Some(&*long), 100, vec![&*one_long]),
        (
            Some(&*long),
            49,
            vec!["Also deletes 1 ignored entry:", &*shortened],
        ),
        (
            Some("two\nlines\u{1b}[2J\0"),
            100,
            vec!["Also deletes 1 ignored entry: two\u{fffd}lines\u{fffd}[2J"],
        ),
        (Some(cut), 100, vec!["Also deletes many ignored files: a/"]),
        (
            Some("cut.en\n[truncated]"),
            100,
            vec!["Also deletes many ignored files"],
        ),
        (
            None,
            100,
            vec!["Ignored files could not be checked. Any are deleted too."],
        ),
    ] {
        let mut view = View::open("local", &listing());
        view.list_for_confirmation(&listing(), listed);
        let rows = view.rows(30, columns);
        let shown: Vec<_> = rows
            .iter()
            .skip_while(|row| !row.starts_with("Also deletes") && !row.starts_with("Ignored"))
            .take_while(|row| !row.starts_with("Deletion requires"))
            .collect();
        assert_eq!(shown, Vec::from_iter(&expected), "{listed:?} in {columns}");
    }
}

/// Names take only a row that the pane has, so they never disable a deletion. One that does not
/// fit in the row of the count is left out, not the names after it.
#[test]
fn names_of_ignored_files_do_not_take_the_room_of_the_confirmation() {
    let mut view = View::open("local", &listing());
    let files = ".claude/settings.local.json\0.env\0";
    view.list_for_confirmation(&listing(), Some(files));
    let needed = view.rows(30, 49).len();
    // Even the count has no room here.
    let disabled = view.rows(needed - 2, 49).join("\n");
    assert!(disabled.contains("Deletion disabled"), "{disabled}");
    view.key("Delete", vec![]);
    let shown = view.rows(needed - 1, 49).join("\n");
    assert!(
        shown.contains("Also deletes 2 ignored entries: .env\nDeletion requires"),
        "{shown}"
    );
    view.start_fetch("main");
}

/// The line about ignored files counts as a part of the confirmation.
#[test]
fn deletion_needs_room_for_the_ignored_files() {
    let mut view = View::open("local", &listing());
    view.list_for_confirmation(&listing(), Some("a.env\0"));
    view.rows(6, 200);
    view.key("Delete", vec![]);
    view.rows(7, 200);
    view.start_fetch("main");
}

#[test]
fn a_theme_change_redraws_the_view() {
    let mut view = View::confirming();
    crate::test_support::assert_redraws_for_themes(|event| {
        let done = view.test.update(CLIENT, event).unwrap();
        view.test.verify().unwrap();
        done.render_requested
    });
}
