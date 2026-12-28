use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn install_flags(profile: Option<&str>, low_memory: bool) -> flags::Install {
    flags::Install {
        data_dir: None,
        destination: PathBuf::from("/tmp/yinz"),
        args: vec![],
        profile: profile.map(str::to_owned),
        low_memory,
    }
}

#[test]
fn installing_a_binary_provisions_web_assets_and_leaves_other_files_alone() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("build");
    let data = dir.path().join("data");
    let destination = dir.path().join("yinz");
    let neighbor = dir.path().join("yinz.xtask-install-tmp");
    let web = data.join("plugins/builtins/web/static/app.js");
    std::fs::write(&binary, "new").unwrap();
    std::fs::write(&destination, "old").unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(&neighbor, "keep").unwrap();

    install_files(&binary, &destination, &data).unwrap();
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "new");
    assert_ne!(
        std::fs::metadata(&destination)
            .unwrap()
            .permissions()
            .mode()
            & 0o100,
        0
    );
    assert_eq!(
        std::fs::read(&web).unwrap(),
        std::fs::read(yinz_runtime::builtin_generation::asset_dir().join("web/static/app.js"))
            .unwrap()
    );
    assert_eq!(std::fs::read_to_string(&neighbor).unwrap(), "keep");
}

#[test]
fn failed_asset_install_leaves_the_previous_binary_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("build");
    let destination = dir.path().join("yinz");
    let data = dir.path().join("data");
    std::fs::write(&binary, "new").unwrap();
    std::fs::write(&destination, "old").unwrap();
    std::fs::write(&data, "occupied").unwrap();

    assert!(install_files(&binary, &destination, &data).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(&data).unwrap(), "occupied");
}

#[test]
fn install_selects_release_low_memory_or_explicit_profile() {
    for (profile, low_memory, expected) in [
        (None, false, "release"),
        (None, true, "release-low-mem"),
        (Some("dev"), false, "dev"),
    ] {
        let flags = install_flags(profile, low_memory);
        assert_eq!(install_profile(&flags).unwrap(), expected);
    }
}

#[test]
fn install_rejects_low_memory_with_explicit_profile() {
    let flags = install_flags(Some("release"), true);
    let error = install_profile(&flags).unwrap_err().to_string();
    assert!(error.contains("--low-memory"), "{error}");
}
