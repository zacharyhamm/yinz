//! Plugin loads that are under way while a session moves to its replacement server.
use super::*;
use yinz_types::session_migration::{MigrationPreparation, PreparationWork};

/// A shared headless plugin from a Git repository, with a build step that waits while `hold`
/// exists. A replacement loads it from its configuration as it starts, before it adopts the
/// session, and the build reports back on a thread that the handoff does not pause.
struct BuiltGitPlugin(tempfile::TempDir);

impl BuiltGitPlugin {
    fn new() -> Self {
        let plugin = Self(tempfile::tempdir().unwrap());
        let root = plugin.0.path();
        yinz_test_support::copy_executable(
            Path::new(&std::env::var_os("YINZ_TEST_SDK_RUNNER").expect("run via cargo x")),
            &root.join("peer"),
        );
        fs::write(
            root.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"./peer\" \"declared\"\nbuild \"./make\"\n",
        )
        .unwrap();
        yinz_test_support::write_warm_script(
            &root.join("make"),
            "[ -f hold ] || exit 0\n: > building\nwhile [ -f hold ]; do sleep 0.01; done\necho BUILD-RELEASED",
        );
        plugin
    }
    fn configuration(&self) -> String {
        format!(
            "detachable_panes true\nplugins {{ issues repo={:?} entrypoint=\"plugin.kdl\" {{ shared true; }}; }}\nload_plugins clear-defaults=true {{ issues; }}\n",
            self.0.path().canonicalize().unwrap()
        )
    }
    fn hold_builds(&self) {
        fs::write(self.0.path().join("hold"), "").unwrap();
    }
    fn release_builds(&self) {
        fs::remove_file(self.0.path().join("hold")).unwrap();
    }
    fn wait_for_held_build(&self) {
        wait_for("the replacement to start the build", || {
            self.0.path().join("building").exists()
        });
    }
}

/// Poll `ready`, which reads what another process wrote.
fn wait_for(what: &str, ready: impl Fn() -> bool + Sync) {
    let done = yinz_test_support::Watched::new(false);
    let timeout = Duration::from_secs(30);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if ready() {
                    *done.lock() = true;
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        done.wait_until(what, timeout, |done| done.then_some(()));
    });
}

/// What the session says about the fixture's plugin, which the layout's own plugins surround.
fn listed(session: &Session) -> Vec<serde_json::Value> {
    let out = session
        .command()
        .args(["--session", NAME, "plugins", "list", "--running", "--json"])
        .output()
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    list["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|plugin| plugin.to_string().contains("git://"))
        .cloned()
        .collect()
}

fn running(session: &Session) -> bool {
    listed(session)
        .iter()
        .any(|plugin| plugin["state"] == "running")
}

/// The declaration of a plugin whose build ends between adoption and Finish reaches the
/// replacement's screen while it still holds structural work back. The screen must act on it once
/// it commits: it already recorded the plugin as loading, and a record that nothing clears made
/// the session refuse every later update.
#[test]
fn plugin_built_during_adoption_does_not_block_the_next_update() {
    let plugin = BuiltGitPlugin::new();
    let (session, pids) = setup_with_options(&plugin.configuration(), false, None);
    wait_for("the source to run the plugin", || running(&session));
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let inventory: Inventory = serde_json::from_value(
        source
            .request(&operation, UpdateCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let snapshot = release(&session, &mut source, &operation);

    plugin.hold_builds();
    let (mut destination, _) = target(&session, &inventory, &operation);
    plugin.wait_for_held_build();
    destination
        .request(&operation, UpdateCommand::AdoptMigration { snapshot })
        .unwrap();
    plugin.release_builds();
    let log = session.0.path().join("tmp");
    wait_for("the replacement to finish the build", || {
        logged(&log, "BUILD-RELEASED")
    });
    // The plugin thread hears of the build right after that line is logged, and answers a request
    // sent now after it has declared the plugin to the screen.
    let private = yinz_types::session_update::replacement_name(&operation);
    session.run(&["--session", &private, "data", "catalog"]);
    for (peer, name) in [(&mut source, "retired-update"), (&mut destination, NAME)] {
        peer.request(
            &operation,
            UpdateCommand::RenameSession { name: name.into() },
        )
        .unwrap();
    }
    destination
        .request(&operation, UpdateCommand::FinishMigration)
        .unwrap();
    assert!(running(&session), "{:?}", listed(&session));

    let next = uuid::Uuid::new_v4().to_string();
    let ready = destination.prepare_update(&next);
    assert_eq!(
        ready.paneless_plugins.len(),
        1,
        "the replacement must know that the plugin runs headless, or the next one loses it"
    );
    assert_alive(&pids);
    source
        .sender
        .send_client_msg(ClientToServerMsg::KillSession)
        .unwrap();
    assert_server_exited(inventory.server_pid);
}

fn logged(directory: &Path, text: &str) -> bool {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                logged(&path, text)
            } else {
                path.extension().is_some_and(|extension| extension == "log")
                    && fs::read_to_string(path).is_ok_and(|log| log.contains(text))
            }
        })
}

/// A build that has not ended is a load in progress: the update waits for it, however often it
/// asks, says which plugin that is, and goes on once the plugin is loaded.
#[test]
fn an_update_waits_for_a_build_in_progress_and_names_its_plugin() {
    let plugin = BuiltGitPlugin::new();
    plugin.hold_builds();
    let (session, pids) = setup_with_options(&plugin.configuration(), false, None);
    plugin.wait_for_held_build();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut source = Peer::connect(&session.socket());
    let directory = plugin.0.path().file_name().unwrap().to_str().unwrap();
    for _ in 0..20 {
        let reply = source.reply(&operation, UpdateCommand::PrepareUpdate);
        let MigrationPreparation::Waiting(work) =
            serde_json::from_value(reply.result.unwrap()).unwrap()
        else {
            panic!("the update must wait for the build");
        };
        assert!(work.contains(&PreparationWork::PluginLoad), "{work:?}");
        let [name] = reply.loading_plugins.as_slice() else {
            panic!("expected one plugin: {:?}", reply.loading_plugins);
        };
        assert!(
            name.starts_with("plugin_") && name.ends_with(&format!("{directory})")),
            "{name}"
        );
    }
    source
        .request(&operation, UpdateCommand::AbortMigration)
        .unwrap();
    plugin.release_builds();
    source.prepare_update(&operation);
    source
        .request(&operation, UpdateCommand::AbortMigration)
        .unwrap();
    wait_for("the plugin to run", || running(&session));
    assert_alive(&pids);
}
