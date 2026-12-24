//! First-start detection: the server writes the comment-only bootstrap config and launches the
//! setup wizard only when that write created the file.
use super::*;
use std::fs;

fn assets(config_file: &Path) -> CliAssets {
    CliAssets {
        config_file_path: Some(config_file.to_path_buf()),
        ..Default::default()
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_clean_start_writes_only_the_bootstrap_and_a_restart_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir.path().join("config.kdl");
    let assets = assets(&config_file);

    assert!(
        write_first_run_config(&assets),
        "a first start launches the wizard"
    );
    assert_eq!(fs::read_to_string(&config_file).unwrap(), FIRST_RUN_CONFIG);
    // No defaults are materialized, and no optional folder is created eagerly.
    assert_eq!(entries(dir.path()), vec!["config.kdl"]);

    assert!(
        !write_first_run_config(&assets),
        "a restart is not a first start"
    );
    assert_eq!(fs::read_to_string(&config_file).unwrap(), FIRST_RUN_CONFIG);
    assert_eq!(entries(dir.path()), vec!["config.kdl"]);
}

#[test]
fn a_live_update_server_never_writes_the_bootstrap() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir.path().join("config.kdl");
    let assets = CliAssets {
        update_target: Some("replacement".into()),
        ..assets(&config_file)
    };
    assert!(!write_first_run_config(&assets));
    assert!(entries(dir.path()).is_empty());
}

#[test]
fn an_existing_config_or_missing_path_is_not_a_first_start() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir.path().join("config.kdl");
    fs::write(&config_file, "mouse_mode false\n").unwrap();
    assert!(!write_first_run_config(&assets(&config_file)));
    assert_eq!(
        fs::read_to_string(&config_file).unwrap(),
        "mouse_mode false\n"
    );
    assert_eq!(entries(dir.path()), vec!["config.kdl"]);

    assert!(!write_first_run_config(&CliAssets::default()));
}

#[cfg(unix)]
#[test]
fn a_dangling_config_symlink_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir.path().join("config.kdl");
    let target = dir.path().join("elsewhere.kdl");
    std::os::unix::fs::symlink(&target, &config_file).unwrap();
    assert!(!write_first_run_config(&assets(&config_file)));
    assert!(!target.exists());
    assert_eq!(fs::read_link(&config_file).unwrap(), target);
}

#[test]
fn concurrent_first_starts_write_one_bootstrap_and_launch_one_wizard() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir.path().join("config.kdl");
    let starts = 8;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(starts));
    let threads: Vec<_> = (0..starts)
        .map(|_| {
            let barrier = barrier.clone();
            let assets = assets(&config_file);
            std::thread::spawn(move || {
                barrier.wait();
                write_first_run_config(&assets)
            })
        })
        .collect();
    let launched = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .filter(|launched| *launched)
        .count();
    assert_eq!(launched, 1);
    assert_eq!(fs::read_to_string(&config_file).unwrap(), FIRST_RUN_CONFIG);
    assert_eq!(entries(dir.path()), vec!["config.kdl"]);
}

#[cfg(unix)]
#[test]
fn an_unwritable_config_directory_is_not_a_first_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("yinz");
    fs::create_dir(&config_dir).unwrap();
    fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o555)).unwrap();
    // Privileged users can write despite the mode bits; honor OS access checks.
    let can_write = tempfile::NamedTempFile::new_in(&config_dir).is_ok();
    let launched = write_first_run_config(&assets(&config_dir.join("config.kdl")));
    if can_write {
        assert!(launched);
    } else {
        assert!(!launched);
        assert!(entries(&config_dir).is_empty());
    }
    fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn named_bootstrap_eligibility_uses_the_checked_client_selection() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("home");
    let search = yinz_runtime::ConfigSearch::new(
        Some(dir.clone()),
        root.path().join("platform"),
        root.path().join("system"),
    );
    let (_, choice) = Config::select_named_config(None, None, &search).unwrap();
    let file = dir.join("config.kdl");
    assert_eq!(choice.main, Some(file.clone()));
    let (_, allowed) = Config::load_named_config(&choice).unwrap();
    assert!(allowed);
    fs::create_dir(&dir).unwrap();
    assert!(write_first_run_config(&assets(&file)));
    assert!(!Config::load_named_config(&choice).unwrap().1);
    let (_, next) = Config::select_named_config(None, None, &search).unwrap();
    assert!(next.required);
    fs::remove_file(&file).unwrap();
    assert!(Config::load_named_config(&next).is_err());
}

/// A start puts `config.kdl` in the user's directory. It creates the home one, and only when no
/// per-user directory exists.
#[test]
fn a_start_creates_the_home_config_directory_only_for_a_new_user() {
    for (existing, created) in [
        (&[][..], Some("home")),
        (&["system"], Some("home")),
        (&["platform"], None),
        (&["platform", "system"], None),
        (&["home", "platform"], None),
    ] {
        let root = tempfile::tempdir().unwrap();
        let search = yinz_runtime::ConfigSearch::new(
            Some(root.path().join("home")),
            root.path().join("platform"),
            root.path().join("system"),
        );
        for directory in existing {
            fs::create_dir(root.path().join(directory)).unwrap();
        }
        let file = Config::config_file_path(None, None, &search).unwrap();
        let client = assets(&file);

        create_first_run_config_dir(&client, &search);
        let mut expected: Vec<_> = existing.iter().copied().chain(created).collect();
        expected.sort_unstable();
        assert_eq!(entries(root.path()), expected, "{existing:?}");

        // Nobody has a config.kdl yet, so this is a first start wherever it is written.
        assert!(write_first_run_config(&client), "{existing:?}");
        create_first_run_config_dir(&client, &search);
        assert!(!write_first_run_config(&client), "{existing:?}");
        assert_eq!(Config::config_file_path(None, None, &search), Some(file));
    }
}

#[test]
fn a_start_does_not_create_an_explicit_or_an_updated_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let search = yinz_runtime::ConfigSearch::new(
        Some(home.clone()),
        root.path().join("platform"),
        root.path().join("system"),
    );
    let file = home.join("config.kdl");
    for client in [
        CliAssets {
            config_dir: Some(home.clone()),
            ..assets(&file)
        },
        CliAssets {
            update_target: Some("replacement".into()),
            ..assets(&file)
        },
        assets(&root.path().join("elsewhere/config.kdl")),
        CliAssets::default(),
    ] {
        create_first_run_config_dir(&client, &search);
        assert!(entries(root.path()).is_empty());
    }
}
