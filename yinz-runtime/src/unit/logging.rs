use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::Barrier;

#[test]
fn logged_errors_identify_the_call_site_even_through_non_fatal() {
    use crate::paths::PathInputs;

    if yinz_test_support::reexec_test() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(dir.path())).unwrap();
    configure_logger(&paths).unwrap();

    let direct = line!() + 1;
    Err::<(), _>(anyhow!("outer failure")).to_log().unwrap_err();
    let indirect = line!() + 1;
    Err::<(), _>(anyhow!("nested failure")).non_fatal();
    log::logger().flush();

    let records = fs::read_to_string(paths.log_file()).unwrap();
    for line in [direct, indirect] {
        assert!(
            records.contains(&format!("{}:{line}", file!())),
            "{records}"
        );
    }
    assert!(records.contains("outer failure") && records.contains("nested failure"));
}

#[test]
fn concurrent_log_creation_preserves_records_and_private_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("logs");
    let file = directory.join("yinz-42.log");
    let ready = Barrier::new(8);
    std::thread::scope(|scope| {
        for id in 0..8 {
            let (ready, dir) = (&ready, &directory);
            scope.spawn(move || {
                ready.wait();
                atomic_create_dir(dir).unwrap();
                debug_to_file(dir, &[id], 42).unwrap();
            });
        }
    });
    assert_eq!(
        directory.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    atomic_create_file(&file).unwrap();
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let mut data = fs::read(file).unwrap();
    data.sort_unstable();
    assert_eq!(data, (0..8).collect::<Vec<_>>());
}

#[test]
fn log_creation_refuses_symlinks_without_editing_their_targets() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("original");
    let link = dir.path().join("yinz-42.log");
    fs::write(&target, "keep").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&target, &link).unwrap();
    assert!(atomic_create_file(&link).is_err());
    assert!(debug_to_file(dir.path(), b"extra", 42).is_err());
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(fs::read(target).unwrap(), b"keep");
}

#[test]
fn a_full_log_rotates_and_resumes_with_private_permissions() {
    use crate::paths::PathInputs;
    use nix::sys::stat::{umask, Mode};

    // xtask runs tests with a private umask, unlike a typical interactive shell.
    if yinz_test_support::reexec_test() {
        return;
    }
    umask(Mode::from_bits_truncate(0o022));

    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(dir.path())).unwrap();
    atomic_create_dir(paths.log_dir()).unwrap();
    for name in ["yinz.log", "pty-broker-v9.log"] {
        let log = paths.log_dir().join(name);
        let archive = paths.log_dir().join(format!("{name}.old.0"));
        check_rotation(&log, &archive);
    }
}

fn check_rotation(log: &Path, archive: &Path) {
    use log4rs::append::Append;

    // Pre-fill the log before building the appender so it also has to
    // account for the previous process's writes.
    open_log_file(log).unwrap().set_len(LOG_MAX_BYTES).unwrap();
    let appender = rotating_log(log).unwrap();
    appender
        .append(&log::Record::builder().args(format_args!("rotate")).build())
        .unwrap();
    appender
        .append(
            &log::Record::builder()
                .args(format_args!("after rotation"))
                .build(),
        )
        .unwrap();

    assert!(archive.metadata().unwrap().len() >= LOG_MAX_BYTES);
    assert!(log.metadata().unwrap().len() < LOG_MAX_BYTES);
    assert!(fs::read_to_string(log).unwrap().contains("after rotation"));
    for path in [log, archive] {
        assert_eq!(
            path.metadata().unwrap().permissions().mode() & 0o777,
            0o600,
            "{path:?}"
        );
    }
}
