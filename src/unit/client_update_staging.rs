//! What a user can do to a session while its update is staged, against real servers and clients.
use super::{
    native::{
        channel_release, finish_coordinator, fixture_release, spawn_coordinator, update_journal,
        write_receipt,
    },
    *,
};
use crate::live_update::journal::{Journal, Phase};

/// A session with one attached client that shares its installation, and a second installation
/// for clients that attach later. The release is staged already in both.
struct Staging {
    fixture: Fixture,
    operation: String,
    _first: Attached,
    separate_binary: PathBuf,
    separate_data: PathBuf,
}

impl Staging {
    fn new() -> Self {
        let fixture = Fixture::new();
        // Panes must sit in transferable pty hosts for the session to migrate.
        fs::write(
            fixture.root.path().join("config.kdl"),
            "detachable_panes true\nmirror_session false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\nscreensaver false\n",
        )
        .unwrap();
        fixture.start();
        let first = Attached::start(&fixture);
        first.wait_for("READY-first");
        let operation = uuid::Uuid::new_v4().to_string();
        fixture.prepare(&operation);
        write_receipt(
            &fixture.data,
            &fixture.binary,
            &operation,
            &fixture_release(),
        );
        let (separate_binary, separate_data) = install(&fixture, &operation, "separate");
        Self {
            fixture,
            operation,
            _first: first,
            separate_binary,
            separate_data,
        }
    }

    fn update(&self) -> Child {
        self.update_with_answer_timeout(None)
    }

    fn update_with_answer_timeout(&self, client_answer_timeout: Option<Duration>) -> Child {
        let request = self.fixture.root.path().join("coordinator.json");
        fs::write(
            &request,
            serde_json::to_vec(&CoordinatorFixture {
                socket: self.fixture.socket(),
                data: self.fixture.data.clone(),
                operation: self.operation.clone(),
                release: fixture_release(),
                stale_clients: false,
                expect_recovery: false,
                resume: None,
                recovery_error: None,
                build_version: channel_release(
                    yinz_types::session_update::ReleaseChannel::Prerelease,
                )
                .build_version,
                refusal: None,
                discover: false,
                client_answer_timeout,
            })
            .unwrap(),
        )
        .unwrap();
        spawn_coordinator(&self.fixture, &request)
    }

    fn finish(&self, coordinator: Child) -> Journal {
        finish_coordinator(coordinator, &self.fixture, &|| false, &|log_path| {
            coordinator_diagnostics(&self.fixture, &self.operation, log_path)
        });
        update_journal(&self.fixture, &self.operation)
    }

    fn clients(&self) -> Vec<ClientId> {
        Peer::connect(&self.fixture.socket())
            .inventory(&self.operation)
            .clients
            .into_iter()
            .filter(|client| client.supports_update)
            .map(|client| client.id)
            .collect()
    }

    fn separate_command(&self) -> Command {
        self.fixture
            .command_for(&self.separate_binary, &self.separate_data)
    }

    /// Attach through `command`'s installation and return the new client with its id.
    fn attach(&self, mut command: Command) -> (Attached, ClientId) {
        let before = self.clients();
        command.args(["attach", SESSION]);
        let client = Attached::start_command(command);
        client.wait_for("READY-first");
        let id = self
            .clients()
            .into_iter()
            .find(|id| !before.contains(id))
            .expect("the new client is attached");
        (client, id)
    }

    fn attach_shared(&self) -> (Attached, ClientId) {
        self.attach(self.fixture.command())
    }

    fn attach_separate(&self) -> (Attached, ClientId) {
        self.attach(self.separate_command())
    }

    /// Ends the client as a closed terminal window does, and waits until the server noticed.
    fn leave(&self, client: Attached, id: ClientId) {
        drop(client);
        let deadline = Instant::now() + TIMEOUT;
        while self.clients().contains(&id) {
            assert!(Instant::now() < deadline, "client {id} never left");
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }

    fn separate_status(&self) -> crate::update::transaction::Status {
        Transaction::open(&self.separate_binary, &self.separate_data, &self.operation)
            .unwrap()
            .status()
    }
}

/// Another installation of the fixture's release, with `operation` staged in it.
fn install(fixture: &Fixture, operation: &str, name: &str) -> (PathBuf, PathBuf) {
    let binary = fixture.executables().join(format!("{name}-yinz"));
    fs::copy(&fixture.binary, &binary).unwrap();
    let data = fixture.root.path().join(format!("{name}-data"));
    yinz_runtime::builtin_generation::install(&data).unwrap();
    drop(Transaction::prepare(&fixture.release(), &binary, &data, operation).unwrap());
    write_receipt(&data, &binary, operation, &fixture_release());
    (binary, data)
}

/// Stops the client as a sleeping laptop does: its connection stays open, and nothing reads it.
fn suspend(client: &Attached) {
    signal(client, nix::sys::signal::Signal::SIGSTOP);
}

fn signal(client: &Attached, signal: nix::sys::signal::Signal) {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(client.child.id().try_into().unwrap()),
        signal,
    )
    .unwrap();
}

#[test]
fn client_that_joins_and_leaves_while_the_update_is_staged_does_not_fail_it() {
    let staging = Staging::new();
    let mut coordinator = staging.update();
    let mut late = None;
    while_staging(&staging.fixture, &mut coordinator, || {
        late = Some((staging.attach_shared(), staging.attach_separate()));
    });
    let ((shared, shared_id), (_separate, separate_id)) = late.unwrap();
    // The late installation is staged next, once both late clients are known.
    while_staging(&staging.fixture, &mut coordinator, || {
        staging.leave(shared, shared_id);
    });
    let journal = staging.finish(coordinator);
    assert_eq!(journal.phase, Phase::Complete, "{:?}", journal.errors);
    assert!(journal.disconnected_clients.contains(&shared_id));
    assert!(journal.restarted_clients.contains(&separate_id));
}

#[test]
fn separately_installed_client_that_leaves_while_it_is_staged_keeps_its_release() {
    let staging = Staging::new();
    let installed = fs::metadata(&staging.separate_binary).unwrap().ino();
    let (separate, separate_id) = staging.attach_separate();
    let mut coordinator = staging.update();
    while_staging(&staging.fixture, &mut coordinator, || {});
    while_staging(&staging.fixture, &mut coordinator, || {
        staging.leave(separate, separate_id);
    });
    let journal = staging.finish(coordinator);
    assert_eq!(journal.phase, Phase::Complete, "{:?}", journal.errors);
    assert!(journal.disconnected_clients.contains(&separate_id));
    assert_eq!(
        fs::metadata(&staging.separate_binary).unwrap().ino(),
        installed
    );
    assert_eq!(
        staging.separate_status(),
        crate::update::transaction::Status::Prepared
    );
    // Its own next update is not held up by the one that it left.
    let output = staging
        .separate_command()
        .args(["update", "--recover"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        staging.separate_status(),
        crate::update::transaction::Status::RolledBack
    );
}

#[test]
fn client_suspended_after_it_was_staged_neither_fails_the_update_nor_keeps_it_open() {
    let staging = Staging::new();
    let installed = fs::metadata(&staging.separate_binary).unwrap().ino();
    let (other_binary, other_data) = install(&staging.fixture, &staging.operation, "other");
    let (mut suspended, suspended_id) = staging.attach_separate();
    let (_other, other_id) =
        staging.attach(staging.fixture.command_for(&other_binary, &other_data));
    // The other clients have to answer within this too.
    let mut coordinator = staging.update_with_answer_timeout(Some(Duration::from_secs(5)));
    // The session's own installation, then the first client's.
    while_staging(&staging.fixture, &mut coordinator, || {});
    while_staging(&staging.fixture, &mut coordinator, || {});
    while_staging(&staging.fixture, &mut coordinator, || suspend(&suspended));
    let journal = staging.finish(coordinator);
    assert_eq!(journal.phase, Phase::Complete, "{:?}", journal.errors);
    assert!(journal.disconnected_clients.contains(&suspended_id));
    assert!(journal.restarted_clients.contains(&other_id));
    assert_eq!(
        fs::metadata(&staging.separate_binary).unwrap().ino(),
        installed
    );
    assert_eq!(
        staging.separate_status(),
        crate::update::transaction::Status::Prepared
    );
    // Once its machine wakes up, the client learns that it was detached and ends.
    signal(&suspended, nix::sys::signal::Signal::SIGCONT);
    let deadline = Instant::now() + TIMEOUT;
    while suspended.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the detached client never ended");
        std::thread::park_timeout(Duration::from_millis(20));
    }
    assert_eq!(
        staging.separate_status(),
        crate::update::transaction::Status::Prepared
    );
}

/// From here on the session is paused, so a client that falls silent now must not hold it for as
/// long as the server would wait.
#[test]
fn client_suspended_right_before_its_publication_is_skipped() {
    use crate::live_update::{
        coordinator,
        journal::{Participant, ParticipantState, Route, Store},
        transport::Connection,
    };
    const SERVER_LIMIT: Duration = Duration::from_secs(30);
    let staging = Staging::new();
    let (suspended, id) = staging.attach_separate();
    let installation: Installation =
        serde_json::from_value(Peer::connect(&staging.fixture.socket()).participant(
            &staging.operation,
            id,
            ParticipantRequest::Inventory,
        ))
        .unwrap();
    let mut store = Store::open(
        &staging.fixture.socket(),
        &staging.fixture.data,
        &staging.operation,
    )
    .unwrap();
    store.journal.participants = vec![Participant {
        installation,
        route: Route::Client(id),
        state: ParticipantState::Prepared,
    }];
    store.phase(Phase::Transfer).unwrap();
    let mut source = Connection::connect(&staging.fixture.socket()).unwrap();
    coordinator::CLIENT_ANSWER_TIMEOUT.set(Some(Duration::from_secs(5)));
    suspend(&suspended);
    let started = Instant::now();
    let published = coordinator::publish_participants(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        &mut source,
    );
    let held = started.elapsed();
    assert!(
        published.is_ok(),
        "{published:?}: {:?}",
        store.journal.participants
    );
    assert!(held < SERVER_LIMIT, "the session was held for {held:?}");
    assert!(store.journal.participants.is_empty());
    assert_eq!(
        store.journal.left_behind[0].state,
        ParticipantState::Prepared
    );
    assert!(!staging.clients().contains(&id));
}

/// The notification of the abandoned update names the session as the update knows it.
#[test]
fn coordinator_killed_after_the_session_was_renamed_is_recovered_under_its_first_name() {
    let staging = Staging::new();
    let mut coordinator = staging.update();
    let held = hold_staging(&staging.fixture, &mut coordinator);
    staging
        .fixture
        .success(&["--session", SESSION, "action", "rename-session", "renamed"]);
    coordinator.kill().unwrap();
    coordinator.wait().unwrap();
    drop(held);
    let output =
        String::from_utf8(
            staging
                .fixture
                .success(&["update", "--recover", "--session", SESSION]),
        )
        .unwrap();
    assert!(
        output.contains("The previous installation was restored"),
        "{output}"
    );
    let journal = update_journal(&staging.fixture, &staging.operation);
    assert_eq!(journal.phase, Phase::Failed);
    // The session keeps running under the name that the user gave it.
    let renamed = staging.fixture.socket().with_file_name("renamed");
    assert_eq!(
        Peer::connect(&renamed)
            .inventory(&staging.operation)
            .session,
        "renamed"
    );
}

/// A rename gives up on a checkpoint after a few seconds so that the session can end. The update
/// renames the session too, and a busy disk must not make it fail.
#[cfg(target_os = "linux")]
#[test]
fn checkpoint_slower_than_a_rename_waits_does_not_fail_the_update() {
    use super::stalled_checkpoint::{refused_renames, StalledCheckpoint};
    let staging = Staging::new();
    let root = staging.fixture.root.path();
    let folder = root
        .join("cache/yinz")
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join("session_info")
        .join(SESSION);
    let checkpoint = StalledCheckpoint::hold(&folder);
    let mut coordinator = staging.update();
    // The update gets there after it has staged and moved everything.
    let deadline = Instant::now() + Duration::from_secs(120);
    while refused_renames(root) == 0 {
        assert!(
            Instant::now() < deadline && coordinator.try_wait().unwrap().is_none(),
            "the update never waited for the checkpoint: {}",
            fs::read_to_string(root.join("coordinator.log")).unwrap()
        );
        std::thread::park_timeout(Duration::from_millis(10));
    }
    drop(checkpoint);
    let journal = staging.finish(coordinator);
    assert_eq!(journal.phase, Phase::Complete, "{:?}", journal.errors);
    assert!(journal.errors.is_empty(), "{:?}", journal.errors);
    assert_eq!(
        Peer::connect(&staging.fixture.socket())
            .inventory(&staging.operation)
            .session,
        SESSION
    );
}
