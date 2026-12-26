//! What an update leaves in an installation that it staged but could not reach again.
use super::*;
use crate::update::transaction::{recover_standalone, RecoveryOutcome, Status, Transaction};
use std::fs;

const OTHER_HOST: &str = "5f2f7a3c-7e0b-4c0f-9f0a-1c8d1f0b7a01";
const THIS_HOST: &str = "5f2f7a3c-7e0b-4c0f-9f0a-1c8d1f0b7a02";

struct Installed {
    _directory: tempfile::TempDir,
    release: PathBuf,
    binary: PathBuf,
    data: PathBuf,
}

impl Installed {
    fn new() -> Self {
        let directory = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let release = directory.path().join("release");
        let data = directory.path().join("data");
        for root in [&release, &data] {
            fs::create_dir_all(root.join("plugins/builtins")).unwrap();
        }
        fs::write(release.join("yinz"), b"new binary").unwrap();
        fs::write(release.join("plugins/builtins/app.js"), b"new plugin").unwrap();
        let binary = directory.path().join("yinz");
        fs::write(&binary, b"old binary").unwrap();
        fs::write(data.join("plugins/builtins/app.js"), b"old plugin").unwrap();
        Self {
            _directory: directory,
            release,
            binary,
            data,
        }
    }

    fn stage(&self, operation: &str) -> Transaction {
        Transaction::prepare(&self.release, &self.binary, &self.data, operation).unwrap()
    }

    fn status(&self, operation: &str) -> Status {
        Transaction::open(&self.binary, &self.data, operation)
            .unwrap()
            .status()
    }

    /// The record that a helper leaves when it is killed.
    fn interrupt(&self, status: Status) {
        let path = self.binary.with_file_name(".yinz.yinz-update.json");
        let mut journal: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        journal["status"] = serde_json::to_value(status).unwrap();
        fs::write(path, serde_json::to_vec(&journal).unwrap()).unwrap();
    }

    fn recover(&self) -> Result<RecoveryOutcome> {
        recover_standalone(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &self.binary,
            &self.data,
        )
    }

    fn request(&self, request: ParticipantRequest) -> Result<serde_json::Value> {
        participate(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            ParticipantInvocation {
                data_dir: Some(self.data.clone()),
                executable: self.binary.clone(),
                request,
            },
        )
    }

    fn assert_holds(&self, release: &str) {
        assert_eq!(
            fs::read_to_string(&self.binary).unwrap(),
            format!("{release} binary")
        );
        assert_eq!(
            fs::read_to_string(self.data.join("plugins/builtins/app.js")).unwrap(),
            format!("{release} plugin")
        );
    }
}

/// A session on another host staged its update here, then was quit or lost this client. Its
/// journal is there, so recovery on this host cannot consult it.
#[test]
fn staging_for_a_session_of_another_host_does_not_block_later_updates() {
    for status in [Status::Staging, Status::Prepared] {
        let installed = Installed::new();
        drop(installed.stage(OTHER_HOST));
        installed.interrupt(status);
        assert!(matches!(
            installed.recover().unwrap(),
            RecoveryOutcome::Recovered(operation) if operation == OTHER_HOST
        ));
        installed.assert_holds("old");
        installed.stage(THIS_HOST).publish().unwrap();
        // The other session can still be updating. It fails, and its rollback must not wait for
        // the update that owns the installation now.
        let refused = installed
            .request(ParticipantRequest::Publish {
                operation: OTHER_HOST.into(),
            })
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("another update took over"),
            "{refused:#}"
        );
        for _ in 0..2 {
            installed
                .request(ParticipantRequest::Rollback {
                    operation: OTHER_HOST.into(),
                    prepare_unconfirmed: false,
                })
                .unwrap();
        }
        installed.assert_holds("new");
        assert_eq!(installed.status(THIS_HOST), Status::Published);
    }
}

#[test]
fn installation_that_may_be_published_is_never_discarded() {
    for status in [Status::Publishing, Status::Published, Status::RollingBack] {
        let installed = Installed::new();
        installed.stage(OTHER_HOST).publish().unwrap();
        installed.interrupt(status);
        assert!(installed.recover().is_err(), "{status:?}");
        installed.assert_holds("new");
        assert_eq!(installed.status(OTHER_HOST), status);
    }
}

#[test]
fn staging_for_a_session_of_this_host_is_left_to_its_coordinator_until_it_ends() {
    let installed = Installed::new();
    drop(installed.stage(OTHER_HOST));
    let session = installed.data.join("updates").join(OTHER_HOST);
    fs::create_dir_all(&session).unwrap();
    for unfinished in [
        "{}",
        r#"{"phase":"Prepare"}"#,
        r#"{"phase":"RecoveryRequired"}"#,
    ] {
        fs::write(session.join("journal.json"), unfinished).unwrap();
        assert!(installed.recover().is_err(), "{unfinished}");
        assert_eq!(installed.status(OTHER_HOST), Status::Prepared);
    }
    // Once that update is over, nobody else comes back for what it staged.
    fs::write(session.join("journal.json"), r#"{"phase":"Complete"}"#).unwrap();
    installed.recover().unwrap();
    installed.assert_holds("old");
    installed.stage(THIS_HOST).rollback().unwrap();
}

#[test]
fn helper_that_still_works_for_the_other_session_keeps_its_staging() {
    let installed = Installed::new();
    drop(installed.stage(OTHER_HOST));
    let receipt = ParticipantReceipt::new(&installed.binary, &installed.data, OTHER_HOST).unwrap();
    let working = receipt.lock(OTHER_HOST).unwrap();
    let busy = format!("{:#}", installed.recover().err().unwrap());
    assert!(busy.contains("is busy"), "{busy}");
    assert_eq!(installed.status(OTHER_HOST), Status::Prepared);
    drop(working);
    installed.recover().unwrap();
}

/// Reinstalling by hand is the obvious way out of a refused update.
#[test]
fn staging_from_before_a_manual_installation_is_discarded_without_touching_it() {
    let installed = Installed::new();
    drop(installed.stage(OTHER_HOST));
    let replaced = installed.binary.with_file_name("reinstalled");
    fs::write(&replaced, b"reinstalled binary").unwrap();
    fs::rename(&replaced, &installed.binary).unwrap();
    installed.recover().unwrap();
    assert_eq!(fs::read(&installed.binary).unwrap(), b"reinstalled binary");
    installed.stage(THIS_HOST).rollback().unwrap();
}

/// The session that published it is gone, and the next update of this installation says so.
#[test]
fn rollback_of_an_ended_update_frees_an_installation_that_has_its_release() {
    for status in [Status::Publishing, Status::Published] {
        let installed = Installed::new();
        installed.stage(OTHER_HOST).publish().unwrap();
        installed.interrupt(status);
        installed
            .request(ParticipantRequest::Rollback {
                operation: OTHER_HOST.into(),
                prepare_unconfirmed: true,
            })
            .unwrap();
        installed.assert_holds("old");
        installed.stage(THIS_HOST).publish().unwrap();
        installed.assert_holds("new");
    }
}
