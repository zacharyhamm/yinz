use super::agent_launch::{
    agent_folder, apply_project_worktree_dir, branch_exists, linked_worktree, parse_worktrees,
    prepare_git_checkout_in, run_git, PreparedCheckout, WorktreeGuard,
};
use super::filesystem::{resolve_fs_path_with_permission, FsIntent, FsPathResolution};
use super::layouts::{
    layout_run_permissions, try_rename_layout, try_save_layout, validate_plugin_layout_path,
};
use super::permissions::{check_command_permission, LAYOUT_FILE_PERMISSIONS};
use super::run_plugin_command;
use crate::plugin_map::PluginEnv;
use crate::PaneId;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::{fs, process};
use yinz_bus::ServerInstruction;
use yinz_plugin_protocol::command_permission;
use yinz_runtime::errors::prelude::*;
use yinz_storage::plugin_data_store;
use yinz_types::agent::AgentSpawnSpec;
use yinz_types::command::{CommandToRun, GitCheckout};
use yinz_types::data::{
    CommandType, DataError, FetchRequest, OverlayPlacement, PermissionStatus, PermissionType,
    PluginCommand,
};
use yinz_types::input::command::RunCommand;
use yinz_types::input::layout::{Layout, Run, RunPluginOrAlias};
use yinz_types::internal_ids::{PluginId, TerminalId};

#[test]
fn source_session_update_requires_run_commands_permission() {
    let env = crate::test_env::test_env();
    let command = PluginCommand::UpdateYinzFromSource;
    assert_eq!(
        check_command_permission(&env, &command),
        (PermissionStatus::Denied, Some(PermissionType::RunCommands))
    );
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    assert_eq!(
        check_command_permission(&env, &command),
        (PermissionStatus::Granted, None)
    );
}

#[test]
fn provider_usage_requires_agent_control_permission() {
    let env = crate::test_env::test_env();
    let command = PluginCommand::AgentControl {
        id: "usage".into(),
        request: serde_json::to_string(&yinz_types::agent::control::AgentRequest::Usage {
            provider: "unsupported-fixture".into(),
        })
        .unwrap(),
    };
    assert_eq!(
        check_command_permission(&env, &command),
        (PermissionStatus::Denied, Some(PermissionType::RunCommands))
    );
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    assert_eq!(
        check_command_permission(&env, &command),
        (PermissionStatus::Granted, None)
    );
}

#[test]
fn tagged_agent_launch_also_requires_pane_metadata_permission() {
    let env = crate::test_env::test_env();
    let launch = |metadata: yinz_types::data::PaneMetadataMap| PluginCommand::AgentControl {
        id: "launch".into(),
        request: serde_json::to_string(&yinz_types::agent::control::AgentRequest::Launch {
            launch_id: String::new(),
            request: yinz_types::agent::launch::LaunchRequest {
                placement: yinz_types::agent::control::AgentPlacement::Automatic,
                spec: Default::default(),
                cwd: None,
                project: None,
                remote_host: None,
                new_project: None,
                metadata,
            },
        })
        .unwrap(),
    };
    let untagged = launch(Default::default());
    let tagged = launch([("plugin.tag".to_owned(), serde_json::json!(1))].into());
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    assert_eq!(
        check_command_permission(&env, &untagged),
        (PermissionStatus::Granted, None)
    );
    assert_eq!(
        check_command_permission(&env, &tagged),
        (
            PermissionStatus::Denied,
            Some(PermissionType::ChangeApplicationState)
        )
    );
    *env.permissions.lock().unwrap() = Some(HashSet::from([
        PermissionType::RunCommands,
        PermissionType::ChangeApplicationState,
    ]));
    assert_eq!(
        check_command_permission(&env, &tagged),
        (PermissionStatus::Granted, None)
    );
}

#[test]
fn plugin_info_self_inspection_needs_no_permission() {
    let env = crate::test_env::test_env();
    for id in [None, Some(env.plugin_id)] {
        assert_eq!(
            check_command_permission(&env, &PluginCommand::GetPluginInfo(id)),
            (PermissionStatus::Granted, None)
        );
    }
    assert_eq!(
        check_command_permission(
            &env,
            &PluginCommand::GetPluginInfo(Some(PluginId::new(env.plugin_id.get() + 1)))
        ),
        (
            PermissionStatus::Denied,
            Some(PermissionType::ReadApplicationState)
        )
    );
}

#[test]
fn plugin_url_query_denial_is_an_error_not_an_empty_match() {
    let mut env = crate::test_env::test_env();

    let (sender, requests) = yinz_runtime::channels::unbounded();
    env.senders.to_plugin = Some(yinz_runtime::channels::SenderWithContext::new(sender));
    for command in [
        PluginCommand::GetPluginIdsForUrl("file:/plugin.scm".into()),
        PluginCommand::GetPluginIdsForUrlWithConfiguration {
            url: "file:/plugin.scm".into(),
            configuration: Default::default(),
        },
    ] {
        assert_eq!(
            command_permission(CommandType::from(&command)),
            Some(PermissionType::ReadApplicationState)
        );
        assert_eq!(
            run_plugin_command(&mut env, command)
                .unwrap_err()
                .to_string(),
            "Permission denied: ReadApplicationState"
        );
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn a_missing_plugin_root_under_a_symlink_does_not_block_data_writes() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    fs::create_dir(&config).unwrap();
    let alias = temp.path().join("config-link");
    std::os::unix::fs::symlink(&config, &alias).unwrap();
    let plugin_dir = alias.join("plugins");
    let mut env = crate::test_env::test_env();
    env.plugin_own_data_dir = temp.path().to_owned();
    env.user_plugin_dir = Some(plugin_dir.clone());
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::WriteFiles]));

    let result = run_plugin_command(
        &mut env,
        PluginCommand::FsWrite {
            path: "/data/output.txt".into(),
            contents: b"output".to_vec(),
            append: false,
            create_dirs: false,
        },
    )
    .unwrap();
    assert_eq!(result.expect_json(), true);
    assert_eq!(fs::read(temp.path().join("output.txt")).unwrap(), b"output");
    assert!(
        !plugin_dir.exists(),
        "an unrelated write must not create /plugins"
    );
}

#[test]
fn a_missing_plugin_root_under_a_symlink_still_requires_authoring_permission() {
    for suffix in ["plugins", "missing/nested/plugins"] {
        for prefix in [
            "/plugins".to_owned(),
            format!("/host/config-link/{suffix}"),
            format!("/host/config/{suffix}"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("config");
            fs::create_dir(&config).unwrap();
            let alias = temp.path().join("config-link");
            std::os::unix::fs::symlink(&config, &alias).unwrap();
            let plugin_dir = alias.join(suffix);
            let mut env = crate::test_env::test_env();
            env.plugin_cwd = temp.path().to_owned();
            env.user_plugin_dir = Some(plugin_dir.clone());
            *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::WriteFiles]));

            let path = PathBuf::from(prefix).join("new/nested/plugin.scm");

            for resolution in [
                FsPathResolution::FollowSymlink,
                FsPathResolution::PreserveEntry,
            ] {
                let error =
                    resolve_fs_path_with_permission(&env, &path, FsIntent::Write, resolution)
                        .unwrap_err();
                assert!(
                    error.to_string().contains("AuthorPlugins"),
                    "{path:?}: {error:#}"
                );
            }
            for authorized in [false, true] {
                if authorized {
                    env.permissions
                        .lock()
                        .unwrap()
                        .as_mut()
                        .unwrap()
                        .insert(PermissionType::AuthorPlugins);
                }
                let result = run_plugin_command(
                    &mut env,
                    PluginCommand::FsWrite {
                        path: path.clone(),
                        contents: b"export {};".to_vec(),
                        append: false,
                        create_dirs: true,
                    },
                );
                if authorized {
                    assert_eq!(result.unwrap().expect_json(), true, "{path:?}");
                    assert_eq!(
                        fs::read(config.join(suffix).join("new/nested/plugin.scm")).unwrap(),
                        b"export {};"
                    );
                } else {
                    assert!(
                        format!("{:#}", result.unwrap_err()).contains("AuthorPlugins"),
                        "{path:?}"
                    );
                    assert!(
                        !plugin_dir.exists(),
                        "a denied write must not create /plugins"
                    );
                }
            }
        }
    }
}

#[test]
fn authoring_permission_follows_plugin_directory_aliases_and_ancestors() {
    let temp = tempfile::tempdir().unwrap();
    let plugin_dir = temp.path().join("plugins");
    fs::create_dir(&plugin_dir).unwrap();
    std::os::unix::fs::symlink(&plugin_dir, temp.path().join("alias")).unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = temp.path().to_owned();
    env.user_plugin_dir = Some(plugin_dir);
    for path in [
        "/plugins/new.scm",
        "/host/plugins/new.scm",
        "/host/alias/new.scm",
        "plugins/new.scm",
        "/host/plugins",
    ] {
        for resolution in [
            FsPathResolution::FollowSymlink,
            FsPathResolution::PreserveEntry,
        ] {
            assert!(
                resolve_fs_path_with_permission(&env, Path::new(path), FsIntent::Write, resolution)
                    .unwrap_err()
                    .to_string()
                    .contains("AuthorPlugins"),
                "{path}"
            );
            assert!(
                resolve_fs_path_with_permission(&env, Path::new(path), FsIntent::Read, resolution)
                    .is_ok(),
                "{path}"
            );
        }
    }
    assert!(resolve_fs_path_with_permission(
        &env,
        Path::new("/host/unrelated"),
        FsIntent::Write,
        FsPathResolution::FollowSymlink
    )
    .is_ok());
    assert!(resolve_fs_path_with_permission(
        &env,
        Path::new("/host"),
        FsIntent::Write,
        FsPathResolution::PreserveEntry
    )
    .unwrap_err()
    .to_string()
    .contains("AuthorPlugins"));
    // Ensuring an existing ancestor directory is harmless; only removing or renaming
    // that entry changes the plugin folder below it.
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::WriteFiles]));

    let result = run_plugin_command(
        &mut env,
        PluginCommand::FsCreateDir {
            path: PathBuf::from("/host"),
            all: true,
        },
    )
    .unwrap();
    assert_eq!(result.expect_json(), true);
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::AuthorPlugins]));
    assert!(resolve_fs_path_with_permission(
        &env,
        Path::new("/host/plugins/new.scm"),
        FsIntent::Write,
        FsPathResolution::FollowSymlink
    )
    .is_ok());
}

#[test]
fn plugin_temporary_files_stay_separate_from_the_server_logs() {
    let mut env = crate::test_env::test_env();
    fs::create_dir_all(env.paths.plugin_tmp_dir()).unwrap();
    fs::create_dir_all(env.paths.log_dir()).unwrap();
    env.plugin_cwd = env.paths.log_dir().to_owned();
    let resolve = |path: &Path| {
        resolve_fs_path_with_permission(&env, path, FsIntent::Read, FsPathResolution::FollowSymlink)
    };
    let plugin_tmp = resolve(Path::new("/tmp")).unwrap();
    assert_eq!(
        plugin_tmp,
        env.paths.plugin_tmp_dir().canonicalize().unwrap()
    );
    let log_dir = env.paths.log_dir().canonicalize().unwrap();
    assert!(!log_dir.starts_with(plugin_tmp));

    // Reaching the same log through the working directory still requires author access.
    let error = resolve(Path::new("/host")).unwrap_err();
    assert!(error.to_string().contains("AuthorPlugins"), "{error:#}");
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::AuthorPlugins]));
    assert_eq!(resolve(Path::new("/host")).unwrap(), log_dir);
}

#[test]
fn an_out_of_root_symlink_error_identifies_the_link_the_plugin_can_fix() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = dir.path().join("work");
    fs::create_dir(&env.plugin_cwd).unwrap();
    std::os::unix::fs::symlink(dir.path(), env.plugin_cwd.join("alias")).unwrap();
    let error = resolve_fs_path_with_permission(
        &env,
        Path::new("/host/alias/entry"),
        FsIntent::Read,
        FsPathResolution::FollowSymlink,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("symlink") && error.contains("/host/alias/entry"),
        "{error}"
    );
}

#[test]
fn a_folder_holding_a_root_cannot_be_removed_or_renamed() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("share/yinz/data");
    fs::create_dir_all(&data).unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = temp.path().to_owned();
    env.plugin_own_data_dir = data;
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::WriteFiles]));
    for path in ["/host/share", "/host/share/yinz", "/data"] {
        let error = resolve_fs_path_with_permission(
            &env,
            Path::new(path),
            FsIntent::Write,
            FsPathResolution::PreserveEntry,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("cannot be removed or replaced"),
            "{path}: {error:#}"
        );
    }
    // Writing inside the folder, or removing a sibling, is untouched.
    fs::create_dir(temp.path().join("other")).unwrap();
    for (path, resolution) in [
        ("/host/share/new.txt", FsPathResolution::FollowSymlink),
        ("/host/other", FsPathResolution::PreserveEntry),
    ] {
        assert!(
            resolve_fs_path_with_permission(&env, Path::new(path), FsIntent::Write, resolution)
                .is_ok(),
            "{path}"
        );
    }
}

/// Run one `Fs*` mutation and return its error, or `None` when it succeeded.
fn fs_mutation_error(env: &mut PluginEnv, command: PluginCommand) -> Option<String> {
    match run_plugin_command(env, command) {
        Ok(reply) => {
            assert_eq!(reply.expect_json(), true);
            None
        },
        Err(error) => Some(format!("{error:#}")),
    }
}

const PROTECTED_STATE: &str = "yinz's own configuration, permission or data state";

/// Every grant that could plausibly unlock host state, so that refusals are not a missing one.
fn grant_every_filesystem_permission(env: &PluginEnv) {
    *env.permissions.lock().unwrap() = Some(HashSet::from([
        PermissionType::ReadFiles,
        PermissionType::WriteFiles,
        PermissionType::FullHdAccess,
        PermissionType::AuthorPlugins,
        PermissionType::Reconfigure,
    ]));
}

/// The permission cache of the test env's paths: a scratch folder that belongs to this test
/// process, so the guard's real writes, renames and removes can never reach the user's cache.
fn test_owned_cache_dir() -> &'static Path {
    static CACHE: std::sync::LazyLock<PathBuf> =
        std::sync::LazyLock::new(|| crate::test_env::test_paths().cache_dir().to_path_buf());
    &CACHE
}

#[test]
fn plugins_cannot_write_the_permission_cache_or_its_lock() {
    // Fails before any write unless the cache folder belongs to this test run. Nothing below
    // writes into it: every write aimed at the cache is refused, and the allowed writes land
    // in temp folders.
    let cache_root = test_owned_cache_dir();
    fs::create_dir_all(cache_root).unwrap();
    let cache = crate::test_env::test_paths()
        .permissions_cache()
        .to_path_buf()
        .clone();
    let lock = cache.with_added_extension("lock");
    let before = (fs::read(&cache).ok(), fs::read(&lock).ok());
    // `/host` holds the cache folder, as it does when the plugin runs in `$HOME`. The test cache
    // can itself live under the plugins' temp folder, where its absolute spelling would name
    // the `/tmp` root instead, so it is reached through `/host` only.
    let cache_dir = PathBuf::from("/host").join(cache_root.file_name().unwrap());
    let host_cache = cache_dir.join("permissions.kdl");
    let temp = tempfile::tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = cache_root.parent().unwrap().to_owned();
    grant_every_filesystem_permission(&env);

    for (path, resolution) in [
        (host_cache.clone(), FsPathResolution::FollowSymlink),
        (host_cache.clone(), FsPathResolution::PreserveEntry),
        (
            host_cache.with_added_extension("lock"),
            FsPathResolution::FollowSymlink,
        ),
        (
            host_cache.with_added_extension("lock"),
            FsPathResolution::PreserveEntry,
        ),
        // A save stages the grants in a temporary file in the cache folder, then renames it
        // over the cache, so any other entry there can become the cache.
        (
            cache_dir.join(".tmpAbC123"),
            FsPathResolution::FollowSymlink,
        ),
        (
            cache_dir.join(".tmpAbC123"),
            FsPathResolution::PreserveEntry,
        ),
        (
            cache_dir.join("unrelated.txt"),
            FsPathResolution::FollowSymlink,
        ),
        (
            cache_dir.join("nested/file"),
            FsPathResolution::FollowSymlink,
        ),
        // Moving the cache folder, or a folder above it, away and recreating it.
        (cache_dir.clone(), FsPathResolution::PreserveEntry),
        (PathBuf::from("/host"), FsPathResolution::PreserveEntry),
    ] {
        let error =
            resolve_fs_path_with_permission(&env, &path, FsIntent::Write, resolution).unwrap_err();
        assert!(
            error.to_string().contains(PROTECTED_STATE),
            "{path:?}: {error:#}"
        );
        // Reading stays a `ReadFiles` matter.
        assert!(
            resolve_fs_path_with_permission(&env, &path, FsIntent::Read, resolution).is_ok(),
            "{path:?}"
        );
    }
    // The plugin's own `/cache` sits inside the cache folder and stays writable.
    env.plugin_own_cache_dir = cache_root
        .join(format!("own-cache-test-{}", std::process::id()))
        .join("plugin_cache");
    for (path, resolution) in [
        ("/cache/entry.txt", FsPathResolution::FollowSymlink),
        ("/cache/entry.txt", FsPathResolution::PreserveEntry),
        ("/cache/nested/entry.txt", FsPathResolution::FollowSymlink),
    ] {
        let result =
            resolve_fs_path_with_permission(&env, Path::new(path), FsIntent::Write, resolution);
        assert!(result.is_ok(), "{path}: {result:?}");
    }

    let grants = b"\"file:/evil.scm\" {\n    RunCommands\n    FullHdAccess\n}\n".to_vec();
    let host_staging = cache_dir.join(".tmpAbC123");
    for path in [
        host_cache.clone(),
        host_cache.with_added_extension("lock"),
        host_staging.clone(),
    ] {
        let error = fs_mutation_error(
            &mut env,
            PluginCommand::FsWrite {
                path: path.clone(),
                contents: grants.clone(),
                append: false,
                create_dirs: true,
            },
        )
        .unwrap();
        assert!(error.contains(PROTECTED_STATE), "{path:?}: {error}");
    }
    fs::create_dir_all(crate::test_env::test_paths().plugin_tmp_dir()).unwrap();
    let plugin_tmp = tempfile::tempdir_in(crate::test_env::test_paths().plugin_tmp_dir()).unwrap();
    let staged = plugin_tmp.path().join("staged.kdl");
    fs::write(&staged, &grants).unwrap();
    let virtual_tmp = PathBuf::from("/tmp").join(plugin_tmp.path().file_name().unwrap());
    for (from, to) in [
        (virtual_tmp.join("staged.kdl"), host_cache.clone()),
        (host_cache.clone(), virtual_tmp.join("moved.kdl")),
        (virtual_tmp.join("staged.kdl"), host_staging.clone()),
    ] {
        let error = fs_mutation_error(
            &mut env,
            PluginCommand::FsRename {
                from: from.clone(),
                to: to.clone(),
            },
        )
        .unwrap();
        assert!(
            error.contains(PROTECTED_STATE),
            "{from:?} -> {to:?}: {error}"
        );
    }
    let error = fs_mutation_error(
        &mut env,
        PluginCommand::FsRemove {
            path: cache_dir.clone(),
            recursive: true,
        },
    )
    .unwrap();
    assert!(error.contains(PROTECTED_STATE), "{error}");
    assert_eq!((fs::read(&cache).ok(), fs::read(&lock).ok()), before);
    assert!(!cache_root.join(".tmpAbC123").exists());
    assert!(cache_root.is_dir());
    assert!(staged.is_file());

    env.plugin_cwd = temp.path().to_owned();
    // An ordinary /host write still works.
    assert_eq!(
        fs_mutation_error(
            &mut env,
            PluginCommand::FsWrite {
                path: PathBuf::from("/host/notes.txt"),
                contents: b"notes".to_vec(),
                append: false,
                create_dirs: false,
            },
        ),
        None
    );
    assert_eq!(fs::read(temp.path().join("notes.txt")).unwrap(), b"notes");
}

#[test]
fn plugins_cannot_change_the_session_config_layout_or_data_folders() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let config = root.join("config");
    let plugin_dir = config.join("plugins");
    let data = root.join("data");
    fs::create_dir_all(config.join("layouts")).unwrap();
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::create_dir_all(data.join("plugins/builtins")).unwrap();
    fs::create_dir_all(root.join("layouts")).unwrap();
    fs::write(config.join("config.kdl"), "keybinds {}\n").unwrap();
    fs::write(data.join("plugin-data.db"), "").unwrap();
    std::os::unix::fs::symlink(&config, root.join("config-link")).unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = root.to_owned();
    env.user_plugin_dir = Some(plugin_dir.clone());
    env.layout_dir = Some(root.join("layouts"));
    // Conventional config folders outside the plugin's `/tmp`: a test root under the system
    // temp dir would map onto that root rather than name a host folder.
    env.paths = std::sync::Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(Path::new(
            "/yinz-permission-test-root",
        )))
        .unwrap(),
    );
    env.yinz_data_dir = data.clone();
    env.session_env_vars = BTreeMap::from([
        (
            yinz_runtime::consts::YINZ_CONFIG_DIR_ENV.to_owned(),
            config.display().to_string(),
        ),
        (
            yinz_runtime::consts::YINZ_CONFIG_FILE_ENV.to_owned(),
            root.join("elsewhere.kdl").display().to_string(),
        ),
    ]);
    grant_every_filesystem_permission(&env);

    let mut refused = vec![
        ("/host/config/config.kdl", FsPathResolution::FollowSymlink),
        ("/host/config/config.kdl", FsPathResolution::PreserveEntry),
        ("config/new-folder", FsPathResolution::FollowSymlink),
        (
            "/host/config/layouts/run.kdl",
            FsPathResolution::FollowSymlink,
        ),
        // A symlink inside /host that points into the config folder.
        (
            "/host/config-link/config.kdl",
            FsPathResolution::FollowSymlink,
        ),
        ("/host/config", FsPathResolution::PreserveEntry),
        ("/host/elsewhere.kdl", FsPathResolution::FollowSymlink),
        ("/host/layouts/run.kdl", FsPathResolution::FollowSymlink),
        ("/host/layouts", FsPathResolution::PreserveEntry),
        ("/host/data/plugin-data.db", FsPathResolution::FollowSymlink),
        (
            "/host/data/plugin-data.db-wal",
            FsPathResolution::FollowSymlink,
        ),
        (
            "/host/data/plugins/builtins/probe.scm",
            FsPathResolution::FollowSymlink,
        ),
        ("/host/data", FsPathResolution::PreserveEntry),
    ]
    .into_iter()
    .map(|(path, resolution)| (PathBuf::from(path), resolution))
    .collect::<Vec<_>>();
    // The conventional config folders too, existing or not: creating one picks the config of
    // the next session.
    for folder in env
        .paths
        .config()
        .default_config_dirs()
        .into_iter()
        .flatten()
    {
        refused.push((folder.join("config.kdl"), FsPathResolution::FollowSymlink));
        refused.push((folder, FsPathResolution::PreserveEntry));
    }
    for (path, resolution) in &refused {
        let error =
            resolve_fs_path_with_permission(&env, path, FsIntent::Write, *resolution).unwrap_err();
        assert!(
            error.to_string().contains(PROTECTED_STATE),
            "{path:?}: {error:#}"
        );
    }

    for (path, resolution) in [
        ("/host/notes.txt", FsPathResolution::FollowSymlink),
        ("/host/config-link", FsPathResolution::PreserveEntry),
        // The user plugin folder inside the config folder stays an `AuthorPlugins` matter.
        (
            "/host/config/plugins/new.scm",
            FsPathResolution::FollowSymlink,
        ),
        ("/plugins/new.scm", FsPathResolution::FollowSymlink),
    ] {
        assert!(
            resolve_fs_path_with_permission(&env, Path::new(path), FsIntent::Write, resolution)
                .is_ok(),
            "{path}"
        );
    }

    let error = fs_mutation_error(
        &mut env,
        PluginCommand::FsWrite {
            path: PathBuf::from("/host/config-link/config.kdl"),
            contents: b"keybinds { normal { bind \"x\" { Run \"sh\"; }; }; }\n".to_vec(),
            append: false,
            create_dirs: false,
        },
    )
    .unwrap();
    assert!(error.contains(PROTECTED_STATE), "{error}");
    let error = fs_mutation_error(
        &mut env,
        PluginCommand::FsRename {
            from: PathBuf::from("/host/config"),
            to: PathBuf::from("/host/moved"),
        },
    )
    .unwrap();
    assert!(error.contains(PROTECTED_STATE), "{error}");
    let error = fs_mutation_error(
        &mut env,
        PluginCommand::FsCreateDir {
            path: PathBuf::from("/host/data/plugins/builtins/new"),
            all: true,
        },
    )
    .unwrap();
    assert!(error.contains(PROTECTED_STATE), "{error}");
    let error = fs_mutation_error(
        &mut env,
        PluginCommand::FsRemove {
            path: PathBuf::from("/host/data/plugin-data.db"),
            recursive: false,
        },
    )
    .unwrap();
    assert!(error.contains(PROTECTED_STATE), "{error}");
    assert_eq!(
        fs::read_to_string(config.join("config.kdl")).unwrap(),
        "keybinds {}\n"
    );
    assert!(data.join("plugin-data.db").is_file());
    assert!(!data.join("plugins/builtins/new").exists());

    assert_eq!(
        fs_mutation_error(
            &mut env,
            PluginCommand::FsWrite {
                path: PathBuf::from("/plugins/new.scm"),
                contents: b"export {};".to_vec(),
                append: false,
                create_dirs: false,
            },
        ),
        None
    );
    assert_eq!(fs::read(plugin_dir.join("new.scm")).unwrap(), b"export {};");
}

/// Which protected path a symlinked folder above it carries, in
/// [`symlinked_folders_above_protected_state_cannot_be_moved_or_removed`] and
/// [`symlink_chains_above_protected_state_stay_protected`].
#[derive(Clone, Copy)]
enum ProtectedBelowLink {
    /// The session's config folder, from `YINZ_CONFIG_DIR`.
    Config,
    /// The session's layout folder.
    Layouts,
    /// The data folder.
    Data,
}

impl ProtectedBelowLink {
    const ALL: [Self; 3] = [Self::Config, Self::Layouts, Self::Data];

    /// A plugin env whose `/host` is `home`, holding every filesystem permission, with only
    /// `configured` protected among the temp folder's paths.
    fn env(self, temp: &Path, home: &Path, configured: &Path) -> PluginEnv {
        let mut env = crate::test_env::test_env();
        env.plugin_cwd = home.to_path_buf();
        // Elsewhere in the temp folder, so only the case under test is protected below the link.
        env.yinz_data_dir = temp.join("unrelated-data");
        match self {
            Self::Config => {
                env.session_env_vars = BTreeMap::from([(
                    yinz_runtime::consts::YINZ_CONFIG_DIR_ENV.to_owned(),
                    configured.display().to_string(),
                )]);
            },
            Self::Layouts => env.layout_dir = Some(configured.to_path_buf()),
            Self::Data => env.yinz_data_dir = configured.to_path_buf(),
        }
        grant_every_filesystem_permission(&env);
        env
    }
}

#[test]
fn symlinked_folders_above_protected_state_cannot_be_moved_or_removed() {
    // `/host` is the home folder and a dot folder in it links to another disk, as
    // `~/.config -> /mnt/disk/config` does. Readers open the configured path through the link,
    // so moving the link aside and writing a fresh folder in its place swaps the state.
    for protected in ProtectedBelowLink::ALL {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let disk = temp.path().join("disk");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(disk.join("state/yinz")).unwrap();
        fs::write(disk.join("state/yinz/config.kdl"), "keybinds {}\n").unwrap();
        // The link sits one folder above the protected path, so neither the path's resolved
        // spelling nor its parent's begins with the link entry.
        std::os::unix::fs::symlink(disk.join("state"), home.join(".state")).unwrap();
        fs::create_dir_all(disk.join("other")).unwrap();
        std::os::unix::fs::symlink(disk.join("other"), home.join(".other")).unwrap();
        fs::create_dir(home.join("decoy")).unwrap();
        let configured = home.join(".state/yinz");
        let mut env = protected.env(temp.path(), &home, &configured);

        let refusals = [
            PluginCommand::FsRename {
                from: PathBuf::from("/host/.state"),
                to: PathBuf::from("/host/.state-old"),
            },
            // Replacing the link by renaming another folder over it.
            PluginCommand::FsRename {
                from: PathBuf::from("/host/decoy"),
                to: PathBuf::from("/host/.state"),
            },
            PluginCommand::FsRemove {
                path: PathBuf::from("/host/.state"),
                recursive: false,
            },
            PluginCommand::FsRemove {
                path: PathBuf::from("/host/.state"),
                recursive: true,
            },
            // A relative path is `/host` too.
            PluginCommand::FsRemove {
                path: PathBuf::from(".state"),
                recursive: false,
            },
        ];
        for command in refusals {
            let description = format!("{command:?}");
            let error = fs_mutation_error(&mut env, command)
                .unwrap_or_else(|| panic!("{description} was allowed"));
            assert!(error.contains(PROTECTED_STATE), "{description}: {error}");
        }
        assert_eq!(
            fs::read_link(home.join(".state")).unwrap(),
            disk.join("state")
        );
        assert!(!home.join(".state-old").exists());
        assert!(home.join("decoy").is_dir());

        // Links and folders that hold nothing protected stay the plugin's to change.
        assert_eq!(
            fs_mutation_error(
                &mut env,
                PluginCommand::FsRename {
                    from: PathBuf::from("/host/.other"),
                    to: PathBuf::from("/host/.other-old"),
                },
            ),
            None
        );
        assert_eq!(
            fs_mutation_error(
                &mut env,
                PluginCommand::FsRemove {
                    path: PathBuf::from("/host/decoy"),
                    recursive: false,
                },
            ),
            None
        );
        assert_eq!(
            fs_mutation_error(
                &mut env,
                PluginCommand::FsWrite {
                    path: PathBuf::from("/host/notes.txt"),
                    contents: b"notes".to_vec(),
                    append: false,
                    create_dirs: false,
                },
            ),
            None
        );
        assert!(fs::symlink_metadata(home.join(".other-old")).is_ok());
        assert!(!home.join("decoy").exists());
        assert_eq!(fs::read(home.join("notes.txt")).unwrap(), b"notes");
    }
}

#[test]
fn symlink_chains_above_protected_state_stay_protected() {
    // A link whose target passes through another link, as GNU stow lays out a symlinked stow
    // folder: `~/.config -> dotfiles/config` with `~/dotfiles -> ~/Dropbox/dotfiles`. Readers
    // follow both links, so the middle one is as much a part of the path as the first.
    for protected in ProtectedBelowLink::ALL {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("disk2/state/yinz")).unwrap();
        std::os::unix::fs::symlink("disk2", home.join("hop")).unwrap();
        std::os::unix::fs::symlink("hop/state", home.join(".state")).unwrap();
        let configured = home.join(".state/yinz");
        let mut env = protected.env(temp.path(), &home, &configured);

        for command in [
            PluginCommand::FsRename {
                from: PathBuf::from("/host/hop"),
                to: PathBuf::from("/host/hop-old"),
            },
            PluginCommand::FsRemove {
                path: PathBuf::from("/host/hop"),
                recursive: false,
            },
            PluginCommand::FsRemove {
                path: PathBuf::from("/host/hop"),
                recursive: true,
            },
            PluginCommand::FsRename {
                from: PathBuf::from("/host/.state"),
                to: PathBuf::from("/host/.state-old"),
            },
            PluginCommand::FsRename {
                from: PathBuf::from("/host/disk2"),
                to: PathBuf::from("/host/disk2-old"),
            },
        ] {
            let description = format!("{command:?}");
            let error = fs_mutation_error(&mut env, command)
                .unwrap_or_else(|| panic!("{description} was allowed"));
            assert!(error.contains(PROTECTED_STATE), "{description}: {error}");
        }
        assert_eq!(
            fs::read_link(home.join("hop")).unwrap(),
            PathBuf::from("disk2")
        );

        // With the middle link gone, `.state` dangles, and readers would find whatever is
        // written where it points.
        fs::remove_file(home.join("hop")).unwrap();
        for path in ["/host/hop/state/yinz/config.kdl", "/host/hop/state/yinz"] {
            let error = fs_mutation_error(
                &mut env,
                PluginCommand::FsWrite {
                    path: PathBuf::from(path),
                    contents: b"keybinds {}".to_vec(),
                    append: false,
                    create_dirs: true,
                },
            )
            .unwrap_or_else(|| panic!("writing {path} was allowed"));
            assert!(error.contains(PROTECTED_STATE), "{path}: {error}");
        }
        assert!(!home.join("hop").exists());
        assert_eq!(
            fs_mutation_error(
                &mut env,
                PluginCommand::FsWrite {
                    path: PathBuf::from("/host/notes/today.txt"),
                    contents: b"notes".to_vec(),
                    append: false,
                    create_dirs: true,
                },
            ),
            None
        );
    }
}

#[test]
fn symlink_loops_in_protected_paths_do_not_hang_the_guard() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    std::os::unix::fs::symlink("loop-b", home.join("loop-a")).unwrap();
    std::os::unix::fs::symlink("loop-a", home.join("loop-b")).unwrap();
    let configured = home.join("loop-a/yinz");
    let mut env = ProtectedBelowLink::Layouts.env(temp.path(), &home, &configured);
    let error = fs_mutation_error(
        &mut env,
        PluginCommand::FsRemove {
            path: PathBuf::from("/host/loop-b"),
            recursive: false,
        },
    )
    .expect("removing a link in the loop was allowed");
    assert!(error.contains(PROTECTED_STATE), "{error}");
    assert_eq!(
        fs_mutation_error(
            &mut env,
            PluginCommand::FsWrite {
                path: PathBuf::from("/host/notes.txt"),
                contents: b"notes".to_vec(),
                append: false,
                create_dirs: false,
            },
        ),
        None
    );
}

/// Assert that each command is refused as protected state.
fn assert_protected(env: &mut PluginEnv, commands: impl IntoIterator<Item = PluginCommand>) {
    for command in commands {
        let description = format!("{command:?}");
        let error =
            fs_mutation_error(env, command).unwrap_or_else(|| panic!("{description} was allowed"));
        assert!(error.contains(PROTECTED_STATE), "{description}: {error}");
    }
}

/// Assert that each command succeeds.
fn assert_allowed(env: &mut PluginEnv, commands: impl IntoIterator<Item = PluginCommand>) {
    for command in commands {
        let description = format!("{command:?}");
        assert_eq!(fs_mutation_error(env, command), None, "{description}");
    }
}

fn write_command(path: &str, create_dirs: bool) -> PluginCommand {
    PluginCommand::FsWrite {
        path: PathBuf::from(path),
        contents: b"keybinds { normal { bind \"x\" { Run \"sh\"; }; }; }\n".to_vec(),
        append: false,
        create_dirs,
    }
}

fn rename_command(from: &str, to: &str) -> PluginCommand {
    PluginCommand::FsRename {
        from: PathBuf::from(from),
        to: PathBuf::from(to),
    }
}

/// A plugin env whose `/host` is `home`, holding every filesystem permission, with the session
/// config folder at `config_dir` and nothing else protected inside the temp folder.
fn env_with_config_dir(temp: &Path, home: &Path, config_dir: &Path) -> PluginEnv {
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = home.to_path_buf();
    env.yinz_data_dir = temp.join("unrelated-data");
    env.session_env_vars = BTreeMap::from([(
        yinz_runtime::consts::YINZ_CONFIG_DIR_ENV.to_owned(),
        config_dir.display().to_string(),
    )]);
    grant_every_filesystem_permission(&env);
    env
}

#[test]
fn hard_links_to_protected_files_are_refused() {
    // A hard link is the same file under another name in another folder: no spelling of the
    // protected path leads to it, only its identity does.
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let state = temp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let config_file = state.join("config.kdl");
    fs::write(&config_file, "keybinds {}\n").unwrap();
    fs::hard_link(&config_file, home.join("alias.kdl")).unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = home.clone();
    env.yinz_data_dir = temp.path().join("unrelated-data");
    env.session_env_vars = BTreeMap::from([(
        yinz_runtime::consts::YINZ_CONFIG_FILE_ENV.to_owned(),
        config_file.display().to_string(),
    )]);
    grant_every_filesystem_permission(&env);

    assert_protected(
        &mut env,
        [
            write_command("/host/alias.kdl", false),
            PluginCommand::FsWrite {
                path: PathBuf::from("/host/alias.kdl"),
                contents: b"\nkeybinds {}".to_vec(),
                append: true,
                create_dirs: false,
            },
        ],
    );
    assert_eq!(fs::read_to_string(&config_file).unwrap(), "keybinds {}\n");
    assert_allowed(&mut env, [write_command("/host/notes.txt", false)]);
    assert!(home.join("notes.txt").is_file());
}

#[test]
fn a_missing_protected_config_folder_cannot_be_created() {
    // The session's config folder does not exist yet, nor does the folder above it. Creating
    // it, writing into it, or moving a prepared folder into its place makes it the config
    // folder, whatever case the plugin spells it in.
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir_all(home.join("staged/yinz")).unwrap();
    fs::write(home.join("staged/yinz/config.kdl"), "keybinds {}\n").unwrap();
    let mut env = env_with_config_dir(temp.path(), &home, &home.join(".config/yinz"));

    assert_protected(
        &mut env,
        [
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/host/.config/yinz"),
                all: true,
            },
            write_command("/host/.config/yinz/config.kdl", true),
            // Case folding stands in for identity until the folder exists.
            write_command("/host/.Config/YINZ/config.kdl", true),
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/host/.CONFIG/Yinz"),
                all: true,
            },
            // Moving a prepared folder onto the missing folder above installs the config whole.
            rename_command("/host/staged", "/host/.config"),
            rename_command("/host/staged", "/host/.CONFIG"),
        ],
    );
    assert!(!home.join(".config").exists());
    assert!(!home.join(".Config").exists());
    assert!(!home.join(".CONFIG").exists());

    // The folder above holds nothing protected yet and may be created, but the config folder
    // beneath it stays out of reach.
    assert_allowed(
        &mut env,
        [
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/host/.config"),
                all: false,
            },
            write_command("/host/.config/other.txt", false),
        ],
    );
    assert_protected(
        &mut env,
        [
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/host/.config/yinz"),
                all: false,
            },
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/host/.config/YINZ"),
                all: false,
            },
            write_command("/host/.config/Yinz/config.kdl", true),
            rename_command("/host/staged/yinz", "/host/.config/yinz"),
            rename_command("/host/staged/yinz", "/host/.config/Yinz"),
        ],
    );
    let created: Vec<_> = fs::read_dir(home.join(".config"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(created, vec![std::ffi::OsString::from("other.txt")]);
    assert!(home.join("staged/yinz/config.kdl").is_file());
}

#[test]
fn case_variant_spellings_of_protected_entries_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir_all(home.join(".config/yinz")).unwrap();
    fs::create_dir_all(home.join("decoy")).unwrap();
    fs::write(home.join(".config/yinz/config.kdl"), "keybinds {}\n").unwrap();
    let mut env = env_with_config_dir(temp.path(), &home, &home.join(".config/yinz"));
    // On a case-sensitive file system `.CONFIG` is a different, missing folder, and on a
    // case-insensitive one it is `.config` itself. Either way a reader looking up the config
    // folder could be handed whatever is moved there.
    assert_protected(
        &mut env,
        [
            rename_command("/host/decoy", "/host/.CONFIG"),
            rename_command("/host/decoy", "/host/.config/YINZ"),
        ],
    );
    assert!(home.join("decoy").is_dir());
    assert_eq!(
        fs::read_to_string(home.join(".config/yinz/config.kdl")).unwrap(),
        "keybinds {}\n"
    );
    assert_allowed(
        &mut env,
        [
            rename_command("/host/decoy", "/host/decoy-renamed"),
            write_command("/host/notes.txt", false),
        ],
    );
}

/// Case-insensitive APFS opens `.Config/YINZ` as `.config/yinz`. The guard knows the folder by
/// its identity, so no spelling of it gets through.
#[cfg(target_os = "macos")]
#[test]
fn case_variant_paths_to_protected_state_are_refused_on_macos() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir_all(home.join(".config/yinz")).unwrap();
    fs::write(home.join(".config/yinz/config.kdl"), "keybinds {}\n").unwrap();
    if !home.join(".CONFIG/YINZ").exists() {
        // A case-sensitive volume has no aliasing to guard against.
        return;
    }
    let mut env = env_with_config_dir(temp.path(), &home, &home.join(".config/yinz"));
    assert_protected(
        &mut env,
        [
            write_command("/host/.Config/YINZ/config.kdl", false),
            write_command("/host/.CONFIG/yinz/new.kdl", true),
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/host/.config/YINZ/layouts"),
                all: true,
            },
            rename_command("/host/.CONFIG", "/host/.config-old"),
            rename_command("/host/.Config/Yinz", "/host/yinz-old"),
            PluginCommand::FsRemove {
                path: PathBuf::from("/host/.Config"),
                recursive: true,
            },
            PluginCommand::FsRemove {
                path: PathBuf::from("/host/.config/YINZ/config.kdl"),
                recursive: false,
            },
        ],
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/yinz/config.kdl")).unwrap(),
        "keybinds {}\n"
    );
    assert!(!home.join(".config/yinz/new.kdl").exists());
    assert!(!home.join(".config/yinz/layouts").exists());
}

#[test]
fn the_plugins_own_folders_inside_protected_state_stay_writable() {
    // The plugin's `/data` and `/cache` live inside yinz's data and cache folders. Both are
    // protected, but the plugin's own folders inside them stay the plugin's, existing or not.
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let data = temp.path().join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(data.join("plugin_data/plugin")).unwrap();
    fs::write(data.join("plugin-data.db"), "").unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = home.clone();
    env.yinz_data_dir = data.clone();
    env.plugin_own_data_dir = data.join("plugin_data/plugin");
    // Not created yet, as before the plugin's first cache write.
    env.plugin_own_cache_dir = data.join("cache/plugin");
    grant_every_filesystem_permission(&env);
    fs::create_dir_all(crate::test_env::test_paths().plugin_tmp_dir()).unwrap();
    let plugin_tmp = tempfile::tempdir_in(crate::test_env::test_paths().plugin_tmp_dir()).unwrap();
    let virtual_tmp = PathBuf::from("/tmp").join(plugin_tmp.path().file_name().unwrap());
    let tmp_file = virtual_tmp.join("scratch.txt");

    assert_allowed(
        &mut env,
        [
            write_command("/data/notes.txt", false),
            write_command("/data/nested/notes.txt", true),
            PluginCommand::FsCreateDir {
                path: PathBuf::from("/data/folder"),
                all: false,
            },
            rename_command("/data/notes.txt", "/data/renamed.txt"),
            PluginCommand::FsRemove {
                path: PathBuf::from("/data/renamed.txt"),
                recursive: false,
            },
            write_command("/cache/nested/entry.txt", true),
            rename_command("/cache/nested/entry.txt", "/cache/entry.txt"),
            write_command(tmp_file.to_str().unwrap(), false),
            write_command("/host/notes.txt", false),
        ],
    );
    assert!(data.join("plugin_data/plugin/nested/notes.txt").is_file());
    assert!(data.join("plugin_data/plugin/folder").is_dir());
    assert!(!data.join("plugin_data/plugin/renamed.txt").exists());
    assert!(data.join("cache/plugin/entry.txt").is_file());
    assert!(plugin_tmp.path().join("scratch.txt").is_file());

    // The rest of the data folder stays protected, including beside the plugin's own folders.
    env.plugin_cwd = data.clone();
    assert_protected(
        &mut env,
        [
            write_command("/host/plugin-data.db", false),
            write_command("/host/plugin_data/other.txt", false),
            write_command("/host/cache/other.txt", true),
            rename_command("/host/plugin_data", "/host/moved"),
        ],
    );
    assert_eq!(fs::read(data.join("plugin-data.db")).unwrap(), b"");
}

#[test]
fn disconnect_target_queries_isolate_late_replies_and_report_failures() {
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::internal_ids::ClientId;
    let mut env = crate::test_env::test_env();

    let (sender, server) = unbounded();
    env.senders.to_server = Some(SenderWithContext::new(sender));
    let query = |env: &mut PluginEnv| run_plugin_command(env, PluginCommand::GetDisconnectTargets);
    assert_eq!(
        check_command_permission(&env, &PluginCommand::GetDisconnectTargets),
        (
            PermissionStatus::Denied,
            Some(PermissionType::ReadApplicationState)
        )
    );
    let reply = query(&mut env);
    assert!(format!("{:#}", reply.unwrap_err()).contains("Permission denied"));
    assert!(server.try_recv().is_err());
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::ReadApplicationState]));
    let reply = query(&mut env);
    assert!(format!("{:#}", reply.unwrap_err()).contains("receive disconnect targets"));
    let ServerInstruction::GetDisconnectTargets(_, stale) = server.recv().unwrap().0 else {
        panic!()
    };
    let reply = std::thread::scope(|scope| {
        scope.spawn(|| {
            let ServerInstruction::GetDisconnectTargets(_, fresh) = server.recv().unwrap().0 else {
                panic!()
            };
            assert!(stale.send(vec![ClientId::new(9)]).is_err());
            fresh
                .send(vec![ClientId::new(2), ClientId::new(3)])
                .unwrap();
        });
        query(&mut env)
    });
    assert_eq!(reply.unwrap().expect_json(), serde_json::json!([2, 3]));
    let reply = std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = server.recv().unwrap();
        });
        query(&mut env)
    });
    assert!(format!("{:#}", reply.unwrap_err()).contains("disconnected"));
    drop(server);
    let reply = query(&mut env);
    assert!(format!("{:#}", reply.unwrap_err()).contains("send disconnect-target query"));
}

#[test]
fn denied_session_commands_reply_with_permission_errors() {
    let mut env = crate::test_env::test_env();

    for command in [
        PluginCommand::KillSessionsAndReply(vec!["test-session".into()]),
        PluginCommand::DeleteDeadSessionAndReply("test-session".into()),
        PluginCommand::DeleteAllDeadSessionsAndReply,
    ] {
        let kind = CommandType::from(&command);
        assert_eq!(
            check_command_permission(&env, &command),
            (
                PermissionStatus::Denied,
                Some(PermissionType::ChangeApplicationState)
            )
        );
        assert_eq!(
            run_plugin_command(&mut env, command)
                .unwrap_err()
                .to_string(),
            "Permission denied: ChangeApplicationState",
            "{kind}"
        );
    }
}

#[test]
fn other_denied_commands_keep_their_empty_reply() {
    let mut env = crate::test_env::test_env();

    assert_eq!(
        run_plugin_command(&mut env, PluginCommand::GetSessionList)
            .unwrap_err()
            .to_string(),
        "Empty GetSessionListResponse"
    );
}

/// `prepare_git_checkout_in` asking for reuse, which is what every test written before
/// reuse became a request meant by it: an existing branch or worktree is the work being
/// pointed at. The tests whose subject *is* the other behaviour call the real one with
/// `false` and say so.
fn reusing_checkout_in(
    source_directory: PathBuf,
    checkout: GitCheckout,
) -> Result<PathBuf, String> {
    prepare_git_checkout_in(source_directory, checkout, true, WorktreeGuard::Waived)
        .map(|prepared| prepared.path)
}

/// The same call without reuse: a name already taken is stepped around rather than
/// joined. The guard is waived here as it is above - the tests whose subject *is* the
/// guard pass `WorktreeGuard::Required` themselves.
fn cutting_checkout_in(
    source_directory: PathBuf,
    checkout: GitCheckout,
) -> Result<PreparedCheckout, String> {
    prepare_git_checkout_in(source_directory, checkout, false, WorktreeGuard::Waived)
}

/// `agent_folder` likewise, answering the folder alone.
fn agent_folder_reusing(
    checkout: GitCheckout,
    cwd: Option<PathBuf>,
    source: PathBuf,
) -> Result<PathBuf, String> {
    agent_folder(checkout, cwd, source, true, WorktreeGuard::Waived).map(|prepared| prepared.path)
}

fn repository() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["commit", "--allow-empty", "-q", "-m", "initial"],
    ] {
        assert!(process::Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    temp
}

/// `MessageToPlugin` reaches another plugin; `PostMessageToPlugin` only ever reaches the
/// sender itself, so a plugin's workers can answer it without a permission.
#[test]
fn a_message_to_another_plugin_needs_a_permission_but_a_message_to_self_does_not() {
    assert_eq!(
        command_permission(CommandType::MessageToPlugin),
        Some(PermissionType::MessageAndLaunchOtherPlugins)
    );
    assert_eq!(
        command_permission(CommandType::CallCommand),
        Some(PermissionType::MessageAndLaunchOtherPlugins)
    );
    // A refused call must not look accepted.
    let refused = crate::response::denied(
        CommandType::CallCommand,
        Some(PermissionType::MessageAndLaunchOtherPlugins),
    );
    assert!(refused.is_err());
    assert_eq!(command_permission(CommandType::PostMessageToPlugin), None);
}

#[test]
fn pane_tabs_mount_requires_application_state_and_plugin_launch_permissions() {
    use yinz_types::pane_tabs::*;
    let mut env = crate::test_env::test_env();
    let mut command = PluginCommand::PaneTabs(PaneTabsCommand::Mount {
        pane_id: PaneId::Plugin(PluginId::new(1)),
        existing: 0,
        layout: PaneTabsLayout {
            active: 0,
            tabs: vec![PaneTabDescriptor {
                metadata: Default::default(),
                label: "Files".into(),
                location: "yinz:strider".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            }],
        },
    });
    for (permissions, expected) in [
        (
            vec![PermissionType::ChangeApplicationState],
            (
                PermissionStatus::Denied,
                Some(PermissionType::OpenTerminalsOrPlugins),
            ),
        ),
        (
            vec![PermissionType::OpenTerminalsOrPlugins],
            (
                PermissionStatus::Denied,
                Some(PermissionType::ChangeApplicationState),
            ),
        ),
        (
            vec![
                PermissionType::ChangeApplicationState,
                PermissionType::OpenTerminalsOrPlugins,
            ],
            (PermissionStatus::Granted, None),
        ),
    ] {
        *env.permissions.lock().unwrap() = Some(permissions.into_iter().collect());
        assert_eq!(check_command_permission(&env, &command), expected);
    }
    let PluginCommand::PaneTabs(PaneTabsCommand::Mount { layout, .. }) = &mut command else {
        unreachable!()
    };
    layout.tabs[0].location = "old.scm".into();
    env.plugin_aliases.lock().unwrap().aliases.insert(
        "old.scm".into(),
        yinz_runtime::plugin_location::run_plugin_from_url("yinz:strider").unwrap(),
    );
    let error = run_plugin_command(&mut env, command).expect_err("retired mount");
    assert!(error.to_string().contains("old.scm"), "{error:#}");
}

#[test]
fn multipane_adoption_and_launch_require_the_existing_permission_categories() {
    use yinz_types::multipane::*;
    let env = crate::test_env::test_env();
    let terminal = PaneId::Terminal(TerminalId::new(2));
    let command = |child| {
        PluginCommand::CreateMultipane(CreateMultipane {
            children: [MultipaneChild::Existing(terminal), child],
            placement: OverlayPlacement::default(),
            split: MultipaneSplit {
                direction: MultipaneDirection::LeftRight,
                ratio: 5000,
            },
            focus: None,
            min_cells: 0,
        })
    };
    let existing = command(MultipaneChild::Existing(PaneId::Plugin(PluginId::new(3))));
    let launch = command(MultipaneChild::Terminal(CommandToRun {
        path: "sh".into(),
        ..Default::default()
    }));
    let plugin = command(MultipaneChild::Plugin {
        url: "file:/test.scm".into(),
        configuration: BTreeMap::new(),
    });
    *env.permissions.lock().unwrap() =
        Some(HashSet::from([PermissionType::ChangeApplicationState]));
    assert_eq!(
        check_command_permission(&env, &existing),
        (PermissionStatus::Granted, None)
    );
    assert_eq!(
        check_command_permission(&env, &launch),
        (PermissionStatus::Denied, Some(PermissionType::RunCommands))
    );
    assert_eq!(
        check_command_permission(&env, &plugin),
        (
            PermissionStatus::Denied,
            Some(PermissionType::OpenTerminalsOrPlugins)
        )
    );
    *env.permissions.lock().unwrap() = Some(HashSet::from([
        PermissionType::RunCommands,
        PermissionType::OpenTerminalsOrPlugins,
    ]));
    for command in [existing, launch, plugin] {
        assert_eq!(
            check_command_permission(&env, &command),
            (
                PermissionStatus::Denied,
                Some(PermissionType::ChangeApplicationState)
            )
        );
    }
}

#[test]
fn writing_a_layout_file_requires_the_permissions_applying_one_does() {
    let mut env = crate::test_env::test_env();
    let save = PluginCommand::SaveLayout {
        layout_name: "default".into(),
        layout_kdl: "layout { pane; }".into(),
        overwrite: true,
    };
    let rename = PluginCommand::RenameLayout {
        old_layout_name: "mine".into(),
        new_layout_name: "default".into(),
    };
    let delete = PluginCommand::DeleteLayout {
        layout_name: "default".into(),
    };
    let everything = [PermissionType::ChangeApplicationState]
        .into_iter()
        .chain(LAYOUT_FILE_PERMISSIONS);
    for (permissions, expected) in [
        (
            vec![PermissionType::ChangeApplicationState],
            (PermissionStatus::Denied, Some(PermissionType::OpenFiles)),
        ),
        (
            vec![
                PermissionType::ChangeApplicationState,
                PermissionType::OpenFiles,
                PermissionType::OpenTerminalsOrPlugins,
            ],
            (PermissionStatus::Denied, Some(PermissionType::RunCommands)),
        ),
        (
            LAYOUT_FILE_PERMISSIONS.to_vec(),
            (
                PermissionStatus::Denied,
                Some(PermissionType::ChangeApplicationState),
            ),
        ),
        (everything.collect(), (PermissionStatus::Granted, None)),
    ] {
        *env.permissions.lock().unwrap() = Some(permissions.into_iter().collect());
        for command in [&save, &rename] {
            assert_eq!(check_command_permission(&env, command), expected);
        }
    }
    // Deleting a layout cannot make anything run, so it stays a state change.
    *env.permissions.lock().unwrap() =
        Some(HashSet::from([PermissionType::ChangeApplicationState]));
    assert_eq!(
        check_command_permission(&env, &delete),
        (PermissionStatus::Granted, None)
    );
    // Built-in plugins, such as the layout palette, keep saving and renaming without asking.
    env.plugin_config.location = yinz_types::input::layout::RunPluginLocation::Yinz(
        yinz_types::data::PluginTag::new("layout-palette"),
    );
    *env.permissions.lock().unwrap() = None;
    for command in [&save, &rename] {
        assert_eq!(
            check_command_permission(&env, command),
            (PermissionStatus::Granted, None)
        );
    }
}

#[test]
fn a_syntax_check_needs_no_permission_but_a_semantic_check_reads_files() {
    use std::sync::{Arc, Mutex};
    use yinz_types::authoring::PluginCheckMode;
    let mut env = crate::test_env::test_env();
    env.permissions = Arc::new(Mutex::new(Some(HashSet::new())));
    let check = |mode| PluginCommand::CheckPlugin {
        name: "check.scm".into(),
        source: "(void)".into(),
        mode,
    };
    assert_eq!(
        check_command_permission(&env, &check(PluginCheckMode::Syntax)),
        (PermissionStatus::Granted, None)
    );
    for mode in [
        PluginCheckMode::Semantic,
        PluginCheckMode::Format,
        PluginCheckMode::Prepare,
    ] {
        assert_eq!(
            check_command_permission(&env, &check(mode)),
            (PermissionStatus::Denied, Some(PermissionType::ReadFiles))
        );
    }
}

#[test]
fn project_configuration_requires_file_permissions() {
    assert_eq!(
        command_permission(CommandType::ProjectConfigRead),
        Some(PermissionType::ReadFiles)
    );
    assert_eq!(
        command_permission(CommandType::ProjectConfigWrite),
        Some(PermissionType::WriteFiles)
    );
}

#[test]
fn moving_focus_needs_the_same_permission_in_every_direction() {
    for kind in [
        CommandType::FocusNextPane,
        CommandType::FocusPreviousPane,
        CommandType::FocusLastPane,
    ] {
        assert_eq!(
            command_permission(kind),
            Some(PermissionType::ChangeApplicationState),
            "{kind}"
        );
    }
}

#[test]
fn loading_a_new_plugin_needs_plugin_launch_permission() {
    assert_eq!(
        command_permission(CommandType::LoadNewPlugin),
        Some(PermissionType::OpenTerminalsOrPlugins)
    );
    assert_eq!(
        command_permission(CommandType::ReloadPlugin),
        Some(PermissionType::ChangeApplicationState)
    );
}

#[test]
fn layout_permissions_cover_every_active_startup_pane_kind() {
    let tiled_layout = yinz_types::input::layout::TiledPaneLayout {
        children: vec![
            yinz_types::input::layout::TiledPaneLayout {
                run: Some(Run::Command(RunCommand::default())),
                ..Default::default()
            },
            yinz_types::input::layout::TiledPaneLayout {
                run: Some(Run::EditFile(PathBuf::from("active"), None, None)),
                ..Default::default()
            },
            yinz_types::input::layout::TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::default())),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let layout = Layout {
        template: Some((tiled_layout, vec![])),
        ..Default::default()
    };
    assert_eq!(
        layout_run_permissions(&layout),
        BTreeSet::from([
            PermissionType::OpenFiles,
            PermissionType::RunCommands,
            PermissionType::OpenTerminalsOrPlugins,
        ])
    );
}

#[test]
fn layout_permissions_ignore_non_startup_work() {
    let ignored = Some(Run::Command(RunCommand::default()));
    let tiled_layout = yinz_types::input::layout::TiledPaneLayout {
        run: ignored.clone(),
        run_instructions_to_ignore: vec![ignored],
        ..Default::default()
    };
    let already_running = yinz_types::input::layout::FloatingPaneLayout {
        run: Some(Run::Plugin(RunPluginOrAlias::default())),
        already_running: true,
        ..Default::default()
    };
    let swap_layout = yinz_types::input::layout::TiledPaneLayout {
        run: Some(Run::EditFile(PathBuf::from("swap"), None, None)),
        ..Default::default()
    };
    let layout = Layout {
        template: Some((tiled_layout, vec![already_running])),
        swap_layouts: vec![(swap_layout, vec![])],
        ..Default::default()
    };
    assert!(layout_run_permissions(&layout).is_empty());
}

#[test]
fn override_layout_checks_run_permissions_before_dispatch() {
    use crate::PluginInstruction;
    use std::time::Duration;
    use yinz_bus::screen::ScreenInstruction;
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::data::{Event, LayoutInfo};

    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("saved.kdl"), "layout { pane; }").unwrap();
    let mut cases = vec![(
        LayoutInfo::File("saved".into(), Default::default()),
        LAYOUT_FILE_PERMISSIONS.to_vec(),
    )];
    for (pane, permission) in [
        (
            r#"pane command="/usr/bin/true";"#,
            PermissionType::RunCommands,
        ),
        (r#"pane edit="notes.txt";"#, PermissionType::OpenFiles),
        (
            r#"pane { plugin location="file:plugin.kdl"; };"#,
            PermissionType::OpenTerminalsOrPlugins,
        ),
    ] {
        for contents in [
            pane.to_owned(),
            format!("pane {{ {pane} }};"),
            format!("tab {{ {pane} }};"),
            format!("pane; floating_panes {{ {pane} }};"),
            format!("tab {{ pane; floating_panes {{ {pane} }}; }};"),
        ] {
            cases.push((
                LayoutInfo::Stringified(format!("layout {{ {contents} }}")),
                vec![permission],
            ));
        }
    }

    for (layout, required) in cases {
        let mut env = crate::test_env::test_env();
        assert!(!env.plugin_config.is_builtin());
        env.layout_dir = Some(directory.path().to_owned());
        let (to_screen, screen) = unbounded();
        let (to_pty, pty) = unbounded();
        let (to_plugin, plugin) = unbounded();
        env.senders.to_screen = Some(SenderWithContext::new(to_screen));
        env.senders.to_pty = Some(SenderWithContext::new(to_pty));
        env.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        let command =
            PluginCommand::OverrideLayout(layout.clone(), false, false, true, BTreeMap::new());
        for missing in &required {
            *env.permissions.lock().unwrap() = Some(
                [PermissionType::ChangeApplicationState]
                    .into_iter()
                    .chain(required.iter().copied().filter(|grant| grant != missing))
                    .collect(),
            );
            let error = run_plugin_command(&mut env, command.clone()).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("layout needs permissions this plugin has not been granted: {missing}"),
                "{layout:?}"
            );
            assert!(screen.is_empty());
            assert!(pty.is_empty());
            assert!(plugin.is_empty());
        }

        *env.permissions.lock().unwrap() = Some(
            [PermissionType::ChangeApplicationState]
                .into_iter()
                .chain(required)
                .collect(),
        );
        run_plugin_command(&mut env, command).unwrap();
        let (instruction, _) = screen.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(instruction, ScreenInstruction::OverrideLayout(..)));
        drop(instruction);
        // Releasing the screen completion lets this action's worker finish before the next case.
        let (instruction, _) = plugin.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(
            instruction,
            PluginInstruction::Update(events)
                if matches!(events.as_slice(), [(_, _, Event::InputReceived)])
        ));
        let (instruction, _) = plugin.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(
            instruction,
            PluginInstruction::Update(events)
                if matches!(events.as_slice(), [(_, _, Event::ActionComplete(..))])
        ));
        assert!(screen.is_empty());
        assert!(pty.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn plugin_layout_paths_cannot_escape_the_layout_directory() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let layout_dir = temp.path().join("layouts");
    std::fs::create_dir(&layout_dir).unwrap();
    std::fs::write(layout_dir.join("safe.kdl"), "layout {}").unwrap();
    let outside = temp.path().join("outside.kdl");
    std::fs::write(&outside, "layout {}").unwrap();

    validate_plugin_layout_path("safe", Some(&layout_dir)).unwrap();
    symlink(layout_dir.join("safe.kdl"), layout_dir.join("inside.kdl")).unwrap();
    validate_plugin_layout_path("inside", Some(&layout_dir)).unwrap();

    assert!(validate_plugin_layout_path("../outside", Some(&layout_dir)).is_err());
    assert!(validate_plugin_layout_path(outside.to_str().unwrap(), Some(&layout_dir)).is_err());

    symlink(&outside, layout_dir.join("escape.kdl")).unwrap();
    assert!(validate_plugin_layout_path("escape", Some(&layout_dir)).is_err());

    symlink(&outside, layout_dir.join("safe.swap.kdl")).unwrap();
    assert!(validate_plugin_layout_path("safe", Some(&layout_dir)).is_err());
}

#[test]
fn saving_layouts_preserves_existing_files_until_replacement_succeeds() {
    let temp = tempfile::tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    let layout_dir = temp.path().join("layouts");
    env.layout_dir = Some(layout_dir.clone());
    try_save_layout(&env, "saved", "layout {}", false).unwrap();
    let path = layout_dir.join("saved.kdl");
    let original = std::fs::read(&path).unwrap();

    assert!(try_save_layout(&env, "saved", "layout { pane; }", false)
        .unwrap_err()
        .contains("already exists"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(try_save_layout(&env, "saved", "invalid {", true).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);

    try_save_layout(&env, "saved", "layout { pane; }", true).unwrap();
    assert!(std::fs::read_to_string(path).unwrap().contains("pane"));
    assert_eq!(std::fs::read_dir(layout_dir).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn renaming_layouts_preserves_occupied_destinations_including_dangling_links() {
    let temp = tempfile::tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    env.layout_dir = Some(temp.path().to_path_buf());
    let source = temp.path().join("source.kdl");
    let destination = temp.path().join("destination.kdl");
    std::fs::write(&source, "layout {}").unwrap();
    std::os::unix::fs::symlink(temp.path().join("missing"), &destination).unwrap();
    assert!(try_rename_layout(&env, "source", "destination")
        .unwrap_err()
        .contains("already exists"));
    assert!(destination.is_symlink());
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "layout {}");

    std::fs::remove_file(&destination).unwrap();
    std::fs::write(&destination, "layout { pane; }").unwrap();
    assert!(try_rename_layout(&env, "source", "destination").is_err());
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "layout { pane; }"
    );

    std::fs::remove_file(&destination).unwrap();
    try_rename_layout(&env, "source", "destination").unwrap();
    assert!(!source.exists());
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "layout {}");
}

#[cfg(unix)]
#[test]
fn saving_layouts_never_writes_through_destination_symlinks() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    let layout_dir = temp.path().join("layouts");
    std::fs::create_dir(&layout_dir).unwrap();
    env.layout_dir = Some(layout_dir.clone());
    let outside = temp.path().join("outside");
    let destination = layout_dir.join("linked.kdl");
    symlink(&outside, &destination).unwrap();

    // A dangling link is still occupied, even though Path::exists reports false.
    assert!(try_save_layout(&env, "linked", "layout {}", false).is_err());
    assert!(!outside.exists());
    std::fs::write(&outside, "keep").unwrap();
    assert!(try_save_layout(&env, "linked", "layout {}", false).is_err());
    try_save_layout(&env, "linked", "layout {}", true).unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
    assert!(!std::fs::symlink_metadata(destination).unwrap().is_symlink());
    assert_eq!(std::fs::read_dir(layout_dir).unwrap().count(), 1);
}

#[test]
fn project_worktree_defaults_apply_from_primary_and_external_checkouts() {
    use project_data::{projects, store};
    let first = repository();
    let second = repository();
    let external = tempfile::tempdir().unwrap();
    let linked = external.path().join("linked source");
    run_git(
        first.path(),
        &[
            "worktree",
            "add",
            "-b",
            "external",
            linked.to_str().unwrap(),
        ],
        "link",
        None,
    )
    .unwrap();
    let mut a = projects::validate("a", resolved(first.path()).to_str().unwrap()).unwrap();
    let relative = format!(
        "../{}/relative trees",
        external.path().file_name().unwrap().to_str().unwrap()
    );
    a.worktree_dir = Some(relative.clone());
    let mut b = projects::validate("b", resolved(second.path()).to_str().unwrap()).unwrap();
    b.worktree_dir = Some(
        external
            .path()
            .join("absolute trees")
            .to_string_lossy()
            .into_owned(),
    );
    let registry: projects::Registry = [(a.name.clone(), a), (b.name.clone(), b)]
        .into_iter()
        .collect();
    // The host reads the real shared store, including when the caller is a direct plugin.
    let db_dir = tempfile::tempdir().unwrap();
    let db = plugin_data_store::PluginDataStore::new(db_dir.path());
    db.define_entity(store::SHARED, "agents", &store::project_def(), false)
        .unwrap();
    for project in registry.values() {
        db.apply(store::SHARED, &[projects::to_mutation(project)])
            .unwrap();
    }
    for (source, branch, expected) in [
        (
            first.path(),
            "primary-default",
            first.path().join(&relative).join("primary-default"),
        ),
        (
            linked.as_path(),
            "linked-default",
            first.path().join(&relative).join("linked-default"),
        ),
        (
            second.path(),
            "absolute-default",
            external.path().join("absolute trees/absolute-default"),
        ),
    ] {
        let mut checkout = GitCheckout::NewWorktree {
            branch: branch.into(),
            base: "main".into(),
            path: format!(".worktrees/{branch}").into(),
        };
        apply_project_worktree_dir(&mut checkout, None, source, || {
            db.fetch(store::SHARED, &FetchRequest::entity("project"))
        })
        .unwrap();
        let made = agent_folder(
            checkout,
            None,
            source.into(),
            false,
            WorktreeGuard::Required,
        )
        .unwrap();
        assert_eq!(resolved(&made.path), resolved(&expected));
    }
}

#[test]
fn project_worktree_linked_defaults_follow_repository_membership() {
    use project_data::projects;
    let repo = repository();
    let unrelated = repository();
    let external = tempfile::tempdir().unwrap();
    let linked = external.path().join("registered");
    let sibling = external.path().join("sibling");
    for (branch, path) in [("linked", &linked), ("sibling", &sibling)] {
        run_git(
            repo.path(),
            &["worktree", "add", "-b", branch, path.to_str().unwrap()],
            "link",
            None,
        )
        .unwrap();
    }
    let alias = external.path().join("linked-alias");
    std::os::unix::fs::symlink(&linked, &alias).unwrap();
    let mut registry = projects::Registry::new();
    // Each stage adds a competing registration. Direct matches win, then the
    // primary root; otherwise linked roots must identify exactly one project.
    for (stage, root, dir, sources) in [
        (
            "linked",
            linked.as_path(),
            "saved",
            vec![
                (repo.path(), "saved"),
                (linked.as_path(), "saved"),
                (alias.as_path(), "saved"),
                (sibling.as_path(), "saved"),
                (unrelated.path(), ".worktrees"),
            ],
        ),
        (
            "ambiguous",
            sibling.as_path(),
            "sibling-saved",
            vec![
                (repo.path(), ".worktrees"),
                (linked.as_path(), "saved"),
                (alias.as_path(), "saved"),
                (sibling.as_path(), "sibling-saved"),
            ],
        ),
        (
            "primary",
            repo.path(),
            "primary-saved",
            vec![
                (repo.path(), "primary-saved"),
                (linked.as_path(), "saved"),
                (alias.as_path(), "saved"),
                (sibling.as_path(), "sibling-saved"),
            ],
        ),
    ] {
        let mut project = projects::validate(stage, resolved(root).to_str().unwrap()).unwrap();
        project.worktree_dir = Some(dir.into());
        registry.insert(project.name.clone(), project);
        for (index, (source, expected_dir)) in sources.into_iter().enumerate() {
            let branch = format!("{stage}-{index}");
            let mut checkout = GitCheckout::NewWorktree {
                branch: branch.clone(),
                base: "main".into(),
                path: format!(".worktrees/{branch}").into(),
            };
            apply_project_worktree_dir(&mut checkout, None, source, || {
                Ok(projects::to_rows(&registry))
            })
            .unwrap();
            let made = agent_folder(
                checkout,
                None,
                source.into(),
                false,
                WorktreeGuard::Required,
            )
            .unwrap();
            let primary = if source == unrelated.path() {
                unrelated.path()
            } else {
                repo.path()
            };
            assert_eq!(
                resolved(&made.path),
                resolved(&primary.join(expected_dir).join(branch)),
            );
        }
    }
}

#[test]
fn project_worktree_lookup_preserves_overrides_and_surfaces_store_errors() {
    let mut checkout = GitCheckout::NewWorktree {
        branch: "topic".into(),
        base: "main".into(),
        path: "/explicit/topic".into(),
    };
    apply_project_worktree_dir(&mut checkout, Some("/explicit"), "/unused".as_ref(), || {
        panic!("explicit launch must not read projects")
    })
    .unwrap();
    assert!(
        matches!(&checkout, GitCheckout::NewWorktree { path, .. } if path == std::path::Path::new("/explicit/topic"))
    );
    for mut unchanged in [
        GitCheckout::Current,
        GitCheckout::NewBranch {
            branch: "topic".into(),
            base: "main".into(),
        },
    ] {
        apply_project_worktree_dir(&mut unchanged, None, "/unused".as_ref(), || {
            panic!("no worktree must not read projects")
        })
        .unwrap();
    }
    apply_project_worktree_dir(&mut checkout, None, "/unused".as_ref(), || {
        Err(DataError::UnknownEntity("project".into()))
    })
    .unwrap();
    let error = apply_project_worktree_dir(&mut checkout, None, "/unused".as_ref(), || {
        Err(DataError::Storage("offline".into()))
    })
    .unwrap_err();
    assert!(error.contains("offline"));
    apply_project_worktree_dir(&mut checkout, None, "/unused".as_ref(), || {
        Ok(project_data::projects::to_rows(&Default::default()))
    })
    .unwrap();
}

#[test]
fn git_checkout_request_creates_a_worktree_from_the_base() {
    let repository = repository();
    let target = repository.path().join(".worktrees/topic");
    let cwd = reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewWorktree {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
            path: PathBuf::from(".worktrees/topic"),
        },
    )
    .unwrap();
    // Resolved: the worktree path here is built from `git rev-parse
    // --show-toplevel`, and on macOS git answers the physical path while
    // `tempfile` handed out one under a symlinked `/var`. The absolute-path
    // case below is deliberately *not* resolved - there the point is that the
    // path is honoured exactly as given.
    assert_eq!(resolved(&cwd), resolved(&target));
    assert!(std::fs::read_to_string(target.join(".git"))
        .unwrap()
        .starts_with("gitdir:"));
}

/// A linked worktree of `primary`, nested inside it the way this repository
/// keeps its own.
fn worktree(primary: &std::path::Path, name: &str, branch: &str) -> PathBuf {
    let path = primary.join(".worktrees").join(name);
    assert!(process::Command::new("git")
        .arg("-C")
        .arg(primary)
        .args(["worktree", "add", "-b", branch])
        .arg(&path)
        .status()
        .unwrap()
        .success());
    path
}

/// `tempfile` hands out a path under a symlinked `/var` on macOS while git
/// answers the physical one, so paths only compare after resolving.
fn resolved(path: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap()
}

/// With no branch there is no git work: the pane runs in the folder the caller named,
/// else in the source as given - a subfolder of a checkout stays that subfolder, and is
/// not swapped for the repository root the way a checkout request resolves it.
#[test]
fn an_agent_with_no_branch_runs_where_it_was_asked_and_never_at_the_repository_root() {
    let repository = repository();
    let subdirectory = repository.path().join("src/nested");
    std::fs::create_dir_all(&subdirectory).unwrap();
    let elsewhere = repository.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();

    assert_eq!(
        agent_folder_reusing(GitCheckout::Current, None, subdirectory.clone()).unwrap(),
        subdirectory
    );
    assert_eq!(
        agent_folder_reusing(
            GitCheckout::Current,
            Some(elsewhere.clone()),
            subdirectory.clone()
        )
        .unwrap(),
        elsewhere
    );
    // A branch is git work in the repository, resolved from the subfolder to its root,
    // and the pane lands in what it makes - `cwd` says nothing there.
    let checkout = GitCheckout::NewBranch {
        branch: "topic".to_owned(),
        base: "main".to_owned(),
    };
    let switched = agent_folder_reusing(checkout, Some(elsewhere), subdirectory).unwrap();
    assert_eq!(resolved(&switched), resolved(repository.path()));
}

#[test]
fn a_worktree_request_from_inside_a_worktree_anchors_to_the_primary() {
    let repository = repository();
    let first = worktree(repository.path(), "first", "first");
    let cwd = reusing_checkout_in(
        first.clone(),
        GitCheckout::NewWorktree {
            branch: "second".to_owned(),
            base: "main".to_owned(),
            path: PathBuf::from(".worktrees/second"),
        },
    )
    .unwrap();
    // Checked before the equality, whose expected path does not exist when this
    // regresses — a missing-path panic would hide what actually went wrong.
    assert!(
        !resolved(&cwd).starts_with(resolved(&first)),
        "{cwd:?} must not be nested inside {first:?}"
    );
    assert_eq!(
        resolved(&cwd),
        resolved(&repository.path().join(".worktrees/second")),
        "the second worktree is a sibling of the first, not a child of it"
    );
    assert!(std::fs::read_to_string(cwd.join(".git"))
        .unwrap()
        .starts_with("gitdir:"));
}

#[test]
fn an_absolute_worktree_path_is_honoured_from_inside_a_worktree() {
    let repository = repository();
    let first = worktree(repository.path(), "first", "first");
    let target = repository.path().join("elsewhere/second");
    let cwd = reusing_checkout_in(
        first,
        GitCheckout::NewWorktree {
            branch: "second".to_owned(),
            base: "main".to_owned(),
            path: target.clone(),
        },
    )
    .unwrap();
    assert_eq!(cwd, target);
    assert!(std::fs::read_to_string(target.join(".git"))
        .unwrap()
        .starts_with("gitdir:"));
}

#[test]
fn branch_only_switches_the_current_checkout() {
    let repository = repository();
    reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewBranch {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
        },
    )
    .unwrap();
    let branch = process::Command::new("git")
        .arg("-C")
        .arg(repository.path())
        .args(["branch", "--show-current"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&branch.stdout).trim(), "topic");
}

/// The branch a checkout is on, or `None` when it is detached.
fn branch_of(worktree: &std::path::Path) -> Option<String> {
    let output = process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["branch", "--show-current"])
        .output()
        .unwrap();
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!branch.is_empty()).then_some(branch)
}

/// Create a local branch without checking it out anywhere.
fn branch(primary: &std::path::Path, name: &str) {
    assert!(process::Command::new("git")
        .arg("-C")
        .arg(primary)
        .args(["branch", name])
        .status()
        .unwrap()
        .success());
}

/// Git lists a linked worktree until it is pruned, even when its folder is gone. An agent cannot
/// work in that folder, so the request fails and says how to continue. The entry stays: the folder
/// can be on a drive that is not mounted now.
#[test]
fn a_listed_worktree_whose_folder_is_gone_is_not_reused() {
    let repository = repository();
    let gone = worktree(repository.path(), "topic", "topic");
    std::fs::remove_dir_all(&gone).unwrap();
    let new_worktree = |branch: &str, path: &str| GitCheckout::NewWorktree {
        branch: branch.to_owned(),
        base: "main".to_owned(),
        path: path.into(),
    };
    for (request, checkout) in [
        ("the folder", new_worktree("other", gone.to_str().unwrap())),
        (
            "the branch, in a new worktree",
            new_worktree("topic", ".worktrees/elsewhere"),
        ),
        (
            "the branch, in this checkout",
            GitCheckout::NewBranch {
                branch: "topic".to_owned(),
                base: "main".to_owned(),
            },
        ),
    ] {
        for guard in [WorktreeGuard::Waived, WorktreeGuard::Required] {
            let error = prepare_git_checkout_in(
                repository.path().to_owned(),
                checkout.clone(),
                true,
                guard,
            )
            .map(|prepared| prepared.path)
            .expect_err(request);
            assert!(error.contains(".worktrees/topic"), "{request}: {error}");
            // As much as the New Agent dialog shows.
            let shown: String = error.chars().take(58).collect();
            for part in ["worktree missing", "restore it", "`git worktree prune`"] {
                assert!(shown.contains(part), "{request}: {shown}");
            }
        }
    }
    let listed = process::Command::new("git")
        .arg("-C")
        .arg(repository.path())
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("branch refs/heads/topic"));
    assert!(!super::agent_launch::branch_exists(
        repository.path(),
        "other"
    ));
}

/// Git lists physical paths. A missing folder cannot be resolved, but its parent can.
#[test]
fn a_missing_worktree_is_found_through_a_symlinked_parent() {
    let repository = repository();
    let gone = worktree(repository.path(), "topic", "topic");
    std::fs::remove_dir_all(&gone).unwrap();
    let link = repository.path().join("link");
    std::os::unix::fs::symlink(gone.parent().unwrap(), &link).unwrap();
    let request = |path: PathBuf| {
        reusing_checkout_in(
            repository.path().to_owned(),
            GitCheckout::NewWorktree {
                branch: "other".to_owned(),
                base: "main".to_owned(),
                path,
            },
        )
    };
    let error = request(link.join("topic")).unwrap_err();
    assert!(error.contains("git worktree prune"), "{error}");
    // A free name beside it is still a new worktree.
    let made = request(link.join("free")).unwrap();
    assert!(made.join(".git").is_file());
}

/// With `--separate-git-dir`, Git names the metadata folder as the primary checkout when it is
/// asked from a linked worktree. That folder is there, and pruning would not help.
#[test]
fn a_primary_checkout_with_separate_git_metadata_is_not_called_a_missing_worktree() {
    let repository = repository();
    let external = tempfile::tempdir().unwrap();
    let metadata = external.path().join("metadata");
    assert!(process::Command::new("git")
        .arg("-C")
        .arg(repository.path())
        .args(["init", "-q", "--separate-git-dir"])
        .arg(&metadata)
        .status()
        .unwrap()
        .success());
    let linked = worktree(repository.path(), "topic", "topic");
    let request = |source: &std::path::Path| {
        reusing_checkout_in(
            source.to_owned(),
            GitCheckout::NewBranch {
                branch: "main".to_owned(),
                base: "topic".to_owned(),
            },
        )
    };
    let error = request(&linked).unwrap_err();
    assert!(
        error.starts_with("start the agent from the primary checkout; "),
        "{error}"
    );
    assert!(!error.contains("prune"), "{error}");
    let found = request(repository.path()).unwrap();
    assert_eq!(resolved(&found), resolved(repository.path()));
}

/// The point of the whole reuse path: an agent asked for where work already
/// is, rather than an error saying it is already there.
#[test]
fn a_worktree_that_already_exists_at_the_path_is_reused_as_it_stands() {
    let repository = repository();
    let existing = worktree(repository.path(), "topic", "topic");
    let prepared = prepare_git_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewWorktree {
            // Neither the branch nor the base the worktree was made with:
            // the folder is the request, and it is used as it stands.
            branch: "other".to_owned(),
            base: "main".to_owned(),
            path: PathBuf::from(".worktrees/topic"),
        },
        true,
        WorktreeGuard::Waived,
    )
    .unwrap();
    assert_eq!(resolved(&prepared.path), resolved(&existing));
    // The branch the folder holds, not the one that was asked for and not used:
    // that is what the agent is reported as sitting on.
    assert_eq!(prepared.branch.as_deref(), Some("topic"));
    assert_eq!(branch_of(&existing).as_deref(), Some("topic"));
    // Nothing was created for the branch that was asked for and not used.
    assert!(!branch_exists(repository.path(), "other"));
}

#[test]
fn triage_prompts_follow_each_actual_worktree_outcome() {
    use yinz_agent_runtime::launch::plan;

    let first = repository();
    let second = repository();
    let mut spec = AgentSpawnSpec {
        kind: Some("claude".into()),
        model: Some("opus".into()),
        branch: Some("issue-2180".into()),
        reuse: Some(true),
        prompt: Some("triage issue 2180".into()),
        reuse_prompt: Some("resume issue 2180".into()),
        ..Default::default()
    };
    let prepare = |root: &std::path::Path, spec: &AgentSpawnSpec| {
        let (_, checkout) = plan(spec).unwrap();
        prepare_git_checkout_in(root.to_owned(), checkout, true, WorktreeGuard::Required).unwrap()
    };
    // A branch without a checkout is still a new worktree.
    branch(first.path(), "issue-2180");
    let new = prepare(first.path(), &spec);
    assert!(!new.reused_worktree);
    assert_eq!(
        new.agent_command(&spec, plan).unwrap().args.last().unwrap(),
        "triage issue 2180"
    );
    let reused = prepare(first.path(), &spec);
    let other_new = prepare(second.path(), &spec);
    assert!(reused.reused_worktree);
    assert!(!other_new.reused_worktree);
    assert_eq!(
        reused
            .agent_command(&spec, plan)
            .unwrap()
            .args
            .last()
            .unwrap(),
        "resume issue 2180"
    );
    assert_eq!(
        other_new
            .agent_command(&spec, plan)
            .unwrap()
            .args
            .last()
            .unwrap(),
        "triage issue 2180"
    );
    // Branch lookup at a different path is reuse too.
    spec.worktree_dir = Some("elsewhere".into());
    let moved = prepare(first.path(), &spec);
    assert!(moved.reused_worktree);
    assert_eq!(moved.path, reused.path);
    assert_eq!(
        moved
            .agent_command(&spec, plan)
            .unwrap()
            .args
            .last()
            .unwrap(),
        "resume issue 2180"
    );
    spec.reuse_prompt = None;
    assert_eq!(
        moved
            .agent_command(&spec, plan)
            .unwrap()
            .args
            .last()
            .unwrap(),
        "triage issue 2180"
    );
}

/// Git allows one checkout of a branch at a time, so the worktree holding it
/// is the only place an agent can work on it.
#[test]
fn a_branch_checked_out_elsewhere_answers_with_that_worktree() {
    let repository = repository();
    let existing = worktree(repository.path(), "first", "topic");
    let cwd = reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewWorktree {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
            // A path of its own, which is not where the branch turned out to
            // live.
            path: PathBuf::from(".worktrees/second"),
        },
    )
    .unwrap();
    assert_eq!(resolved(&cwd), resolved(&existing));
    assert!(!repository.path().join(".worktrees/second").exists());
}

#[test]
fn an_existing_branch_gets_a_worktree_without_being_recreated() {
    let repository = repository();
    branch(repository.path(), "topic");
    let cwd = reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewWorktree {
            branch: "topic".to_owned(),
            // Not a branch at all: an existing branch has its own history,
            // so the base is never consulted.
            base: "no-such-base".to_owned(),
            path: PathBuf::from(".worktrees/topic"),
        },
    )
    .unwrap();
    assert_eq!(
        resolved(&cwd),
        resolved(&repository.path().join(".worktrees/topic"))
    );
    assert_eq!(branch_of(&cwd).as_deref(), Some("topic"));
}

#[test]
fn an_existing_branch_is_switched_to_rather_than_recreated() {
    let repository = repository();
    branch(repository.path(), "topic");
    let cwd = reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewBranch {
            branch: "topic".to_owned(),
            base: "no-such-base".to_owned(),
        },
    )
    .unwrap();
    assert_eq!(resolved(&cwd), resolved(repository.path()));
    assert_eq!(branch_of(repository.path()).as_deref(), Some("topic"));
}

#[test]
fn a_branch_request_for_a_branch_held_elsewhere_answers_with_that_worktree() {
    let repository = repository();
    let existing = worktree(repository.path(), "first", "topic");
    let cwd = reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewBranch {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
        },
    )
    .unwrap();
    assert_eq!(resolved(&cwd), resolved(&existing));
    // The checkout the request came from was left where it was.
    assert_eq!(branch_of(repository.path()).as_deref(), Some("main"));
}

/// A folder in the way that is not a worktree is a real clash, and still one
/// git gets to report.
#[test]
fn a_path_that_is_not_a_worktree_still_fails() {
    let repository = repository();
    let occupied = repository.path().join(".worktrees/topic");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("file"), "content").unwrap();
    let error = reusing_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewWorktree {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
            path: PathBuf::from(".worktrees/topic"),
        },
    )
    .unwrap_err();
    assert!(
        error.starts_with("git could not create the worktree"),
        "{error}"
    );
}

/// Without reuse, a name already taken is stepped around rather than joined - and
/// the worktree is renamed with its branch, because a worktree is named after the
/// branch it holds and that is the whole of 116.
#[test]
fn a_taken_name_is_cut_afresh_with_the_worktree_renamed_to_match() {
    let repository = repository();
    let request = || GitCheckout::NewWorktree {
        branch: "topic".to_owned(),
        base: "main".to_owned(),
        path: PathBuf::from(".worktrees/topic"),
    };
    let first = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(first.branch.as_deref(), Some("topic"));
    assert_eq!(
        resolved(&first.path),
        resolved(&repository.path().join(".worktrees/topic"))
    );

    let second = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(second.branch.as_deref(), Some("topic-2"));
    assert_eq!(
        resolved(&second.path),
        resolved(&repository.path().join(".worktrees/topic-2"))
    );
    let third = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(third.branch.as_deref(), Some("topic-3"));

    // Reuse is the other answer to the same request: the first worktree, as it stands.
    let reused = reusing_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(resolved(&reused), resolved(&first.path));
}

/// A folder in the way that is not a worktree is a hard failure under reuse (above);
/// without it there is nothing to reuse and everything to step around, so the name
/// moves on instead.
#[test]
fn a_folder_in_the_way_is_stepped_around_rather_than_failed_without_reuse() {
    let repository = repository();
    let occupied = repository.path().join(".worktrees/topic");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("file"), "content").unwrap();
    let prepared = cutting_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewWorktree {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
            path: PathBuf::from(".worktrees/topic"),
        },
    )
    .unwrap();
    assert_eq!(prepared.branch.as_deref(), Some("topic-2"));
}

/// The branch-only shape says the same thing: an existing `topic` is not joined, and
/// the checkout moves to the next free name.
#[test]
fn a_branch_without_reuse_is_cut_afresh_rather_than_switched_to() {
    let repository = repository();
    let request = || GitCheckout::NewBranch {
        branch: "topic".to_owned(),
        base: "main".to_owned(),
    };
    let first = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(first.branch.as_deref(), Some("topic"));
    let second = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(second.branch.as_deref(), Some("topic-2"));
    assert_eq!(branch_of(repository.path()).as_deref(), Some("topic-2"));
}

/// A branch with a `/` in it is laid out as folders, and the folder it asks for is the
/// one `launch::worktree_path_in` planned and the confirmation promised - not a level
/// deeper. The suffix a collision cuts goes on the branch and on that folder's last
/// component together.
#[test]
fn a_branch_with_a_slash_keeps_the_worktree_path_it_was_planned_with() {
    let repository = repository();
    let request = || GitCheckout::NewWorktree {
        branch: "feature/foo".to_owned(),
        base: "main".to_owned(),
        path: PathBuf::from(".worktrees/feature/foo"),
    };
    let first = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(first.branch.as_deref(), Some("feature/foo"));
    assert_eq!(
        resolved(&first.path),
        resolved(&repository.path().join(".worktrees/feature/foo"))
    );

    let second = cutting_checkout_in(repository.path().to_owned(), request()).unwrap();
    assert_eq!(second.branch.as_deref(), Some("feature/foo-2"));
    assert_eq!(
        resolved(&second.path),
        resolved(&repository.path().join(".worktrees/feature/foo-2"))
    );
}

/// The guard is asked *before* the git work, not of the folder it produced: a refusal
/// that had already switched the user's checkout onto a new branch would leave them
/// worse off than the spawn they asked for.
#[test]
fn a_refused_branch_leaves_the_checkout_where_it_was() {
    let repository = repository();
    let error = prepare_git_checkout_in(
        repository.path().to_owned(),
        GitCheckout::NewBranch {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
        },
        false,
        WorktreeGuard::Required,
    )
    .unwrap_err();
    assert!(error.contains("is not a linked git worktree"), "{error}");
    assert_eq!(branch_of(repository.path()).as_deref(), Some("main"));
    assert!(!branch_exists(repository.path(), "topic"));
}

/// The guard is about the destination rather than the spec: the same request from
/// inside a linked worktree moves that worktree, and is allowed.
#[test]
fn a_branch_cut_inside_a_linked_worktree_passes_the_guard() {
    let repository = repository();
    let linked = worktree(repository.path(), "other", "other");
    let prepared = prepare_git_checkout_in(
        linked.clone(),
        GitCheckout::NewBranch {
            branch: "topic".to_owned(),
            base: "main".to_owned(),
        },
        false,
        WorktreeGuard::Required,
    )
    .unwrap();
    assert_eq!(prepared.branch.as_deref(), Some("topic"));
    assert_eq!(resolved(&prepared.path), resolved(&linked));
    assert_eq!(branch_of(&linked).as_deref(), Some("topic"));
    // The primary checkout was not touched.
    assert_eq!(branch_of(repository.path()).as_deref(), Some("main"));
}

/// The no-git-work shapes are guarded too - a spawn with no branch is the case the
/// guard was written for - and `agent_folder` owns that check for the folder it is
/// handed as much as for the repository root.
#[test]
fn a_folder_that_is_no_linked_worktree_is_refused_without_git_work() {
    let repository = repository();
    let error = agent_folder(
        GitCheckout::Current,
        None,
        repository.path().to_owned(),
        false,
        WorktreeGuard::Required,
    )
    .unwrap_err();
    assert!(error.contains("is not a linked git worktree"), "{error}");
    let outside = tempfile::tempdir().unwrap();
    let error = agent_folder(
        GitCheckout::Current,
        Some(outside.path().to_owned()),
        repository.path().to_owned(),
        false,
        WorktreeGuard::Required,
    )
    .unwrap_err();
    assert!(error.contains("is not a linked git worktree"), "{error}");
    // And a linked worktree is what it asks for.
    let linked = worktree(repository.path(), "topic", "topic");
    let prepared = agent_folder(
        GitCheckout::Current,
        Some(linked.clone()),
        repository.path().to_owned(),
        false,
        WorktreeGuard::Required,
    )
    .unwrap();
    assert_eq!(prepared.path, linked);
}

/// What the guard in `spawn_agent` asks of a folder before an agent is left in it.
#[test]
fn only_a_linked_checkout_is_a_linked_worktree() {
    let repository = repository();
    assert!(!linked_worktree(repository.path()).unwrap());
    let linked = worktree(repository.path(), "topic", "topic");
    assert!(linked_worktree(&linked).unwrap());
    // A subfolder of one is inside it, and answers for it.
    let nested = linked.join("src");
    std::fs::create_dir_all(&nested).unwrap();
    assert!(linked_worktree(&nested).unwrap());
    // A folder that is no repository at all is not a worktree either, and saying so
    // is the answer rather than an error: that spawn is one the caller must own.
    let outside = tempfile::tempdir().unwrap();
    assert!(!linked_worktree(outside.path()).unwrap());
}

#[test]
fn the_porcelain_listing_reads_a_path_and_a_branch_per_checkout() {
    let worktrees = parse_worktrees(
        b"worktree /work/repo\0HEAD abcd\0branch refs/heads/main\0\
         \0worktree /work/repo/.worktrees/topic\0HEAD ef01\0branch refs/heads/topic\0\
         \0worktree /work/detached\0HEAD 2345\0detached\0",
    );
    let read: Vec<_> = worktrees
        .iter()
        .map(|worktree| (worktree.path.clone(), worktree.branch.clone()))
        .collect();
    assert_eq!(
        read,
        [
            (PathBuf::from("/work/repo"), Some("main".to_owned())),
            (
                PathBuf::from("/work/repo/.worktrees/topic"),
                Some("topic".to_owned())
            ),
            (PathBuf::from("/work/detached"), None),
        ]
    );
}

#[test]
fn prerelease_update_is_permission_gated_and_routes_the_acting_client() {
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    let mut env = crate::test_env::test_env();
    let (sender, server) = unbounded();
    env.senders.to_server = Some(SenderWithContext::new(sender));
    let command = PluginCommand::UpdateYinzPrerelease;
    assert_eq!(
        check_command_permission(&env, &command),
        (PermissionStatus::Denied, Some(PermissionType::RunCommands))
    );
    run_plugin_command(&mut env, command.clone()).unwrap();
    assert!(server.try_recv().is_err());
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    run_plugin_command(&mut env, command).unwrap();
    assert!(matches!(server.try_recv().unwrap().0,
        ServerInstruction::StartPrereleaseSessionUpdate(client) if client == env.client_id));
}

#[test]
fn pane_metadata_in_focus_replies_requires_read_application_state() {
    use yinz_bus::screen::ScreenInstruction;
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::pane_tabs::*;
    let mut env = crate::test_env::test_env();
    let (tx, screen) = unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    let id = PaneTabsId(7);
    let command = PaneTabsCommand::Focus { id, bar: true };
    let worker = std::thread::spawn(move || {
        let info = PaneTabsInfo {
            id,
            active: 0,
            pane_id: PaneId::Plugin(PluginId::new(1)),
            bar_focused: vec![],
            overlay_group: false,
            tabs: [Some(PluginId::new(1)), None]
                .map(|plugin_id| PaneTabInfo {
                    plugin_id,
                    terminal_id: None,
                    state: PaneTabLoadState::default(),
                    descriptor: PaneTabDescriptor {
                        label: "Files".into(),
                        location: "yinz:strider".into(),
                        metadata: [
                            ("issue".into(), 42.into()),
                            ("literal".into(), serde_json::json!({"$yinz-bytes":"AID/"})),
                        ]
                        .into(),
                        configuration: Default::default(),
                        initial_cwd: None,
                    },
                })
                .to_vec(),
        };
        for _ in 0..2 {
            let (
                ScreenInstruction::PaneTabs {
                    command:
                        PaneTabsCommand::Focus {
                            id: focused,
                            bar: true,
                        },
                    response,
                    ..
                },
                _,
            ) = screen
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
            else {
                panic!("expected focus request")
            };
            assert_eq!(focused, id);
            response.send(Ok(Some(info.clone()))).unwrap();
        }
    });
    for read in [false, true] {
        let mut grants = HashSet::from([PermissionType::ChangeApplicationState]);
        if read {
            grants.insert(PermissionType::ReadApplicationState);
        }
        *env.permissions.lock().unwrap() = Some(grants);
        let reply = run_plugin_command(&mut env, PluginCommand::PaneTabs(command.clone()))
            .unwrap()
            .expect_json();
        for slot in reply["tabs"].as_array().unwrap() {
            assert_eq!(
                slot["descriptor"].get("metadata").cloned(),
                read.then(|| serde_json::json!({"issue": 42,"literal":{"$yinz-bytes":"AID/"}}))
            );
        }
    }
    worker.join().unwrap();
}

#[test]
fn manifest_location_synchronous_grant_uses_selected_identity() {
    let mut env = crate::test_env::test_env();
    let root = tempfile::tempdir().unwrap();
    let manifest = root.path().join("plugin.kdl");
    fs::write(&manifest, "runner \"exec\"\ncommand \"demo\"\n").unwrap();
    let config = |path: &Path| {
        let run =
            yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
                .unwrap();
        yinz_config::plugins::PluginConfig::from_run_plugin(&run).unwrap()
    };
    fs::create_dir_all(env.paths.permissions_cache().parent().unwrap()).unwrap();
    let mut cache = yinz_config::permission::PermissionCache::from_path(
        env.paths.permissions_cache().to_owned(),
    );
    cache.grant(
        config(root.path()).local_manifest_key().unwrap(),
        vec![PermissionType::ReadFiles],
    );
    cache.write_to_file().unwrap();
    env.plugin_config = config(&manifest);
    env.resolved_source_path = Some(root.path().join("unrelated.scm"));
    super::request_permission(&env, vec![PermissionType::ReadFiles]).unwrap();
    assert!(env
        .permissions
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains(&PermissionType::ReadFiles));
}

#[test]
fn retired_plugin_tests_refuse_once_for_the_requesting_instance() {
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::data::Event;

    let mut env = crate::test_env::test_env();
    env.generation = Some(42);
    env.client_id = crate::ClientId::new(7);
    let (sender, events) = unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(sender));
    let test = |id: &str| PluginCommand::TestPlugin {
        name: "peer".into(),
        options: Default::default(),
        request_id: id.into(),
    };
    let long = "x".repeat(257);
    for (command, id, reason) in [
        (test("start"), "start", "plugin.kdl"),
        (
            PluginCommand::CancelPluginTest("unknown".into()),
            "unknown",
            "plugin.kdl",
        ),
        (test(""), "", "1 to 256 bytes"),
        (
            PluginCommand::CancelPluginTest(long.clone()),
            long.as_str(),
            "1 to 256 bytes",
        ),
    ] {
        *env.permissions.lock().unwrap() = None;
        assert_eq!(
            check_command_permission(&env, &command),
            (
                PermissionStatus::Denied,
                Some(PermissionType::AuthorPlugins)
            )
        );
        run_plugin_command(&mut env, command.clone()).unwrap();
        assert!(events.is_empty());

        *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::AuthorPlugins]));
        run_plugin_command(&mut env, command).unwrap();
        let crate::PluginInstruction::PluginEvent(
            plugin,
            client,
            generation,
            Event::CustomMessage(key, payload),
        ) = events.try_recv().unwrap().0
        else {
            panic!("expected a test refusal")
        };
        assert_eq!(
            (plugin, client, Some(generation)),
            (env.plugin_id, env.client_id, env.generation)
        );
        assert_eq!(key, format!("__yinz_plugin_test:{id}"));
        let result: Result<yinz_types::authoring::PluginTestReport, String> =
            serde_json::from_str(&payload).unwrap();
        assert!(result.unwrap_err().contains(reason));
        assert!(events.is_empty());
    }
}

fn close_guard_command() -> PluginCommand {
    PluginCommand::SetPaneCloseGuard {
        pane_id: TerminalId::new(7),
        reason: Some("busy".into()),
    }
}

#[test]
fn close_guard_needs_change_application_state() {
    use yinz_bus::screen::ScreenInstruction;
    let mut env = crate::test_env::test_env();
    let (to_screen, screen) = yinz_runtime::channels::unbounded();
    env.senders.to_screen = Some(yinz_runtime::channels::SenderWithContext::new(to_screen));
    env.generation = Some(5);

    assert_eq!(
        check_command_permission(&env, &close_guard_command()),
        (
            PermissionStatus::Denied,
            Some(PermissionType::ChangeApplicationState)
        )
    );
    // Like other commands that reply `null`, a denied one is logged and does nothing.
    let _denied = run_plugin_command(&mut env, close_guard_command());
    assert!(screen.try_recv().is_err());

    *env.permissions.lock().unwrap() =
        Some(HashSet::from([PermissionType::ChangeApplicationState]));
    let reply = run_plugin_command(&mut env, close_guard_command()).unwrap();

    assert!(reply.expect_json().is_null());
    let (sent, _) = screen.try_recv().unwrap();
    assert!(
        matches!(
            &sent,
            ScreenInstruction::SetPaneCloseGuard { plugin_id, generation: 5, pane_id, reason }
                if *plugin_id == env.plugin_id
                    && *pane_id == TerminalId::new(7)
                    && reason.as_deref() == Some("busy")
        ),
        "{sent:?}"
    );
}

#[test]
fn close_guard_of_a_worker_belongs_to_its_parent() {
    use yinz_bus::screen::ScreenInstruction;
    let mut env = crate::test_env::test_env();
    let (to_screen, screen) = yinz_runtime::channels::unbounded();
    env.senders.to_screen = Some(yinz_runtime::channels::SenderWithContext::new(to_screen));
    env.generation = Some(9);
    env.workers = Some(std::sync::Arc::new(crate::background_worker::Workers::new(
        4,
    )));
    *env.permissions.lock().unwrap() =
        Some(HashSet::from([PermissionType::ChangeApplicationState]));

    run_plugin_command(&mut env, close_guard_command()).unwrap();

    let (sent, _) = screen.try_recv().unwrap();
    assert!(
        matches!(
            sent,
            ScreenInstruction::SetPaneCloseGuard { generation: 4, .. }
        ),
        "{sent:?}"
    );
}
