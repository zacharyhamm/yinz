use super::execution::timeout_duration;
use super::sessions::delete_dead_session;
use std::time::Duration;
use yinz_types::internal_ids::SessionName;

#[test]
fn dead_session_deletion_rejects_paths() {
    for invalid in ["", ".", "..", "../outside", "/tmp/outside"] {
        assert!(
            delete_dead_session(&crate::test_env::test_paths(), &SessionName::new(invalid))
                .is_err(),
            "{invalid:?}"
        );
    }
}

#[test]
fn plugin_session_operations_reject_the_same_invalid_names() {
    use super::sessions::{kill_sessions, kill_sessions_and_reply, rename_session, session_run};
    let mut env = crate::test_env::test_env();
    for invalid in [" ", "..", "other/name", "bad\0name", "pty-broker-v8.sock"] {
        let name = SessionName::new(invalid);
        let expected = yinz_session::sessions::validate_session_name(invalid).unwrap_err();
        let errors = [
            rename_session(&env, name.clone()).unwrap_err(),
            session_run(&env, name.clone()).unwrap_err(),
            kill_sessions(&env, vec![name.clone()]).unwrap_err(),
            kill_sessions_and_reply(&mut env, vec![(name, None)]).unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error.root_cause().to_string(), expected);
        }
    }
}

#[test]
fn invalid_session_batches_do_not_contact_an_earlier_valid_peer() {
    use super::sessions::{kill_sessions, kill_sessions_and_reply};
    use std::os::unix::net::UnixListener;
    use yinz_runtime::{PathInputs, RuntimePaths};

    let root = tempfile::tempdir_in("/tmp").unwrap();
    let mut env = crate::test_env::test_env();
    env.paths = RuntimePaths::resolve(&PathInputs::for_root(root.path()))
        .unwrap()
        .into();
    std::fs::create_dir_all(env.paths.socket_dir()).unwrap();
    let peer = UnixListener::bind(env.paths.socket_dir().join("first")).unwrap();
    peer.set_nonblocking(true).unwrap();
    let names = vec![SessionName::new("first"), SessionName::new("bad/name")];
    assert!(kill_sessions(&env, names.clone()).is_err());
    let requests = names.into_iter().map(|name| (name, None)).collect();
    assert!(kill_sessions_and_reply(&mut env, requests).is_err());
    assert_eq!(
        peer.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn invalid_plugin_timeouts_are_rejected() {
    for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
        assert!(
            timeout_duration(yinz_types::units::FractionalSeconds::new(invalid)).is_err(),
            "{invalid}"
        );
    }
    assert_eq!(
        timeout_duration(yinz_types::units::FractionalSeconds::new(0.5)).unwrap(),
        Duration::from_millis(500)
    );
}
