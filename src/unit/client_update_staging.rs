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
            "detachable_panes true\nmirror_session false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\n",
        )
        .unwrap();
        fixture.start();
        let first = Attached::start(&fixture);
        first.wait_for("READY-first");
        let separate_binary = fixture.executables().join("separate-yinz");
        fs::copy(&fixture.binary, &separate_binary).unwrap();
        let separate_data = fixture.root.path().join("separate-data");
        yinz_runtime::builtin_generation::install(&separate_data).unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        fixture.prepare(&operation);
        drop(
            Transaction::prepare(
                &fixture.release(),
                &separate_binary,
                &separate_data,
                &operation,
            )
            .unwrap(),
        );
        let release = fixture_release();
        write_receipt(&fixture.data, &fixture.binary, &operation, &release);
        write_receipt(&separate_data, &separate_binary, &operation, &release);
        Self {
            fixture,
            operation,
            _first: first,
            separate_binary,
            separate_data,
        }
    }

    fn update(&self) -> Child {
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
        self.attach(
            self.fixture
                .command_for(&self.separate_binary, &self.separate_data),
        )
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
        .fixture
        .command_for(&staging.separate_binary, &staging.separate_data)
        .args(["update", "--recover"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        staging.separate_status(),
        crate::update::transaction::Status::RolledBack
    );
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
