use super::*;
use std::time::{Duration, Instant};
use yinz_test_support::Watched;

const WAIT: Duration = Duration::from_secs(30);

struct Watching {
    main: PathBuf,
    runtime: tokio::runtime::Runtime,
    task: tokio::task::JoinHandle<()>,
    changes: Watched<Vec<Publication>>,
    main_lost: Watched<bool>,
}

struct Publication {
    config: Config,
    requires_live_reload: bool,
    unchanged_managed_revision: Option<ManagedConfigRevision>,
    at: Instant,
}

impl Watching {
    // Truncating the live file would briefly publish a valid empty configuration.
    fn publish(&self, contents: &str) {
        use std::io::Write;
        let mut staged = tempfile::NamedTempFile::new_in(self.main.parent().unwrap()).unwrap();
        staged.write_all(contents.as_bytes()).unwrap();
        staged.persist(&self.main).unwrap();
    }

    fn start(main: PathBuf, config_dir: PathBuf) -> Self {
        Self::start_with_main_read(main, config_dir, |_| {})
    }

    fn start_with_main_read(
        main: PathBuf,
        config_dir: PathBuf,
        on_main_read: impl Fn(&str) + Send + 'static,
    ) -> Self {
        Self::start_with_dirs(
            main,
            ConfigWatchDirs::Session {
                config_dir: Some(config_dir),
                search: ConfigSearch::empty(),
            },
            on_main_read,
        )
    }

    fn start_with_dirs(
        main: PathBuf,
        dirs: ConfigWatchDirs,
        on_main_read: impl Fn(&str) + Send + 'static,
    ) -> Self {
        Self::start_seeded(main, dirs, None, on_main_read)
    }
    fn start_seeded(
        main: PathBuf,
        dirs: ConfigWatchDirs,
        seed: Option<Option<DiskConfigObservation>>,
        on_main_read: impl Fn(&str) + Send + 'static,
    ) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let changes = Watched::new(Vec::new());
        let received = changes.clone();
        let ready = Watched::new(false);
        let registered = ready.clone();
        let main_lost = Watched::new(false);
        let lost = main_lost.clone();
        let watched = main.clone();
        let task = runtime.spawn(async move {
            watch_config_file_changes_inner(
                WatchMain::Session(watched),
                dirs,
                seed,
                move |config| {
                    received.lock().push(Publication {
                        config: config.config,
                        requires_live_reload: config.requires_live_reload,
                        unchanged_managed_revision: config.unchanged_managed_revision,
                        at: Instant::now(),
                    });
                    async { DiskConfigDelivery::Accepted }
                },
                move || *registered.lock() = true,
                move || *lost.lock() = true,
                on_main_read,
            )
            .await;
        });
        // Construct the guard before waiting, so a readiness timeout also cleans up.
        let watching = Self {
            main,
            runtime,
            task,
            changes,
            main_lost,
        };
        ready.wait_until("main-file watch registration", WAIT, |ready| {
            ready.then_some(())
        });
        watching
    }

    fn expect(&self, ligatures: Option<bool>, padding: f32, opacity: Option<f32>) {
        self.changes.wait_until_described(
            &format!("reloaded drop-in content: ligatures={ligatures:?}, padding={padding}, opacity={opacity:?}"),
            WAIT,
            |changes| {
                let terminal = &changes.last()?.config.terminal;
                (terminal.font_ligatures == ligatures
                    && terminal.padding == Some(padding)
                    && terminal.opacity == opacity)
                    .then_some(())
            },
            |changes| format!("{:?}", changes.last().map(|change| &change.config.terminal)),
        );
    }

    fn clear(&self) {
        self.changes.lock().clear();
    }

    fn expect_underline(&self, offset: i32, thickness: i32) {
        self.changes.wait_until_described(
            "effective underline metrics after saved reload",
            WAIT,
            |loaded| {
                let terminal = &loaded.last()?.config.terminal;
                ((terminal.underline_offset, terminal.underline_thickness)
                    == (Some(offset), Some(thickness)))
                    .then_some(())
            },
            |changes| format!("{:?}", changes.last().map(|change| &change.config.terminal)),
        );
    }
}

#[test]
fn named_main_reload_preserves_repository_base_and_discovers_new_drop_ins() {
    use yinz_types::input::layout::RunPluginLocation;
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let main = project.join("config.kdl");
    let text = r#"plugins { local repo="./tools" entrypoint="plugin.kdl"; }"#;
    std::fs::write(&main, text).unwrap();
    let home = root.path().join("home");
    let search = ConfigSearch::new(
        Some(home.clone()),
        root.path().join("platform"),
        root.path().join("system"),
    );
    let (initial, choice) = Config::select_named_config(Some(&main), None, &search).unwrap();
    let location = &initial.plugins.aliases["local"].location;
    let RunPluginLocation::Git(plugin) = location else {
        panic!("expected local repository")
    };
    assert_eq!(Path::new(&plugin.repo), project.join("tools"));
    let watcher = Watching::start_with_dirs(main.clone(), ConfigWatchDirs::Named(choice), |_| {});
    let expect_mouse_mode = |value| {
        watcher
            .changes
            .wait_until("published mouse mode", WAIT, |changes| {
                let config = &changes.last()?.config;
                (config.options.mouse_mode == Some(value)).then(|| {
                    assert_eq!(&config.plugins.aliases["local"].location, location);
                })
            });
    };
    std::fs::write(&main, format!("{text}\nmouse_mode false")).unwrap();
    expect_mouse_mode(false);
    assert!(!home.exists());
    watcher.clear();
    let overlays = home.join("config.d");
    std::fs::create_dir_all(&overlays).unwrap();
    std::fs::write(overlays.join("user.kdl"), "mouse_mode true").unwrap();
    expect_mouse_mode(true);
}

fn watch_site_backed_first_run(home: &Path, site: &Path) -> (Config, Watching) {
    use std::fs;

    let search = ConfigSearch::new(
        Some(home.to_owned()),
        home.with_file_name("platform"),
        site.to_owned(),
    );
    let (initial, choice) = Config::select_named_config(None, None, &search).unwrap();
    assert_eq!(choice.site_dir(), Some(site));
    fs::create_dir(home).unwrap();
    let main = home.join("config.kdl");
    fs::write(&main, FIRST_RUN_CONFIG).unwrap();
    let watcher = Watching::start_with_dirs(main, ConfigWatchDirs::Named(choice), |_| {});
    (initial, watcher)
}

#[test]
fn named_first_run_watcher_publishes_site_and_user_layers_together() {
    use std::fs;
    use yinz_types::data::InputMode;
    use yinz_types::input::layout::RunPluginLocation;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let site = root.path().join("system");
    let site_overlays = site.join("config.d");
    fs::create_dir_all(&site_overlays).unwrap();
    fs::create_dir(site.join("layouts")).unwrap();
    let layout = |padding| {
        format!(
            "layout {{ pane; }}\nterminal {{ padding {padding}; }}\nplugins {{ layout_local repo=\"./tools\" entrypoint=\"plugin.kdl\"; }}"
        )
    };
    fs::write(site.join("layouts/siteboard.kdl"), layout(2)).unwrap();
    let site_file = site_overlays.join("site.kdl");
    let site_settings = |mouse| {
        format!("mouse_mode {mouse}\ndefault_mode \"normal\"\ndefault_layout \"siteboard\"")
    };
    fs::write(&site_file, site_settings(false)).unwrap();
    let (initial, watcher) = watch_site_backed_first_run(&home, &site);
    assert_eq!(initial.options.mouse_mode, Some(false));

    Config::write_managed_fragment(&home.join("config.d"), r#"default_mode "locked""#).unwrap();
    let expect_publication = |mouse, padding, base: &Path| {
        watcher.changes.wait_until(
            "site settings, per-user preset, and selected layout published",
            WAIT,
            |changes| {
                let change = changes.last()?;
                (change.requires_live_reload
                    && change.config.options.mouse_mode == Some(mouse)
                    && change.config.options.default_mode == Some(InputMode::Locked)
                    && change.config.terminal.padding == Some(padding))
                .then(|| {
                    let location = &change.config.plugins.aliases["layout_local"].location;
                    let RunPluginLocation::Git(plugin) = location else {
                        panic!("expected local repository")
                    };
                    assert_eq!(Path::new(&plugin.repo), base.join("tools"));
                })
            },
        );
    };
    expect_publication(false, 2.0, &site);
    watcher.clear();
    fs::write(&site_file, site_settings(true)).unwrap();
    expect_publication(true, 2.0, &site);

    fs::create_dir(home.join("layouts")).unwrap();
    fs::write(home.join("layouts/siteboard.kdl"), layout(4)).unwrap();
    // An explicit user selection of the same name changes which directory it resolves in.
    Config::write_managed_fragment(&home.join("config.d"), r#"default_layout "siteboard""#)
        .unwrap();
    expect_publication(true, 4.0, &home);
}

#[test]
fn named_first_run_watcher_reset_keeps_inherited_site_layout() {
    use std::fs;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let site = root.path().join("system");
    fs::create_dir_all(site.join("config.d")).unwrap();
    fs::create_dir(site.join("layouts")).unwrap();
    fs::write(
        site.join("config.d/site.kdl"),
        r#"default_layout "siteboard""#,
    )
    .unwrap();
    fs::write(
        site.join("layouts/siteboard.kdl"),
        "layout { pane; }\nterminal { padding 2; }",
    )
    .unwrap();
    let (_, watcher) = watch_site_backed_first_run(&home, &site);

    fs::create_dir(home.join("config.d")).unwrap();
    fs::write(
        home.join("config.d/user.kdl"),
        "configuration_edits { reset \"default_layout\"; }\nterminal { ligatures false; }",
    )
    .unwrap();
    watcher.expect(Some(false), 2.0, None);
    assert!(!home.join("layouts/siteboard.kdl").exists());
}

#[test]
fn named_first_run_watcher_prefers_user_implicit_default_layout() {
    use std::fs;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let site = root.path().join("system");
    fs::create_dir_all(site.join("layouts")).unwrap();
    fs::write(
        site.join("layouts/default.kdl"),
        "layout { pane; }\nterminal { padding 2; }",
    )
    .unwrap();
    let (_, watcher) = watch_site_backed_first_run(&home, &site);
    let main = home.join("config.kdl");
    fs::write(&main, "terminal { ligatures false; }").unwrap();
    watcher.expect(Some(false), 2.0, None);

    fs::create_dir(home.join("layouts")).unwrap();
    let user_default = home.join("layouts/default.kdl");
    fs::write(&user_default, "layout { pane; }\nterminal { padding 4; }").unwrap();
    fs::write(&main, "terminal { ligatures true; }").unwrap();
    watcher.expect(Some(true), 4.0, None);

    fs::remove_file(user_default).unwrap();
    fs::write(&main, "terminal { ligatures false; }").unwrap();
    watcher.expect(Some(false), 2.0, None);
}

#[test]
fn named_first_run_watcher_uses_user_repository_base_for_layout_dir_override() {
    use std::fs;
    use yinz_types::input::layout::RunPluginLocation;

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let site = root.path().join("system");
    fs::create_dir_all(site.join("config.d")).unwrap();
    fs::create_dir(site.join("layouts")).unwrap();
    fs::write(
        site.join("config.d/site.kdl"),
        r#"default_layout "siteboard"
plugins { from_site repo="./site-tools" entrypoint="plugin.kdl"; }"#,
    )
    .unwrap();
    let layout = |padding| {
        format!(
            "layout {{ pane; }}\nterminal {{ padding {padding}; }}\nplugins {{ from_layout repo=\"./tools\" entrypoint=\"plugin.kdl\"; }}"
        )
    };
    fs::write(site.join("layouts/siteboard.kdl"), layout(2)).unwrap();
    let (_, watcher) = watch_site_backed_first_run(&home, &site);

    let override_dir = home.join("custom-layouts");
    fs::create_dir(&override_dir).unwrap();
    fs::write(override_dir.join("siteboard.kdl"), layout(4)).unwrap();
    fs::create_dir(home.join("config.d")).unwrap();
    fs::write(
        home.join("config.d/user.kdl"),
        format!("layout_dir {:?}", override_dir.to_str().unwrap()),
    )
    .unwrap();
    watcher.expect(None, 4.0, None);
    let changes = watcher.changes.lock();
    let aliases = &changes.last().unwrap().config.plugins.aliases;
    for (alias, expected) in [
        ("from_layout", home.join("tools")),
        ("from_site", site.join("site-tools")),
    ] {
        let RunPluginLocation::Git(plugin) = &aliases[alias].location else {
            panic!("expected a local repository for {alias}");
        };
        assert_eq!(Path::new(&plugin.repo), expected);
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.task.abort();
        // Await cancellation before dropping the runtime. Dropping PollWatcher joins its
        // worker; the runtime also joins its workers, including during assertion unwinding.
        let result = self.runtime.block_on(&mut self.task);
        if !std::thread::panicking() {
            assert!(result.is_ok() || result.is_err_and(|error| error.is_cancelled()));
        }
    }
}

#[test]
fn drop_in_io_errors_reconcile_removed_and_recreated_layers() {
    // Exercise both event orderings independently of what the host watcher emits.
    let root = tempfile::tempdir().unwrap();
    let site = root.path().join("site");
    let user = root.path().join("user");
    std::fs::create_dir(&site).unwrap();
    std::fs::create_dir(&user).unwrap();
    let both = BTreeSet::from([site.clone(), user.clone()]);
    let mut watcher = notify::NullWatcher;
    let mut layers = OverlayWatches::default();
    assert_eq!(
        layers.refresh(&mut watcher, both.clone()),
        Some(both.clone())
    );
    assert!(!layers.invalidate(&[root.path().join("user-other")]));

    // The directory is back before the next probe. Only its registration is stale.
    assert!(layers.invalidate(&[user.join("config.kdl")]));
    assert_eq!(
        layers.refresh(&mut watcher, both.clone()),
        Some(BTreeSet::from([user.clone()]))
    );
    assert_eq!(layers.refresh(&mut watcher, both), None);

    // The backend may also report an error without supplying the removed path.
    std::fs::remove_dir(&user).unwrap();
    assert!(layers.invalidate(&[]));
    let remaining = BTreeSet::from([site]);
    assert_eq!(
        layers.refresh(&mut watcher, remaining.clone()),
        Some(BTreeSet::new())
    );
    assert_eq!(layers.refresh(&mut watcher, remaining), None);
}

#[test]
fn losing_a_drop_in_before_registration_still_reloads_its_removal() {
    let mut layers = OverlayWatches {
        observed: BTreeSet::from([PathBuf::from("config.d")]),
        ..Default::default()
    };
    let mut watcher = notify::NullWatcher;
    assert_eq!(
        layers.refresh(&mut watcher, BTreeSet::new()),
        Some(BTreeSet::new())
    );
    assert_eq!(layers.refresh(&mut watcher, BTreeSet::new()), None);
}

#[test]
fn missing_drop_in_directory_is_discovered_and_reconciled_through_recreation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // The explicit config dir is deliberately different from the main file's parent.
    let config_dir = root.join("settings");
    std::fs::create_dir(&config_dir).unwrap();
    let main = root.join("config.kdl");
    let original = "terminal { padding 2; }\n";
    std::fs::write(&main, original).unwrap();
    let drop_ins = config_dir.join("config.d");
    assert!(!drop_ins.exists());
    assert!(!config_dir.join("themes").exists());
    let watching = Watching::start(main.clone(), config_dir);
    assert!(
        !drop_ins.exists(),
        "readiness must precede directory creation"
    );

    std::fs::create_dir(&drop_ins).unwrap();
    let first = drop_ins.join("10-ligatures.kdl");
    std::fs::write(&first, "terminal { ligatures false; opacity 0.5; }").unwrap();
    watching.expect(Some(false), 2.0, Some(0.5));
    watching.clear();
    let modified = std::fs::metadata(&first).unwrap().modified().unwrap();
    std::fs::write(&first, "terminal { font_ligatures true; opacity 0.6; }").unwrap();
    // Deterministically exercise PollWatcher's coarse-mtime case, even on a slow host.
    std::fs::File::options()
        .write(true)
        .open(&first)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    watching.expect(Some(true), 2.0, Some(0.6));

    watching.clear();
    let last = drop_ins.join("20-last.kdl");
    std::fs::write(&last, "terminal { ligatures false; padding 3; }").unwrap();
    watching.expect(Some(false), 3.0, Some(0.6));
    watching.clear();
    // Invalid fragments are skipped as a whole, including the otherwise valid padding.
    std::fs::write(&last, "terminal { font_ligatures \"false\"; padding 99; }").unwrap();
    watching.expect(Some(true), 2.0, Some(0.6));
    watching.clear();
    std::fs::write(&last, "terminal { font_ligatures false; padding 4; }").unwrap();
    watching.expect(Some(false), 4.0, Some(0.6));

    watching.clear();
    std::fs::remove_dir_all(&drop_ins).unwrap();
    watching.expect(None, 2.0, None);
    watching.clear();
    std::fs::create_dir(&drop_ins).unwrap();
    std::fs::write(&first, "terminal { font_ligatures false; opacity 0.8; }").unwrap();
    watching.expect(Some(false), 2.0, Some(0.8));
    assert_eq!(std::fs::read_to_string(main).unwrap(), original);
}

#[test]
fn immediately_populated_first_drop_in_is_loaded_after_watch_registration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    std::fs::write(&main, "terminal { padding 5; }").unwrap();
    let watching = Watching::start(main, root.clone());
    let drop_ins = root.join("config.d");
    assert!(!drop_ins.exists());
    assert!(!root.join("themes").exists());
    std::fs::create_dir(&drop_ins).unwrap();
    std::fs::write(
        drop_ins.join("20-last.kdl"),
        "terminal { ligatures false; }",
    )
    .unwrap();
    std::fs::write(
        drop_ins.join("10-first.kdl"),
        "terminal { font_ligatures true; opacity 0.7; }",
    )
    .unwrap();
    watching.expect(Some(false), 5.0, Some(0.7));
}

#[test]
fn underline_metrics_managed_writes_reload_and_recover_after_invalid_main_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let drop_ins = root.join("config.d");
    std::fs::create_dir(&drop_ins).unwrap();
    let original = "terminal { underline_offset -2; underline_thickness 1; }";
    std::fs::write(&main, original).unwrap();
    let logs = captured_config_logs();
    let watching = Watching::start(main.clone(), root.clone());
    Config::write_managed_fragment(&drop_ins, "terminal { underline_thickness -2; }").unwrap();
    watching.expect_underline(-2, -2);

    std::fs::write(&main, "terminal { underline_offset 65; }").unwrap();
    Config::write_managed_fragment(&drop_ins, "terminal { underline_offset 0; }").unwrap();
    logs.wait_until(
        "watcher diagnostic for invalid underline offset",
        WAIT,
        |logs| {
            logs.iter()
                .find(|line| {
                    line.contains("Failed to reload config")
                        && line.contains(main.to_str().unwrap())
                        && line.contains("underline_offset")
                        && line.contains("between -64 and 64")
                })
                .map(|_| ())
        },
    );
    assert_eq!(
        watching
            .changes
            .lock()
            .last()
            .unwrap()
            .config
            .terminal
            .underline_offset,
        Some(-2)
    );
    std::fs::write(&main, original).unwrap();
    watching.expect_underline(0, -2);
}

#[test]
fn underline_metrics_managed_write_is_published_when_missing_main_returns() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let drop_ins = root.join("config.d");
    std::fs::create_dir(&drop_ins).unwrap();
    let original = "terminal { underline_offset -2; underline_thickness 1; }";
    std::fs::write(&main, original).unwrap();
    let watching = Watching::start(main.clone(), root);
    Config::write_managed_fragment(&drop_ins, "terminal { underline_thickness 2; }").unwrap();
    watching.expect_underline(-2, 2);

    std::fs::remove_file(&main).unwrap();
    watching
        .main_lost
        .wait_until("watcher unregistered the missing main", WAIT, |lost| {
            lost.then_some(())
        });
    Config::write_managed_fragment(&drop_ins, "terminal { underline_thickness 3; }").unwrap();
    std::fs::write(&main, original).unwrap();
    watching.expect_underline(-2, 3);

    let logs = captured_config_logs();
    *watching.main_lost.lock() = false;
    std::fs::remove_file(&main).unwrap();
    watching.main_lost.wait_until(
        "watcher noticed the second main-file removal",
        WAIT,
        |lost| lost.then_some(()),
    );
    std::fs::write(&main, "terminal { underline_thickness 65; }").unwrap();
    logs.wait_until("watcher rejected the malformed restoration", WAIT, |logs| {
        logs.iter()
            .any(|line| {
                line.contains("Failed to reload config")
                    && line.contains(main.to_str().unwrap())
                    && line.contains("underline_thickness")
            })
            .then_some(())
    });
    Config::write_managed_fragment(&drop_ins, "terminal { underline_thickness 4; }").unwrap();
    std::fs::write(&main, original).unwrap();
    watching.expect_underline(-2, 4);
}

#[cfg(unix)]
#[test]
fn underline_metrics_managed_write_is_published_when_nonregular_main_is_restored() {
    use std::{
        fs,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };

    struct UnblockOnFailure<'a> {
        main: &'a Path,
        restored: &'a Path,
        pipe_alias: &'a Path,
    }

    impl Drop for UnblockOnFailure<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                // Remove the FIFO from the watched path before releasing any blocked
                // open on its old inode. The successful case never opens a writer.
                let _ = fs::rename(self.restored, self.main);
                let _ = nonblocking_open_options().write(true).open(self.pipe_alias);
            }
        }
    }

    for use_symlink in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let main = root.join("config.kdl");
        let drop_ins = root.join("config.d");
        let pipe = root.join("pipe");
        let replacement = root.join("replacement");
        let restored = root.join("restored");
        let original = "terminal { underline_offset -2; underline_thickness 1; }";
        fs::create_dir(&drop_ins).unwrap();
        fs::write(&main, original).unwrap();
        // Restore the very same bytes and mtime. The refused observation must
        // still count as a transition when readable input returns.
        fs::hard_link(&main, &restored).unwrap();
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        if use_symlink {
            symlink(&pipe, &replacement).unwrap();
        } else {
            fs::hard_link(&pipe, &replacement).unwrap();
        }

        let logs = captured_config_logs();
        let watching = Watching::start(main.clone(), root);
        let _unblock = UnblockOnFailure {
            main: &main,
            restored: &restored,
            pipe_alias: &pipe,
        };
        Config::write_managed_fragment(&drop_ins, "terminal { underline_thickness 2; }").unwrap();
        watching.expect_underline(-2, 2);
        fs::rename(&replacement, &main).unwrap();
        logs.wait_until("watcher rejected the nonregular main", WAIT, |logs| {
            logs.iter()
                .any(|line| {
                    line.contains("Failed to reload config")
                        && line.contains(main.to_str().unwrap())
                        && line.contains("not a regular file")
                })
                .then_some(())
        });
        let managed =
            Config::write_managed_fragment(&drop_ins, "terminal { underline_thickness 3; }")
                .unwrap();
        assert_eq!(
            Config::from_path(&managed, None)
                .unwrap()
                .terminal
                .underline_thickness,
            Some(3)
        );
        assert!(!*watching.main_lost.lock());
        {
            let published = watching.changes.lock();
            let terminal = &published.last().unwrap().config.terminal;
            assert_eq!(
                (terminal.underline_offset, terminal.underline_thickness),
                (Some(-2), Some(2))
            );
        }
        fs::rename(&restored, &main).unwrap();
        watching.expect_underline(-2, 3);
    }
}

#[test]
fn underline_metrics_watcher_observes_same_mtime_main_edits() {
    use std::{
        fs::{self, File, FileTimes},
        time::SystemTime,
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let replacement = root.join("replacement");
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
    let set_modified = |path: &Path, modified| {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
    };
    fs::write(
        &main,
        "terminal { underline_offset -2; underline_thickness 1; }",
    )
    .unwrap();
    set_modified(&main, modified);
    let watching = Watching::start(main.clone(), root);

    fs::write(
        &replacement,
        "terminal { underline_offset -2; underline_thickness 3; }",
    )
    .unwrap();
    set_modified(&replacement, modified);
    fs::rename(&replacement, &main).unwrap();
    assert_eq!(fs::metadata(&main).unwrap().modified().unwrap(), modified);
    watching.expect_underline(-2, 3);

    watching.clear();
    set_modified(&main, modified + Duration::from_secs(1));
    watching.expect_underline(-2, 3);
}

#[test]
fn underline_metrics_watcher_settles_in_place_main_edits() {
    use std::{cell::Cell, fs, io::Write};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let initial = "terminal { underline_thickness 2; }\nmouse_mode false";
    let valid = "terminal { underline_thickness 3; }\nmouse_mode false";
    let invalid = "terminal { underline_thickness 65; }\nmouse_mode true";
    let corrected = "terminal { underline_thickness 4; }\nmouse_mode false";
    fs::write(&main, initial).unwrap();
    let finish = Watched::new(None::<&str>);
    let observations = Watched::new(Vec::new());
    let watching = Watching::start_with_main_read(main.clone(), root, {
        let main = main.clone();
        let finish = finish.clone();
        let observations = observations.clone();
        let completed = Cell::new(None);
        move |text| {
            if text.is_empty() {
                if let Some(replacement) = finish.lock().take() {
                    // Complete this same in-place edit after the watcher captured the
                    // truncated snapshot, before it can act on that snapshot.
                    fs::OpenOptions::new()
                        .write(true)
                        .open(&main)
                        .unwrap()
                        .write_all(replacement.as_bytes())
                        .unwrap();
                    completed.set(Some(replacement));
                }
            } else if completed.get() == Some(text) {
                observations
                    .lock()
                    .push((completed.take().unwrap(), Instant::now()));
            }
        }
    });
    let rewrite = |text| {
        *finish.lock() = Some(text);
        fs::File::create(&main).unwrap();
    };
    let expect_only = |thickness, text| {
        watching
            .changes
            .wait_until("settled adjusted underline", WAIT, |changes| {
                (changes.last()?.config.terminal.underline_thickness == Some(thickness))
                    .then_some(())
            });
        let observed_at = observations
            .lock()
            .iter()
            .find(|entry| entry.0 == text)
            .unwrap()
            .1;
        for change in watching.changes.lock().iter() {
            assert_eq!(change.config.terminal.underline_thickness, Some(thickness));
            assert_eq!(change.config.options.mouse_mode, Some(false));
            assert!(change.at.duration_since(observed_at) >= Duration::from_millis(100));
        }
    };

    rewrite(valid);
    expect_only(3, valid);
    let logs = captured_config_logs();
    rewrite(invalid);
    logs.wait_until("watcher rejected the finished invalid edit", WAIT, |logs| {
        logs.iter()
            .any(|line| {
                line.contains(main.to_str().unwrap())
                    && line.contains("underline_thickness")
                    && line.contains("between -64 and 64")
            })
            .then_some(())
    });
    {
        let changes = watching.changes.lock();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].config.terminal.underline_thickness, Some(3));
        assert_eq!(changes[0].config.options.mouse_mode, Some(false));
    }

    watching.clear();
    rewrite(corrected);
    expect_only(4, corrected);

    watching.clear();
    fs::File::create(&main).unwrap();
    watching
        .changes
        .wait_until("settled intentionally empty main", WAIT, |changes| {
            (changes
                .last()?
                .config
                .terminal
                .underline_thickness
                .is_none())
            .then_some(())
        });
}

#[cfg(unix)]
#[test]
fn underline_metrics_watcher_rejects_nonregular_layout_inputs_and_recovers() {
    use std::{
        fs,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };
    use yinz_types::{data::InputMode, data::LayoutInfo, input::actions::Action};

    struct UnblockOnFailure<'a> {
        paths: [&'a Path; 3],
        pipe: &'a Path,
    }

    impl Drop for UnblockOnFailure<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                for path in self.paths {
                    let _ = fs::remove_file(path);
                }
                let _ = nonblocking_open_options().write(true).open(self.pipe);
            }
        }
    }

    for use_symlink in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let main = root.join("config.kdl");
        let drop_ins = root.join("config.d");
        let layouts = root.join("layouts");
        let themes = root.join("themes");
        for directory in [&drop_ins, &layouts, &themes] {
            fs::create_dir(directory).unwrap();
        }
        let default_layout = layouts.join("default.kdl");
        let switch_layout = layouts.join("switch.kdl");
        let switch_swap = switch_layout.with_extension("swap.kdl");
        let swap = layouts.join("default.swap.kdl");
        let contents = layouts.join("preview.txt");
        let pipe = root.join("pipe");
        fs::write(
            &main,
            format!(
                r#"layout_dir "{}"
theme "watcher-control"
terminal {{ underline_offset -2; }}
keybinds {{ normal {{ bind "Ctrl Alt y" {{ SwitchSession {{ name "other"; layout "switch"; }}; }}; }}; }}"#,
                layouts.display(),
            ),
        )
        .unwrap();
        fs::write(
            &default_layout,
            "layout { pane contents_file=\"preview.txt\"; }\nterminal { padding 5; }\nmouse_mode false",
        )
        .unwrap();
        fs::write(
            &switch_layout,
            r#"layout { tab name="Regular layout" { pane; }; }"#,
        )
        .unwrap();
        fs::write(
            themes.join("watcher.kdl"),
            include_str!("../../assets/themes/adwaita.kdl")
                .replace("\"adwaita\"", "\"watcher-control\""),
        )
        .unwrap();
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let place_pipe = |path: &Path| {
            if use_symlink {
                symlink(&pipe, path).unwrap();
            } else {
                fs::hard_link(&pipe, path).unwrap();
            }
        };
        let save = |thickness| {
            Config::write_managed_fragment(
                &drop_ins,
                &format!("terminal {{ underline_thickness {thickness}; }}"),
            )
            .unwrap();
        };
        let logs = captured_config_logs();
        let wait_for_refusal = |path: &Path| {
            logs.wait_until_described(
                "watcher rejected the nonregular dependency",
                WAIT,
                |logs| {
                    logs.iter()
                        .any(|line| {
                            line.contains("Failed to reload config")
                                && line.contains(path.to_str().unwrap())
                                && line.contains("not a regular file")
                        })
                        .then_some(())
                },
                |logs| format!("{logs:?}"),
            );
        };
        let watching = Watching::start(main.clone(), root);
        let _unblock = UnblockOnFailure {
            paths: [&swap, &contents, &switch_swap],
            pipe: &pipe,
        };
        save(2);
        watching.expect_underline(-2, 2);

        // SwitchSession metadata comes from its primary layout. A swap there
        // is irrelevant unless that action is invoked.
        place_pipe(&switch_swap);
        place_pipe(&swap);
        save(3);
        wait_for_refusal(&swap);
        save(4);
        assert_eq!(
            Config::load_saved(
                Some(&main),
                drop_ins.parent(),
                &yinz_runtime::ConfigSearch::empty()
            )
            .unwrap()
            .terminal
            .underline_thickness,
            Some(4)
        );
        // Move the failure to another selected input before a retry can publish.
        // Neither layout input is watched, so after the second refusal a repair
        // must be picked up without another main or drop-in edit.
        place_pipe(&contents);
        fs::remove_file(&swap).unwrap();
        wait_for_refusal(&contents);
        assert!(watching
            .changes
            .lock()
            .iter()
            .all(|change| { change.config.terminal.underline_thickness == Some(2) }));
        fs::remove_file(&contents).unwrap();
        watching.expect_underline(-2, 4);

        for change in watching.changes.lock().iter() {
            let config = &change.config;
            assert!(matches!(config.terminal.underline_thickness, Some(2 | 4)));
            assert_eq!(config.terminal.underline_offset, Some(-2));
            assert_eq!(config.terminal.padding, Some(5.0));
            assert_eq!(config.options.mouse_mode, Some(false));
            assert_eq!(config.options.theme.as_deref(), Some("watcher-control"));
            assert!(config.themes.inner().contains_key("watcher-control"));
            let [Action::SwitchSession {
                layout: Some(LayoutInfo::File(path, metadata)),
                ..
            }] = config.keybinds.0[&InputMode::Normal][&"Ctrl Alt y".parse().unwrap()].as_slice()
            else {
                panic!("expected a SwitchSession action with on-disk layout metadata");
            };
            assert_eq!(Path::new(path), switch_layout);
            assert_eq!(metadata.tabs.len(), 1);
            assert_eq!(metadata.tabs[0].name.as_deref(), Some("Regular layout"));
        }
    }
}

#[cfg(unix)]
#[test]
fn underline_metrics_watcher_recovers_after_intermediate_layout_parse_error() {
    watcher_recovers_after_swap_parse_error(true);
}

#[cfg(unix)]
#[test]
fn underline_metrics_watcher_recovers_after_initial_layout_parse_error() {
    watcher_recovers_after_swap_parse_error(false);
}

#[cfg(unix)]
fn watcher_recovers_after_swap_parse_error(io_failure_first: bool) {
    use std::{fs, os::unix::ffi::OsStrExt};

    for restore_swap in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let main = root.join("config.kdl");
        let drop_ins = root.join("config.d");
        let layouts = root.join("layouts");
        fs::create_dir(&drop_ins).unwrap();
        fs::create_dir(&layouts).unwrap();
        fs::write(&main, "terminal { underline_offset -2; }").unwrap();
        fs::write(
            layouts.join("default.kdl"),
            "layout { pane; }\nterminal { padding 5; }\nmouse_mode false",
        )
        .unwrap();
        let swap = layouts.join("default.swap.kdl");
        let save = |thickness| {
            Config::write_managed_fragment(
                &drop_ins,
                &format!("terminal {{ underline_thickness {thickness}; }}"),
            )
            .unwrap();
        };
        let logs = captured_config_logs();
        let wait_for_diagnostic = |detail: &str| {
            logs.wait_until_described(
                detail,
                WAIT,
                |logs| {
                    logs.iter()
                        .any(|line| {
                            line.contains("Failed to reload config")
                                && line.contains(swap.to_str().unwrap())
                                && line.contains(detail)
                        })
                        .then_some(())
                },
                |logs| format!("{logs:?}"),
            );
        };
        let watching = Watching::start(main.clone(), root.clone());
        save(2);
        watching.expect_underline(-2, 2);
        watching.clear();

        if io_failure_first {
            let name = std::ffi::CString::new(swap.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            save(4);
            wait_for_diagnostic("not a regular file");
            // Keep the swap continuously present during the transition.
            let replacement = layouts.join("replacement.kdl");
            fs::write(&replacement, "layout { pane; }").unwrap();
            fs::rename(replacement, &swap).unwrap();
        } else {
            fs::write(&swap, "layout { pane; }").unwrap();
            save(4);
        }
        wait_for_diagnostic("Swap layouts should not have their own layout node");
        assert_eq!(
            Config::load_checked(
                Some(&main),
                Some(&root),
                false,
                &yinz_runtime::ConfigSearch::empty()
            )
            .unwrap()
            .terminal
            .underline_thickness,
            Some(4)
        );
        assert!(watching.changes.lock().is_empty());

        if restore_swap {
            fs::write(
                &swap,
                "swap_tiled_layout name=\"usable\" { tab { pane; pane; }; }",
            )
            .unwrap();
        } else {
            fs::remove_file(&swap).unwrap();
        }
        watching.expect_underline(-2, 4);
        for change in watching.changes.lock().iter() {
            assert_eq!(change.config.terminal.underline_thickness, Some(4));
            assert_eq!(change.config.terminal.padding, Some(5.0));
            assert_eq!(change.config.options.mouse_mode, Some(false));
        }
    }
}

#[test]
fn underline_metrics_watcher_recovers_after_initial_layout_parse_error_at_registration() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let layouts = root.join("layouts");
    fs::create_dir(&layouts).unwrap();
    fs::write(
        &main,
        "terminal { underline_offset -3; underline_thickness 6; }",
    )
    .unwrap();
    let layout = layouts.join("default.kdl");
    fs::write(&layout, "layout {").unwrap();
    let logs = captured_config_logs();
    let watching = Watching::start(main, root);
    logs.wait_until("malformed primary layout at registration", WAIT, |logs| {
        logs.iter()
            .any(|line| {
                line.contains("Failed to reload config") && line.contains(layout.to_str().unwrap())
            })
            .then_some(())
    });
    assert!(watching.changes.lock().is_empty());

    fs::write(
        &layout,
        "layout { pane; }\nterminal { padding 5; }\nmouse_mode false",
    )
    .unwrap();
    watching.expect_underline(-3, 6);
    let changes = watching.changes.lock();
    assert_eq!(changes[0].config.terminal.padding, Some(5.0));
    assert_eq!(changes[0].config.options.mouse_mode, Some(false));
}

#[test]
fn empty_first_drop_in_directory_is_watched_before_a_later_file_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    std::fs::write(&main, "terminal { padding 6; }").unwrap();
    let watching = Watching::start(main, root.clone());
    let drop_ins = root.join("config.d");
    assert!(!drop_ins.exists());
    std::fs::create_dir(&drop_ins).unwrap();
    // No file has changed: this callback can only follow topology discovery.
    watching.expect(None, 6.0, None);
    watching.clear();
    std::fs::write(
        drop_ins.join("10-later.kdl"),
        "terminal { ligatures false; }",
    )
    .unwrap();
    watching.expect(Some(false), 6.0, None);
}

// The session loaded its configuration before the watcher started. A drop-in directory created
// while the watcher reads its own baseline is in that baseline, so only the directory's discovery
// after registration can publish it.
#[test]
fn drop_in_created_while_the_baseline_loads_is_published() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    std::fs::write(&main, "terminal { padding 7; }").unwrap();
    let drop_ins = root.join("config.d");
    let watching = Watching::start_with_main_read(main, root, {
        let drop_ins = drop_ins.clone();
        move |_| {
            if !drop_ins.exists() {
                std::fs::create_dir(&drop_ins).unwrap();
                std::fs::write(
                    drop_ins.join("10-axes.kdl"),
                    "terminal { ligatures false; opacity 0.4; }",
                )
                .unwrap();
            }
        }
    });
    assert!(drop_ins.exists(), "the baseline read creates the drop-in");
    watching.expect(Some(false), 7.0, Some(0.4));
}

#[test]
fn startup_axes_disk_observations_use_host_values_and_canonical_live_remainder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let layouts = root.join("layouts");
    let drop_ins = root.join("config.d");
    std::fs::create_dir(&layouts).unwrap();
    std::fs::create_dir(&drop_ins).unwrap();
    let base = "default_layout \"test\"\nterminal { initial_columns 80; }\n";
    std::fs::write(&main, base).unwrap();
    std::fs::write(
        layouts.join("test.kdl"),
        "terminal { initial_columns 100; }\nlayout { pane; }\n",
    )
    .unwrap();
    // A later drop-in shadows a managed rows save. The canonical config
    // stays identical and that echo must still bypass live publication.
    std::fs::write(
        drop_ins.join("zz-shadow.kdl"),
        "terminal { initial_rows 31; }",
    )
    .unwrap();
    let watching = Watching::start(main, root.clone());
    let managed = drop_ins.join("10-native.kdl");
    let assert_observation = |axes_only| {
        watching
            .changes
            .wait_until("canonical config publication", WAIT, |change| {
                change
                    .last()
                    .filter(|change| axes_only || change.config.options.mouse_mode == Some(false))
                    .map(|change| {
                        assert_eq!(change.requires_live_reload, !axes_only);
                        assert_eq!(change.config.terminal.initial_columns, Some(100));
                    })
            });
        watching.clear();
    };
    let (_, revision) =
        Config::write_managed_fragment_with_revision(&drop_ins, "terminal { initial_rows 32; }")
            .unwrap();
    watching
        .changes
        .wait_until("unchanged managed write revision", WAIT, |change| {
            change
                .last()
                .filter(|change| change.unchanged_managed_revision.as_ref() == Some(&revision))
                .map(|change| {
                    assert!(change.requires_live_reload);
                    assert_eq!(change.config.terminal.initial_rows, Some(31));
                })
        });
    watching.clear();
    std::fs::write(&managed, "terminal { initial_columns 90; }").unwrap();
    assert_observation(true);

    // Change the file without changing the canonical data.
    std::fs::write(&managed, "terminal { initial_columns 90; } // duplicate").unwrap();
    assert_observation(true);

    // A real live change coalesced with another host-axis edit still publishes.
    std::fs::write(
        &managed,
        "terminal { initial_columns 95; }\nmouse_mode false",
    )
    .unwrap();
    assert_observation(false);
}

#[test]
fn opacity_mode_watcher_reloads_saved_edits_and_keeps_settings_after_invalid_edit() {
    use yinz_types::input::native_terminal::OpacityMode;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let drop_ins = root.join("config.d");
    std::fs::create_dir(&drop_ins).unwrap();
    std::fs::write(&main, "terminal { opacity 0.6; }").unwrap();
    let logs = captured_config_logs();
    let watching = Watching::start(main, root);
    let expect = |opacity: f32, mode: Option<OpacityMode>| {
        watching.changes.wait_until_described(
            &format!("reloaded opacity {opacity} with opacity_mode {mode:?}"),
            WAIT,
            |changes| {
                let terminal = &changes.last()?.config.terminal;
                (terminal.opacity == Some(opacity) && terminal.opacity_mode == mode).then_some(())
            },
            |changes| format!("{:?}", changes.last().map(|change| &change.config.terminal)),
        );
    };
    Config::write_managed_fragment(&drop_ins, "terminal { opacity_mode \"everything\"; }").unwrap();
    expect(0.6, Some(OpacityMode::Everything));

    watching.publish("terminal { opacity 0.4; opacity_mode \"sideways\"; }");
    logs.wait_until(
        "watcher diagnostic for invalid opacity_mode",
        WAIT,
        |logs| {
            logs.iter()
                .find(|line| {
                    line.contains("Failed to reload config")
                        && line.contains(watching.main.to_str().unwrap())
                        && line.contains("opacity_mode must be \"background\" or \"everything\"")
                })
                .map(|_| ())
        },
    );
    let last = watching
        .changes
        .lock()
        .last()
        .unwrap()
        .config
        .terminal
        .clone();
    assert_eq!(
        (last.opacity, last.opacity_mode),
        (Some(0.6), Some(OpacityMode::Everything)),
        "an invalid edit keeps the working settings"
    );

    watching.publish("terminal { opacity 0.4; }");
    expect(0.4, Some(OpacityMode::Everything));
    Config::write_managed_fragment(&drop_ins, "terminal { opacity_mode \"BACKGROUND\"; }").unwrap();
    expect(0.4, Some(OpacityMode::Background));
}

#[test]
fn plugin_runners_save_during_partial_main_rewrite() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.kdl");
    let overlay = dir.path().join("config.d");
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(dir.path().into()),
        search: ConfigSearch::empty(),
    };
    let observe = |main: Option<&Path>, previous: &DiskConfigObservation| {
        dirs.observe_after_save(
            main,
            Some(&previous.main_revision),
            &previous.resolved.plugin_runners,
        )
    };
    fs::write(&main, "mouse_mode false").unwrap();
    let seed = dirs.observe(Some(&main)).unwrap();
    fs::write(&main, "mouse_mode false\nplugin_runners { sibling \"S\"; }").unwrap();
    Config::write_managed_fragment(&overlay, r#"plugin_runners { demo "A"; }"#).unwrap();
    let first = observe(Some(&main), &seed).unwrap();
    assert_eq!(first.resolved.plugin_runners["sibling"].program, "S");

    Config::write_managed_fragment(&overlay, r#"plugin_runners { demo "B"; }"#).unwrap();
    fs::write(&main, "mouse_mode false").unwrap();
    let second = observe(Some(&main), &first).unwrap();
    assert_eq!(second.main_revision, first.main_revision);
    assert_eq!(second.resolved.plugin_runners["sibling"].program, "S");
    assert_eq!(second.resolved.plugin_runners["demo"].program, "B");
    // There is no watcher to confirm a deletion for an implicit main.
    let implicit = observe(None, &first).unwrap();
    assert!(!implicit.resolved.plugin_runners.contains_key("sibling"));
    fs::write(&main, "broken {").unwrap();
    assert!(observe(Some(&main), &first).is_err());
}

#[test]
fn plugin_runners_save_keeps_current_layout_winners() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.kdl");
    let old = dir.path().join("old.kdl");
    let new = dir.path().join("new.kdl");
    let overlay = dir.path().join("config.d");
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(dir.path().into()),
        search: ConfigSearch::empty(),
    };
    fs::write(&old, "layout { pane; }").unwrap();
    fs::write(&new, "layout { pane; }\nplugin_runners { extra \"new\"; }").unwrap();
    fs::write(
        &main,
        format!(
            "default_layout \"{}\"\nplugin_runners {{ sibling \"S\"; }}",
            old.display()
        ),
    )
    .unwrap();
    fs::create_dir_all(&overlay).unwrap();
    fs::write(overlay.join("zz.kdl"), r#"plugin_runners { demo "C"; }"#).unwrap();
    let seed = dirs.observe(Some(&main)).unwrap();
    fs::write(&main, format!("default_layout \"{}\"", new.display())).unwrap();
    Config::write_managed_fragment(&overlay, r#"plugin_runners { demo "B"; }"#).unwrap();
    let current = dirs.observe(Some(&main)).unwrap();
    assert_eq!(current.resolved.plugin_runners["demo"].program, "C");
    assert_eq!(current.resolved.plugin_runners["extra"].program, "new");
    let mut expected = current.resolved;
    expected.plugin_runners.insert(
        "sibling".into(),
        seed.resolved.plugin_runners["sibling"].clone(),
    );
    for retired in [false, true] {
        if retired {
            fs::remove_file(&old).unwrap();
        }
        let view = dirs
            .observe_after_save(
                Some(&main),
                Some(&seed.main_revision),
                &seed.resolved.plugin_runners,
            )
            .unwrap();
        assert_eq!(view.resolved.plugin_runners, expected.plugin_runners);
        assert!(!view.resolved.client_settings_changed(&expected));
        assert_eq!(view.main_revision, seed.main_revision);
    }
}

#[test]
fn plugin_runners_watcher_retry_settles_and_reclassifies() {
    use std::fs;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let initial = r#"plugin_runners { demo "A"; }"#;
    let axes = "terminal { initial_columns 100; }\nplugin_runners { demo \"A\"; }";
    let runner = r#"plugin_runners { demo "B"; }"#;
    for (held, replacement, live) in [(runner, axes, false), (axes, runner, true)] {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("config.kdl");
        let dirs = ConfigWatchDirs::Session {
            config_dir: Some(dir.path().into()),
            search: ConfigSearch::empty(),
        };
        fs::write(&main, initial).unwrap();
        let seed = dirs.observe(Some(&main)).unwrap();
        fs::write(&main, held).unwrap();
        let deliveries = Watched::new(Vec::new());
        let received = deliveries.clone();
        let rewrite = main.clone();
        let watch = watch_config_file_changes_inner(
            WatchMain::Session(main.clone()),
            dirs,
            Some(Some(seed)),
            move |change| {
                let mut changes = received.lock();
                changes.push(change);
                if changes.len() == 1 {
                    fs::File::create(&rewrite).unwrap();
                    std::future::ready(DiskConfigDelivery::Retry)
                } else {
                    std::future::ready(DiskConfigDelivery::Stop)
                }
            },
            || {},
            || panic!("main was truncated in place"),
            |text| {
                if text.is_empty() {
                    // Complete the rewrite only after the retry read the empty file.
                    fs::write(&main, replacement).unwrap();
                }
            },
        );
        runtime.block_on(async { tokio::time::timeout(WAIT, watch).await.unwrap() });
        let changes = deliveries.lock();
        let [rejected, fresh] = changes.as_slice() else {
            panic!("expected the rejected delivery and one settled retry");
        };
        // A return to A with new startup axes must compare against the
        // accepted seed, never the rejected B observation.
        assert_eq!(rejected.requires_live_reload, !live);
        assert_eq!(fresh.requires_live_reload, live);
        assert_eq!(
            fresh.config.plugin_runners["demo"].program,
            if live { "B" } else { "A" }
        );
        assert_eq!(
            fresh.config.terminal.initial_columns,
            (!live).then_some(100)
        );
    }
}

#[test]
fn plugin_runners_watcher_detects_alias_cwd_with_unchanged_identity() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.kdl");
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(dir.path().into()),
        search: ConfigSearch::empty(),
    };
    let write = |cwd: &str, columns: u16| {
        std::fs::write(
            &main,
            format!(
                r#"plugin_runners {{ demo "A"; }}
plugins {{ tool location="yinz:strider" {{ cwd "{cwd}"; }}; }}
terminal {{ initial_columns {columns}; }}"#
            ),
        )
        .unwrap();
    };
    for columns in [80, 100] {
        write("/old", 80);
        let seed = dirs.observe(Some(&main)).unwrap();
        write("/new", columns);
        let watcher = Watching::start_seeded(main.clone(), dirs.clone(), Some(Some(seed)), |_| {});
        watcher
            .changes
            .wait_until("new alias cwd", WAIT, |changes| {
                let change = changes.last()?;
                let tool = change.config.plugins.aliases.get("tool")?;
                (tool.initial_cwd.as_deref() == Some(Path::new("/new"))).then(|| {
                    assert!(change.requires_live_reload);
                    assert!(change.unchanged_managed_revision.is_none());
                })
            });
    }
}

#[test]
fn plugin_runners_watcher_layers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let overlay = root.join("config.d");
    std::fs::create_dir(&overlay).unwrap();
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(root),
        search: ConfigSearch::empty(),
    };
    assert!(dirs.observe(Some(&main)).is_err());
    assert!(dirs.observe(None).is_ok());
    let initial = "plugin_runners { demo \"A\"; }";
    std::fs::write(&main, initial).unwrap();
    let seed = dirs.observe(Some(&main)).unwrap();
    let later = overlay.join("b.kdl");
    std::fs::write(&later, "plugin_runners { demo \"B\"; }").unwrap();
    std::fs::write(overlay.join("a.kdl"), "plugin_runners { demo \"lower\"; }").unwrap();
    std::fs::write(
        overlay.join("c.kdl"),
        "plugin_runners { demo \"bad\"; exec \"x\"; }",
    )
    .unwrap();
    let watcher = Watching::start_seeded(main, dirs.clone(), Some(Some(seed)), |_| {});
    let expect = |name: &str| {
        watcher.changes.wait_until("runner table", WAIT, |changes| {
            let view = changes.last()?;
            (view.requires_live_reload && view.config.plugin_runners.get("demo")?.program == name)
                .then_some(changes.len())
        })
    };
    expect("B");
    assert_eq!(
        watcher.changes.lock()[0].config.plugin_runners["demo"].program,
        "B"
    );
    std::fs::remove_file(later).unwrap();
    expect("lower");
    std::fs::remove_file(overlay.join("a.kdl")).unwrap();
    let after_a = expect("A");

    let logs = captured_config_logs();
    let log_start = logs.lock().len();
    let previous = std::fs::File::open(&watcher.main).unwrap();
    watcher.publish("plugin_runners {");
    assert_eq!(std::io::read_to_string(previous).unwrap(), initial);
    let error = dirs
        .observe(Some(&watcher.main))
        .expect_err("incomplete plugin_runners block");
    assert!(matches!(error, ConfigError::KdlError(_)), "{error:?}");
    let diagnostic = error.diagnostic_message_for_file(&watcher.main);
    assert!(
        diagnostic.starts_with(&format!("{}:", watcher.main.display())),
        "{diagnostic}"
    );
    let expected = format!("Failed to reload config from {diagnostic}");
    // Keep the invalid file in place until the watcher rejects its settled read.
    logs.wait_until(
        "watcher rejection of incomplete plugin_runners",
        WAIT,
        |logs| logs[log_start..].contains(&expected).then_some(()),
    );

    let before_correction = {
        let changes = watcher.changes.lock();
        let runners = &changes[after_a - 1].config.plugin_runners;
        for (index, change) in changes.iter().enumerate().skip(after_a) {
            assert_eq!(
                &change.config.plugin_runners, runners,
                "invalid main changed runners at publication {index}"
            );
        }
        changes.len()
    };
    watcher.publish("plugin_runners {}");
    watcher.changes.wait_until(
        "live empty runner table after correction",
        WAIT,
        |changes| {
            let view = changes[before_correction..].last()?;
            (view.requires_live_reload && view.config.plugin_runners.is_empty()).then_some(())
        },
    );
    let main = watcher.main.clone();
    drop(watcher);
    let recovered = Watching::start_seeded(main, dirs, Some(None), |_| {});
    recovered
        .changes
        .wait_until("first good disk view", WAIT, |changes| {
            changes
                .first()
                .filter(|c| c.requires_live_reload && c.config.plugin_runners.is_empty())
                .map(|_| ())
        });
}

#[test]
fn a_broken_selected_theme_is_named_and_its_repair_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let theme = root.join("themes/watched.kdl");
    std::fs::create_dir(theme.parent().unwrap()).unwrap();
    let valid =
        include_str!("../../assets/themes/adwaita.kdl").replacen("\"adwaita\" {", "watched {", 1);
    assert!(valid.contains("watched {"));
    std::fs::write(&theme, "themes {\n    watched {\n").unwrap();
    std::fs::write(&main, "theme \"default\"").unwrap();
    let watching = Watching::start(main.clone(), root);
    let logs = captured_config_logs();
    std::fs::write(&main, "theme \"watched\"\npane_frames false").unwrap();
    logs.wait_until("the log names the theme file", WAIT, |logs| {
        logs.iter()
            .any(|line| {
                line.starts_with(&format!(
                    "Failed to reload config from {}:",
                    theme.display()
                ))
            })
            .then_some(())
    });
    watching.clear();
    std::fs::write(&theme, valid).unwrap();
    watching
        .changes
        .wait_until("the repaired theme is published", WAIT, |changes| {
            let config = &changes.last()?.config;
            (config.themes.get_theme("watched").is_some()
                && config.options.pane_frames == Some(false))
            .then_some(())
        });
    // A theme file that nobody selects does not hold back a reload.
    std::fs::write(theme.with_file_name("other.kdl"), "themes {").unwrap();
    watching
        .changes
        .wait_until("the broken file is only reported", WAIT, |changes| {
            let config = &changes.last()?.config;
            (config.skipped_themes.len() == 1 && config.themes.get_theme("watched").is_some())
                .then_some(())
        });
}

/// `options --theme` opens a session although the files select a broken theme. Edits of the files
/// must still reach it, and it keeps its own theme until the selected one loads.
#[test]
fn a_session_with_its_own_theme_reloads_beside_a_broken_selection() {
    let opened_with = |theme: &str, theme_dir: Option<&Path>| Options {
        theme: Some(theme.into()),
        theme_dir: theme_dir.map(Path::to_path_buf),
        ..Default::default()
    };
    let adwaita = include_str!("../../assets/themes/adwaita.kdl");
    let named = |name: &str| adwaita.replacen("\"adwaita\" {", &format!("{name} {{"), 1);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let theme = root.join("themes/mine.kdl");
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir(theme.parent().unwrap()).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    // Unit tests have no builtin themes.
    std::fs::write(theme.with_file_name("nord.kdl"), named("nord")).unwrap();
    std::fs::write(elsewhere.join("own.kdl"), named("own")).unwrap();
    let dirs = |options| {
        ConfigWatchDirs::Session {
            config_dir: Some(root.clone()),
            search: ConfigSearch::empty(),
        }
        .opened_with(options)
    };
    let select = |text: &str| std::fs::write(&main, text).unwrap();
    std::fs::write(&theme, "themes {\n    mine {\n").unwrap();
    select("theme \"mine\"");

    // Without a theme of its own that loads, the reload still names the broken file.
    for options in [
        None,
        Some(Options::default()),
        Some(opened_with("mine", None)),
    ] {
        let error = dirs(options).observe(Some(&main)).unwrap_err();
        let text = error.diagnostic_message();
        assert!(text.contains("mine.kdl:"), "{text}");
    }
    for (name, theme_dir) in [("nord", None), ("own", Some(elsewhere.as_path()))] {
        select("theme \"mine\"");
        std::fs::write(&theme, "themes {\n    mine {\n").unwrap();
        let dirs = dirs(Some(opened_with(name, theme_dir)));
        let seed = dirs.observe(Some(&main)).unwrap();
        let watching = Watching::start_seeded(main.clone(), dirs, Some(Some(seed)), |_| {});
        let logs = captured_config_logs();
        logs.lock()
            .retain(|line| !line.contains(theme.to_str().unwrap()));
        select("theme \"mine\"\npane_frames false");
        watching
            .changes
            .wait_until("the edit beside the broken theme", WAIT, |changes| {
                let config = &changes.last()?.config;
                (config.options.pane_frames == Some(false)).then(|| {
                    assert_eq!(config.options.theme.as_deref(), Some(name));
                    assert!(config.themes.get_theme(name).is_some());
                })
            });
        assert!(logs.lock().iter().any(|line| {
            line.starts_with("The selected theme was not used")
                && line.contains(&format!("{}:", theme.display()))
        }));
        std::fs::write(&theme, named("mine")).unwrap();
        watching
            .changes
            .wait_until("the repaired selection", WAIT, |changes| {
                let config = &changes.last()?.config;
                (config.options.theme.as_deref() == Some("mine")
                    && config.themes.get_theme("mine").is_some())
                .then_some(())
            });
    }
    // A theme in the files that loads replaces the session's, as in every reload.
    let view = dirs(Some(opened_with("nord", None))).observe(Some(&main));
    assert_eq!(
        view.unwrap().resolved.options.theme.as_deref(),
        Some("mine")
    );
}

/// Only the return of the layout reads the configuration again, and an idle session with a broken
/// binding publishes nothing.
#[test]
fn a_binding_heals_when_its_layout_returns() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let layout = root.join("layouts/dev.kdl");
    std::fs::create_dir_all(layout.parent().unwrap()).unwrap();
    std::fs::create_dir(root.join("config.d")).unwrap();
    let binding = |action: &str| {
        format!(
            r#"keybinds {{ normal {{ bind "Alt d" {{ {action} {{ layout "dev"; }}; }}; }}; }}
terminal {{ padding 1; }}"#
        )
    };
    let edits = r#"configuration_edits { set "mouse_mode" { mouse_mode false; }; }"#;
    std::fs::write(root.join("config.d/yinz-managed.kdl"), edits).unwrap();
    let reads = Watched::new(0);
    for action in ["NewTab", "OverrideLayout"] {
        std::fs::write(&main, binding(action)).unwrap();
        let counted = reads.clone();
        let watching = Watching::start_with_main_read(main.clone(), root.clone(), move |_| {
            *counted.lock() += 1
        });
        let before = *reads.lock();
        std::fs::write(&layout, "layout {\n    pane {\n").unwrap();
        // The file that ends the wait is looked at on the same tick as the layout, or later.
        std::fs::write(root.join("config.d/zz.kdl"), "terminal { padding 2; }").unwrap();
        watching.expect(None, 2.0, None);
        let publications = watching.changes.lock().len();
        assert_eq!(
            watching.changes.lock()[publications - 1]
                .config
                .unresolved_layouts()
                .len(),
            1
        );
        assert!(*reads.lock() > before);
        std::fs::write(&layout, "layout { pane; }").unwrap();
        watching
            .changes
            .wait_until("the binding with its layout", WAIT, |changes| {
                let config = &changes.last()?.config;
                (config.unresolved_layouts().is_empty() && config.options.mouse_mode == Some(false))
                    .then_some(())
            });
        assert_eq!(watching.changes.lock().len(), publications + 1);
        drop(watching);
        std::fs::remove_file(&layout).unwrap();
        std::fs::remove_file(root.join("config.d/zz.kdl")).unwrap();
    }
}

#[test]
fn a_binding_heals_in_its_original_folder_after_only_pane_contents_change() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let main = root.join("config.kdl");
    let first = root.join("first");
    let second = root.join("second");
    for folder in [&first, &second, &root.join("config.d")] {
        std::fs::create_dir(folder).unwrap();
    }
    std::fs::write(
        &main,
        format!(
            r#"layout_dir {first:?}
keybinds {{ normal {{ bind "Alt d" {{ NewTab {{ layout "dev"; }}; }}; }}; }}"#
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("config.d/zz.kdl"),
        format!("layout_dir {second:?}"),
    )
    .unwrap();
    let preview = first.join("preview.txt");
    std::fs::create_dir(&preview).unwrap();
    std::fs::write(
        first.join("dev.kdl"),
        r#"layout { pane contents_file="preview.txt"; }"#,
    )
    .unwrap();
    let dirs = ConfigWatchDirs::Session {
        config_dir: Some(root),
        search: ConfigSearch::empty(),
    };
    let seed = dirs.observe(Some(&main)).unwrap();
    assert_eq!(seed.resolved.unresolved_layouts().len(), 1);
    let watching = Watching::start_seeded(main, dirs, Some(Some(seed)), |_| {});
    std::fs::remove_dir(&preview).unwrap();
    std::fs::write(&preview, "ready").unwrap();
    watching.changes.wait_until(
        "the repaired contents file in the first folder",
        WAIT,
        |changes| {
            let config = &changes.last()?.config;
            (config.unresolved_layouts().is_empty()
                && config.options.layout_dir.as_ref() == Some(&second))
            .then_some(())
        },
    );
}
