//! Two sessions' contexts in one process: each resolves and writes only its own state.
//!
//! Before paths and host identity were resolved into values, the second context in a process
//! silently reused the first one's host id and never wrote its own `host-id` file, and every path
//! came from the first resolution of a process-wide static.

use super::*;
use crate::host_identity::HOST_ID_FILE;
use std::collections::BTreeSet;

/// Every file and directory under `root`, relative to it.
fn listing(root: &Path) -> BTreeSet<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.insert(path.strip_prefix(root).unwrap().to_path_buf());
            if path.is_dir() && !path.is_symlink() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap()
}

/// Do what a session does at startup with its paths: create its folders, its socket dir and its
/// log dir.
fn start(context: &RuntimeContext) {
    let paths = context.paths();
    paths.create_config_and_cache_folders();
    let socket = paths.socket_path(&"session".into()).unwrap();
    crate::shared::ensure_secure_dir(socket.parent().unwrap()).unwrap();
    crate::shared::ensure_secure_dir(paths.tmp_dir()).unwrap();
    crate::shared::ensure_secure_dir(paths.log_dir()).unwrap();
}

fn open(root: &Path, configured: Option<&HostId>) -> RuntimeContext {
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root)).unwrap();
    RuntimeContext::open(Arc::new(paths), configured)
}

#[test]
fn two_contexts_resolve_and_write_only_their_own_state() {
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let a = open(root_a.path(), None);
    let b = open(root_b.path(), None);
    start(&a);
    start(&b);

    assert_ne!(a.host_id(), b.host_id(), "each data dir mints its own id");
    for (context, root) in [(&a, root_a.path()), (&b, root_b.path())] {
        let paths = context.paths();
        assert_eq!(
            std::fs::read_to_string(paths.data_dir().join(HOST_ID_FILE)).unwrap(),
            context.host_id().as_str()
        );
        for dir in [
            paths.data_dir(),
            paths.cache_dir(),
            paths.session_info_dir(),
            paths.socket_dir(),
            paths.tmp_dir(),
            paths.log_dir(),
        ] {
            assert!(
                canonical(dir).starts_with(canonical(root)),
                "{} is outside {}",
                dir.display(),
                root.display()
            );
        }
        assert!(paths.socket_dir().ends_with("run/cv1"));
    }

    // Nothing either context wrote landed under the other's root: each root holds exactly the
    // same relative layout, and none of it names the other root.
    let listed_a = listing(root_a.path());
    let listed_b = listing(root_b.path());
    assert_eq!(listed_a, listed_b);
    for expected in ["data/host-id", "cache/cv1/session_info", "run/cv1", "tmp"] {
        assert!(
            listed_a.contains(Path::new(expected)),
            "{expected} missing: {listed_a:?}"
        );
    }
}

#[test]
fn reopening_a_data_dir_reuses_its_stored_id() {
    let root = tempfile::tempdir().unwrap();
    let first = open(root.path(), None);
    let id_file = first.paths().data_dir().join(HOST_ID_FILE);
    let stored = std::fs::read_to_string(&id_file).unwrap();
    let modified = std::fs::metadata(&id_file).unwrap().modified().unwrap();

    let reopened = open(root.path(), None);
    assert_eq!(reopened.host_id(), first.host_id());
    assert_eq!(std::fs::read_to_string(&id_file).unwrap(), stored);
    assert_eq!(
        std::fs::metadata(&id_file).unwrap().modified().unwrap(),
        modified,
        "reopening must not rewrite the id file"
    );
}

#[test]
fn configured_ids_are_used_without_writing_an_id_file() {
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let a = open(root_a.path(), Some(&HostId::new("configured-a")));
    let b = open(root_b.path(), Some(&HostId::new("configured-b")));
    assert_eq!(a.host_id().as_str(), "configured-a");
    assert_eq!(b.host_id().as_str(), "configured-b");
    assert!(!a.paths().data_dir().join(HOST_ID_FILE).exists());
    assert!(!b.paths().data_dir().join(HOST_ID_FILE).exists());
}

#[test]
fn the_captured_env_override_beats_configured_and_stored_ids() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join(HOST_ID_FILE), "stored").unwrap();

    let mut inputs = PathInputs::for_root(root.path());
    inputs.host_id_env = Some("from-env".into());
    let paths = Arc::new(RuntimePaths::resolve(&inputs).unwrap());
    let context = RuntimeContext::open(paths.clone(), Some(&HostId::new("configured")));
    assert_eq!(context.host_id().as_str(), "from-env");

    // Without the override the configured id wins over the file, and without either the file.
    let mut inputs = PathInputs::for_root(root.path());
    inputs.host_id_env = None;
    let paths = Arc::new(RuntimePaths::resolve(&inputs).unwrap());
    let configured = RuntimeContext::open(paths.clone(), Some(&HostId::new("configured")));
    assert_eq!(configured.host_id().as_str(), "configured");
    assert_eq!(
        RuntimeContext::open(paths, None).host_id().as_str(),
        "stored"
    );
}
