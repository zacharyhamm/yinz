//! Recovering a transfer of which nothing is left, with real servers, supervisors and the CLI.
use super::*;
use crate::live_update::{coordinator::every_program_has_ended, journal::Journal};
use yinz_types::session_migration::{
    MigrationOwnership, MigrationPhase, SessionMigrationSnapshot, TerminalOwner,
};

const CONFIGURATION: &str = "detachable_panes true\nsession_serialization false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\nscreensaver false\n";

struct Transfer {
    fixture: Fixture,
    operation: String,
    programs: [i32; 2],
    /// Of the executable that the update replaced.
    inode: u64,
    source: u32,
}

impl Transfer {
    fn new(interruption: Interruption) -> Self {
        Self::with(interruption, CONFIGURATION, |_, _| {})
    }

    /// `before` runs once the session has started and before its update does.
    fn with(
        interruption: Interruption,
        configuration: &str,
        before: impl FnOnce(&Fixture, [i32; 2]),
    ) -> Self {
        let fixture = Fixture::new();
        fs::write(fixture.root.path().join("config.kdl"), configuration).unwrap();
        Self::of(fixture, interruption, before)
    }

    fn of(
        fixture: Fixture,
        interruption: Interruption,
        before: impl FnOnce(&Fixture, [i32; 2]),
    ) -> Self {
        fixture.start();
        let programs = ["first", "second"].map(|name| program(&fixture, name));
        before(&fixture, programs);
        let operation = uuid::Uuid::new_v4().to_string();
        let inode = fs::metadata(&fixture.binary).unwrap().ino();
        fixture.prepare(&operation);
        run_worker(
            &fixture,
            &ColdFixture {
                interruption: Some(interruption),
                socket: fixture.socket(),
                data: fixture.data.clone(),
                binary: fixture.binary.clone(),
                operation: operation.clone(),
                uncertain_adoption: false,
                crashed_replacement: false,
                lost_name: false,
            },
        );
        let mut transfer = Self {
            fixture,
            operation,
            programs,
            inode,
            source: 0,
        };
        transfer.source = transfer.journal().source.unwrap().server_pid;
        transfer
    }

    fn directory(&self) -> PathBuf {
        self.fixture.data.join("updates").join(&self.operation)
    }

    fn journal(&self) -> Journal {
        serde_json::from_slice(&fs::read(self.directory().join("journal.json")).unwrap()).unwrap()
    }

    fn edit_journal(&self, edit: impl FnOnce(&mut Journal)) {
        let mut journal = self.journal();
        edit(&mut journal);
        crate::live_update::journal::atomic_json(&self.directory().join("journal.json"), &journal)
            .unwrap();
    }

    fn snapshot(&self) -> SessionMigrationSnapshot {
        serde_json::from_slice(&fs::read(self.directory().join("snapshot.json")).unwrap()).unwrap()
    }

    fn edit_snapshot(&self, edit: impl FnOnce(&mut SessionMigrationSnapshot)) {
        let mut snapshot = self.snapshot();
        edit(&mut snapshot);
        crate::live_update::journal::atomic_json(
            &self.directory().join("snapshot.json"),
            &snapshot,
        )
        .unwrap();
    }

    fn supervisors(&self) -> Vec<u32> {
        let supervisors: Vec<_> = self
            .snapshot()
            .terminals
            .iter()
            .map(|(_, owner)| match owner {
                TerminalOwner::Supervisor { pid, .. } => *pid,
                owner => panic!("no supervisor: {owner:?}"),
            })
            .collect();
        assert_eq!(supervisors.len(), 2);
        supervisors
    }

    fn kill_supervisors(&self) {
        self.supervisors().into_iter().for_each(kill_server);
        assert!(every_program_has_ended(&self.snapshot()));
    }

    fn private(&self, prefix: &str) -> PathBuf {
        self.fixture
            .socket()
            .with_file_name(format!("{prefix}{}", self.operation))
    }

    fn try_recover(&self) -> (bool, String) {
        let output = self
            .fixture
            .command()
            .args(["update", "--recover", "--session", SESSION])
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }

    /// Recovers once, which has to end the update as failed.
    fn recover(&self) -> String {
        let (success, output) = self.try_recover();
        assert!(success, "{output}");
        assert_eq!(self.journal().phase, Phase::Failed, "{output}");
        assert_eq!(
            fs::metadata(&self.fixture.binary).unwrap().ino(),
            self.inode
        );
        for prefix in [".rollback-", ".update-"] {
            assert!(!self.private(prefix).exists(), "{prefix}: {output}");
            let saved = self
                .saved_sessions()
                .join(format!("{prefix}{}", self.operation));
            assert!(!saved.exists(), "{prefix}: {output}");
        }
        output
    }

    /// Recovers once, which has to fail and to keep what a later one needs.
    fn refuse(&self, expected: &str) -> String {
        let (success, output) = self.try_recover();
        assert!(!success, "{output}");
        assert!(output.contains(expected), "no {expected:?} in {output}");
        assert_eq!(self.journal().phase, Phase::RecoveryRequired, "{output}");
        assert!(self.directory().join("snapshot.json").exists());
        assert!(!self.journal().source_restored);
        output
    }

    fn assert_still_published(&self) {
        assert_ne!(
            fs::metadata(&self.fixture.binary).unwrap().ino(),
            self.inode
        );
        assert_eq!(
            Transaction::open(&self.fixture.binary, &self.fixture.data, &self.operation)
                .unwrap()
                .status(),
            crate::update::transaction::Status::Published
        );
    }

    fn saved_sessions(&self) -> PathBuf {
        let mut found = find(&self.fixture.root.path().join("cache"), "session_info");
        found.pop().unwrap_or_else(|| "/nonexistent".into())
    }

    /// Runs `during` while one supervisor cannot be found, so no server can take its terminal.
    fn hiding_a_supervisor<T>(&self, during: impl FnOnce() -> T) -> T {
        let socket = self.snapshot().tabs[1].payload.tiled_panes[0]
            .control_socket
            .clone();
        let hidden = socket.with_extension("hidden");
        fs::rename(&socket, &hidden).unwrap();
        let result = during();
        fs::rename(&hidden, &socket).unwrap();
        result
    }

    /// The pid of the server that a recovery left when it failed.
    fn leave_recovery_server(&self) -> u32 {
        self.hiding_a_supervisor(|| self.refuse(""));
        let server = self.journal().recovery_source_identity.unwrap();
        let listening = Peer::connect(&self.private(".rollback-")).inventory(&self.operation);
        assert_eq!(listening.server_pid, server.server_pid);
        server.server_pid
    }

    fn assert_programs_run(&self) {
        self.programs.into_iter().for_each(assert_runs);
    }

    /// An update of any kind can start for the session and the installation.
    fn assert_another_update_starts(&self) {
        let next = uuid::Uuid::new_v4().to_string();
        let store =
            Store::open_with_source(&self.fixture.socket(), &self.fixture.data, &next, true)
                .unwrap();
        assert_eq!(store.journal.operation, next);
        Transaction::prepare(
            &self.fixture.release(),
            &self.fixture.binary,
            &self.fixture.data,
            &next,
        )
        .unwrap()
        .rollback()
        .unwrap();
    }
}

fn find(directory: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        if entry.file_name() == name {
            found.push(entry.path());
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            found.extend(find(&entry.path(), name));
        }
    }
    found
}

fn assert_runs(pid: i32) {
    assert!(
        !yinz_process::liveness::has_exited(pid.cast_unsigned()).unwrap(),
        "program {pid} was ended"
    );
}

/// Starts a session with one program, and returns that program and the session's server.
fn start_session(fixture: &Fixture, session: &str, program_name: &str) -> (i32, Inventory) {
    let root = fixture.root.path();
    let layout = format!(
        "layout {{ pane command=\"{}\" {{ args \"run\" \"{program_name}\" \"{}\"; }}; }}",
        root.join("pane").display(),
        root.join(format!("{program_name}-input")).display()
    );
    fixture.success(&[
        "--layout-string",
        &layout,
        "attach",
        "--create-background",
        session,
    ]);
    let pid = program(fixture, program_name);
    (pid, inventory(fixture, session))
}

fn inventory(fixture: &Fixture, session: &str) -> Inventory {
    Peer::connect(&fixture.socket().with_file_name(session))
        .inventory(&uuid::Uuid::new_v4().to_string())
}

/// The supervisor of `program`.
fn supervisor(fixture: &Fixture, program: i32) -> u32 {
    let list = fixture.success(&["pty-host", "list", "--json"]);
    let list: Vec<serde_json::Value> = serde_json::from_slice(&list).unwrap();
    let host = list.iter().find(|host| host["child_pid"] == program);
    let pid =
        host.unwrap_or_else(|| panic!("no program {program} in {list:?}"))["host_pid"].as_u64();
    pid.unwrap().try_into().unwrap()
}

/// The line of `yinz pty-host list` for the supervisor of `program`.
fn listed(fixture: &Fixture, program: i32) -> String {
    let list = String::from_utf8(fixture.success(&["pty-host", "list"])).unwrap();
    list.lines()
        .find(|line| {
            line.split_whitespace()
                .any(|word| word == program.to_string())
        })
        .unwrap_or_else(|| panic!("no program {program} in {list}"))
        .to_owned()
}

#[test]
fn transfer_whose_programs_died_with_its_source_is_ended_by_one_recovery() {
    let transfer = Transfer::new(Interruption::Released);
    kill_server(transfer.source);
    transfer.kill_supervisors();
    let output = transfer.recover();
    assert!(output.contains("had ended before"), "{output}");
    transfer.assert_another_update_starts();
}

/// A client on another host has the release, and nobody can ask it any more.
#[test]
fn dead_transfer_is_ended_without_a_client_of_another_host() {
    let transfer = Transfer::new(Interruption::Released);
    transfer.edit_journal(|journal| {
        let server = journal.participants[0].clone();
        journal.participants.push(Participant {
            installation: Installation {
                host: "client-host".into(),
                executable: "/client/yinz".into(),
                ..server.installation
            },
            route: Route::Client(ClientId::new(7)),
            state: ParticipantState::Published,
        });
    });
    // The adoption that the replacement did not acknowledge protects nothing any more.
    transfer.edit_snapshot(|snapshot| snapshot.ownership[0].1 = MigrationOwnership::Adopting);
    kill_server(transfer.source);
    let refusal = transfer.refuse("unacknowledged adoption");
    assert!(refusal.contains("local programs have ended"), "{refusal}");
    assert!(
        refusal.contains("yinz update --recover --session"),
        "{refusal}"
    );
    assert!(!refusal.contains("Every recovery"), "{refusal}");
    transfer.assert_still_published();
    transfer.assert_programs_run();
    transfer.kill_supervisors();
    transfer.recover();
    let journal = transfer.journal();
    assert_eq!(journal.left_behind.len(), 1);
    assert_eq!(journal.left_behind[0].state, ParticipantState::Published);
    assert!(
        journal
            .errors
            .iter()
            .any(|error| error.contains("/client/yinz on client-host")),
        "{:?}",
        journal.errors
    );
    transfer.assert_another_update_starts();
}

#[test]
fn one_program_that_still_runs_keeps_its_transfer_open() {
    let transfer = Transfer::new(Interruption::Released);
    let [ended, survivor] = transfer
        .programs
        .map(|program| supervisor(&transfer.fixture, program));
    kill_server(transfer.source);
    kill_server(ended);
    transfer.refuse("");
    assert_runs(transfer.programs[1]);
    // One that cannot be reached is no less alive.
    transfer.hiding_a_supervisor(|| transfer.refuse(""));
    assert_runs(transfer.programs[1]);
    kill_server(survivor);
    // The server that the first recovery started goes too.
    let server = transfer.journal().recovery_source_identity.unwrap();
    transfer.recover();
    assert!(yinz_process::liveness::has_exited(server.server_pid).unwrap());
}

/// The source had only announced its terminals when it died.
#[test]
fn transfer_that_was_only_prepared_ends_once_its_recorded_programs_have() {
    let transfer = Transfer::new(Interruption::Released);
    let recorded = transfer.supervisors();
    transfer.edit_snapshot(|snapshot| {
        snapshot.phase = MigrationPhase::Prepared;
        snapshot.tabs.clear();
        snapshot.ownership.clear();
    });
    kill_server(transfer.source);
    let mut terminals = Vec::new();
    for records in [true, false] {
        if !records {
            transfer.edit_snapshot(|snapshot| terminals = std::mem::take(&mut snapshot.terminals));
        }
        let output = transfer.refuse("`yinz pty-host list`");
        assert!(output.contains("`yinz pty-host adopt ID`"), "{output}");
        transfer.assert_still_published();
        transfer.assert_programs_run();
        for supervisor in &recorded {
            assert!(!yinz_process::liveness::has_exited(*supervisor).unwrap());
        }
    }
    recorded.into_iter().for_each(kill_server);
    // Nothing tells whose terminals those were.
    transfer.refuse("");
    transfer.edit_snapshot(|snapshot| snapshot.terminals = terminals);
    transfer.recover();
}

/// Every command of the session had finished, and only its output is left.
fn finished(fixture: &Fixture, programs: [i32; 2]) {
    programs
        .map(i32::cast_unsigned)
        .into_iter()
        .for_each(kill_server);
    // A pane is held once its server has seen the end of its command.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let panes = String::from_utf8(fixture.success(&[
            "--session",
            SESSION,
            "action",
            "list-panes",
            "--json",
        ]))
        .unwrap();
        if panes.matches("\"exited\": true").count() + panes.matches("\"exited\":true").count() == 2
        {
            return;
        }
        assert!(Instant::now() < deadline, "{panes}");
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

fn give_up_finished_panes(earlier_recovery: bool) {
    let transfer = Transfer::with(Interruption::Released, CONFIGURATION, finished);
    kill_server(transfer.source);
    if earlier_recovery {
        // Fails at the rename, with a server that has every pane.
        let claim =
            yinz_ipc::session_ownership::SessionOwnership::acquire(&transfer.fixture.socket())
                .unwrap()
                .unwrap();
        transfer.refuse("");
        drop(claim);
        assert!(transfer.private(".rollback-").exists());
    }
    let (program, new) = start_session(&transfer.fixture, SESSION, "third");
    let output = transfer.recover();
    assert!(
        output.contains("Another session now has the name"),
        "{output}"
    );
    let kept = inventory(&transfer.fixture, SESSION);
    assert_eq!(kept.server_pid, new.server_pid);
    assert_eq!(kept.server_instance, new.server_instance);
    assert_runs(program);
    transfer.assert_another_update_starts();
}

#[test]
fn finished_panes_are_given_up_for_another_session_that_has_the_name() {
    give_up_finished_panes(false);
}

#[test]
fn finished_panes_of_an_earlier_recovery_are_given_up_too() {
    give_up_finished_panes(true);
}

#[test]
fn finished_panes_are_restored_if_the_name_is_free() {
    let transfer = Transfer::with(Interruption::Released, CONFIGURATION, finished);
    kill_server(transfer.source);
    let output = transfer.recover();
    assert!(output.contains("was restored"), "{output}");
    assert!(transfer.journal().source_restored);
    assert_eq!(inventory(&transfer.fixture, SESSION).session, SESSION);
}

/// The user follows the advice of the refusal, word by word.
fn recover_after_renaming_the_other_session(hide_a_supervisor: bool) {
    let transfer = Transfer::new(Interruption::Released);
    kill_server(transfer.source);
    let (program, new) = start_session(&transfer.fixture, SESSION, "third");
    let output = if hide_a_supervisor {
        let output = transfer.hiding_a_supervisor(|| transfer.refuse(""));
        // Ending a session of their name would end them now.
        transfer.assert_programs_run();
        for program in transfer.programs {
            let listed = listed(&transfer.fixture, program);
            assert!(
                listed.contains(SESSION) && listed.contains("orphaned"),
                "{listed}"
            );
        }
        output
    } else {
        transfer.refuse("already")
    };
    let rename = format!("yinz --session {SESSION} action rename-session NEW_NAME");
    assert!(output.contains(&rename), "{output}");
    assert!(
        output.contains(&format!("do not run `yinz kill-session {SESSION}`")),
        "{output}"
    );
    let arguments = rename.replace("NEW_NAME", "renamed");
    let arguments: Vec<_> = arguments.split(' ').skip(1).collect();
    transfer.fixture.success(&arguments);
    transfer.recover();
    transfer.assert_programs_run();
    let restored = inventory(&transfer.fixture, SESSION);
    assert_ne!(restored.server_pid, new.server_pid);
    for program in transfer.programs {
        assert!(!listed(&transfer.fixture, program).contains("orphaned"));
    }
    assert_runs(program);
    let renamed = inventory(&transfer.fixture, "renamed");
    assert_eq!(renamed.server_pid, new.server_pid);
}

#[test]
fn recovery_that_cannot_have_its_name_says_how_to_get_it_back() {
    recover_after_renaming_the_other_session(false);
}

#[test]
fn recovery_that_fails_before_its_name_does_not_endanger_the_programs_either() {
    recover_after_renaming_the_other_session(true);
}

/// A session of the same name crashed, and its program goes on without a server.
fn orphan(fixture: &Fixture) -> i32 {
    let (program, server) = start_session(fixture, SESSION, "third");
    kill_server(server.server_pid);
    let listed = listed(fixture, program);
    assert!(listed.contains("orphaned"), "{listed}");
    program
}

fn assert_orphan_survived(fixture: &Fixture, program: i32) {
    assert_runs(program);
    let listed = listed(fixture, program);
    assert!(
        listed.contains(SESSION) && listed.contains("orphaned"),
        "{listed}"
    );
}

#[test]
fn ending_a_transfer_stops_its_recovery_server_and_no_program_of_another_session() {
    let transfer = Transfer::new(Interruption::Released);
    kill_server(transfer.source);
    let server = transfer.leave_recovery_server();
    transfer.kill_supervisors();
    let program = orphan(&transfer.fixture);
    transfer.recover();
    assert!(yinz_process::liveness::has_exited(server).unwrap());
    assert_orphan_survived(&transfer.fixture, program);
}

#[test]
fn ending_a_transfer_stops_its_replacement_and_no_program_of_another_session() {
    let transfer = Transfer::new(Interruption::Adopted);
    let replacement = transfer.journal().replacement_identity.unwrap().server_pid;
    kill_server(transfer.source);
    transfer.kill_supervisors();
    let program = orphan(&transfer.fixture);
    transfer.recover();
    assert!(yinz_process::liveness::has_exited(replacement).unwrap());
    assert_orphan_survived(&transfer.fixture, program);
}

#[test]
fn rolling_back_a_transfer_ends_no_program_that_is_not_in_it() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join("config.kdl"), CONFIGURATION).unwrap();
    // `start` writes the script that this session runs too.
    let script = fixture.root.path().join("pane");
    fixture.start();
    kill_server(inventory(&fixture, SESSION).server_pid);
    let earlier = ["first", "second"].map(|name| program(&fixture, name));
    for name in ["first", "second"] {
        fs::remove_file(fixture.root.path().join(format!("{name}-input.pid"))).unwrap();
    }
    fs::remove_file(script).unwrap();
    let transfer = Transfer::of(fixture, Interruption::Adopted, |_, _| {});
    let replacement = transfer.journal().replacement_identity.unwrap().server_pid;
    transfer.recover();
    assert!(transfer.journal().source_restored);
    assert_eq!(
        inventory(&transfer.fixture, SESSION).server_pid,
        transfer.source
    );
    assert!(yinz_process::liveness::has_exited(replacement).unwrap());
    transfer.assert_programs_run();
    for program in earlier {
        assert_orphan_survived(&transfer.fixture, program);
    }
}

/// The replacement had taken the session's name, and with it the folder of its saved layout.
#[test]
fn session_that_died_while_its_name_was_handed_over_can_be_resurrected() {
    let configuration = CONFIGURATION.replace("session_serialization false\n", "");
    for replacement_lives in [false, true] {
        let transfer = Transfer::with(Interruption::Named, &configuration, |fixture, _| {
            fixture.success(&["--session", SESSION, "action", "save-session"]);
        });
        let replacement = transfer.journal().replacement_identity.unwrap().server_pid;
        kill_server(transfer.source);
        if !replacement_lives {
            kill_server(replacement);
        }
        // As if it had died before its first save under that name.
        let saved = transfer.saved_sessions();
        let retired = saved.join(format!(".retired-{}", transfer.operation));
        assert!(retired.exists());
        if !replacement_lives {
            fs::remove_dir_all(saved.join(SESSION)).unwrap();
        }
        transfer.kill_supervisors();
        let output = transfer.recover();
        assert!(
            output.contains(&format!("`yinz attach {SESSION}` resurrects")),
            "{output}"
        );
        // The replacement had saved a later one, and no saved layout is ever thrown away.
        assert_eq!(retired.exists(), replacement_lives);
        transfer
            .fixture
            .success(&["attach", "--create-background", SESSION]);
        let layout = transfer
            .fixture
            .success(&["--session", SESSION, "action", "dump-layout"]);
        let layout = String::from_utf8(layout).unwrap();
        assert!(
            layout.contains("first-input") && layout.contains("second-input"),
            "{layout}"
        );
    }
}

/// A recovery has given the session back to its user, and only a client on another host is still
/// due. The snapshot says nothing about that session any more.
#[test]
fn restored_session_goes_on_after_every_program_of_the_transfer_has_ended() {
    let client = Fixture::new();
    let transfer = Transfer::new(Interruption::Released);
    let client_inode = fs::metadata(&client.binary).unwrap().ino();
    let installation: Installation = serde_json::from_value(
        crate::live_update::participate(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            yinz_types::update_client::ParticipantInvocation {
                executable: client.binary.clone(),
                data_dir: Some(client.data.clone()),
                request: ParticipantRequest::Inventory,
            },
        )
        .unwrap(),
    )
    .unwrap();
    client.prepare(&transfer.operation);
    Transaction::open(&client.binary, &client.data, &transfer.operation)
        .unwrap()
        .publish()
        .unwrap();
    transfer.edit_journal(|journal| {
        journal.participants.push(Participant {
            installation,
            route: Route::Client(ClientId::new(7)),
            state: ParticipantState::Published,
        });
    });
    kill_server(transfer.source);
    let still_due = || {
        let (success, output) = transfer.try_recover();
        assert!(!success, "{output}");
        assert!(output.contains("source session is restored"), "{output}");
        let journal = transfer.journal();
        assert!(journal.source_restored);
        assert_eq!(journal.phase, Phase::RecoveryRequired);
        assert_eq!(journal.participants[1].state, ParticipantState::Published);
        assert!(journal.left_behind.is_empty());
        inventory(&transfer.fixture, SESSION)
    };
    let restored = still_due();
    let root = transfer.fixture.root.path();
    transfer.fixture.success(&[
        "--session",
        SESSION,
        "action",
        "new-pane",
        "--",
        root.join("pane").to_str().unwrap(),
        "run",
        "third",
        root.join("third-input").to_str().unwrap(),
    ]);
    let program = program(&transfer.fixture, "third");
    transfer.kill_supervisors();
    let unchanged = |current: Inventory| {
        assert_eq!(current.server_pid, restored.server_pid);
        assert_eq!(current.server_instance, restored.server_instance);
        assert_runs(program);
        assert!(!listed(&transfer.fixture, program).contains("orphaned"));
    };
    unchanged(still_due());

    let mut command = client.command();
    command
        .env("YINZ_SOCKET_DIR", transfer.fixture.root.socket_dir())
        .args(["attach", SESSION]);
    let attached = Attached::start_command(command);
    attached.wait_for("READY-third");
    let (success, output) = transfer.try_recover();
    assert!(success, "{output}");
    assert_eq!(transfer.journal().phase, Phase::Failed);
    assert_eq!(fs::metadata(&client.binary).unwrap().ino(), client_inode);
    unchanged(inventory(&transfer.fixture, SESSION));
}
