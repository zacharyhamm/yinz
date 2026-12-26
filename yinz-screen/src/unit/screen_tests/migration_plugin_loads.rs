//! Plugins that load around a session update. The screen records a load when the plugin thread
//! reports it, and an update waits for the record. So a handoff must not lose the report that
//! ends it, and a record whose load has ended must not hold up an update.

use super::paneless_plugins::{headless_run, Harness, CLIENT, PLUGIN};
use super::*;
use crate::screen::migration::Stage;
use crate::PluginId;
use yinz_bus::migration::{self, PtyRequest, ScreenRequest};
use yinz_types::session_migration::{
    MigrationPhase, MigrationPreparation, PreparationWork, SessionMigrationMap,
    SessionMigrationSnapshot, PLUGINS_STILL_LOADING, SESSION_MIGRATION_FORMAT,
};

const OTHER: PluginId = PluginId::new(8);
/// What `enter_migration_stage_for_test` calls its handoff.
const HANDOFF: &str = "admission test";

fn resolving(plugin_id: PluginId) -> ScreenInstruction {
    ScreenInstruction::PluginResolving {
        plugin_id,
        run: Box::new(headless_run()),
        completion: None,
    }
}

fn paneless(plugin_id: PluginId) -> ScreenInstruction {
    ScreenInstruction::PluginPaneless {
        plugin_id,
        run: Box::new(headless_run()),
        completion: None,
    }
}

/// The pane of `plugin_id`, for the tab `tab` or in place of the pane `replaced`.
fn pane(plugin_id: PluginId, tab: usize, replaced: Option<PaneId>) -> ScreenInstruction {
    ScreenInstruction::AddPlugin(Box::new(yinz_bus::screen::AddPluginRequest {
        owned_tooltip: false,
        should_float: None,
        should_be_in_place: replaced.is_some(),
        replaced: yinz_bus::pty::ReplacedPane::Suppress,
        run_plugin_or_alias: headless_run(),
        pane_title: None,
        tab_id: Some(TabId::new(tab)),
        plugin_id,
        pane_id_to_replace: replaced,
        cwd: None,
        start_suppressed: false,
        floating_pane_coordinates: None,
        should_focus_plugin: None,
        client_id: Some(CLIENT),
        completion_tx: None,
        stated_overlay_placement: None,
    }))
}

fn hold_back(screen: &mut Screen, reports: Vec<ScreenInstruction>) {
    for report in reports {
        assert!(screen.defer_for_migration(report).is_none());
    }
    assert!(
        screen.next_migration_event().is_none(),
        "nothing replays before the handoff commits"
    );
}

fn finish(screen: &mut Screen, operation: &str) -> Receiver<Result<(), String>> {
    let (reply, finished) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Finish {
        operation: operation.into(),
        reply,
    });
    finished
}

/// What the event loop runs before it receives anything newer.
fn replayed(screen: &mut Screen) -> Vec<ScreenInstruction> {
    std::iter::from_fn(|| {
        let event = screen.next_migration_event()?;
        Some(
            screen
                .defer_replayed_for_migration(event)
                .expect("a replayed report runs in its place"),
        )
    })
    .collect()
}

fn names(instructions: &[ScreenInstruction]) -> Vec<&'static str> {
    instructions.iter().map(Into::into).collect()
}

/// A load that ends between adoption and commit reports it while the screen holds it back.
/// Dropping the report left the plugin loading for good, and every later update waited for it.
#[test]
fn a_commit_applies_the_plugin_reports_it_held_back_in_order() {
    // Finish either waits for the plugins or fails at once, which skips the wait.
    for plugin_thread_answers in [true, false] {
        let mut harness = Harness::new();
        let screen = &mut harness.screen;
        screen.core.resolving_plugins.insert(PLUGIN, headless_run());
        screen
            .transfer
            .enter_migration_stage_for_test(Some(Stage::Adopted));
        screen
            .core
            .bus
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        hold_back(
            screen,
            vec![
                paneless(PLUGIN),
                ScreenInstruction::SwitchTabNext(CLIENT, None),
                ScreenInstruction::StartPluginLoadingAnimation(OTHER),
                ScreenInstruction::WriteCharacter(None, vec![], false, CLIENT, None),
                ScreenInstruction::StopPluginLoadingAnimation(OTHER),
                resolving(OTHER),
                ScreenInstruction::PluginUnloaded(OTHER),
            ],
        );
        if !plugin_thread_answers {
            let (closed, _) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(closed));
        }
        let finished = finish(screen, HANDOFF);
        assert_eq!(
            finished.try_recv().is_ok_and(|result| result.is_err()),
            !plugin_thread_answers
        );
        assert_eq!(
            names(&replayed(screen)),
            [
                "PluginPaneless",
                "StartPluginLoadingAnimation",
                "StopPluginLoadingAnimation",
                "PluginResolving",
                "PluginUnloaded",
            ]
        );
    }
}

/// An adopting session places plugin panes at once, but not ahead of a report about the same
/// plugin that the pane ends. Replaying the wait for its repository last would record a load
/// without an end, replaying that it runs headless would take the pane away again, and replaying
/// what it subscribed to without a pane would send it those events twice.
#[test]
fn a_plugin_pane_stays_behind_the_reports_it_ends() {
    let subscribed = |plugin| {
        ScreenInstruction::UpdateBackgroundPluginSubscriptions(
            plugin,
            CLIENT,
            [yinz_types::data::EventType::PaneUpdate].into(),
        )
    };
    for report in [
        resolving as fn(PluginId) -> ScreenInstruction,
        paneless,
        subscribed,
    ] {
        let mut harness = Harness::new();
        let screen = &mut harness.screen;
        screen
            .transfer
            .enter_migration_stage_for_test(Some(Stage::Adopting));
        screen
            .core
            .bus
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        hold_back(screen, vec![report(PLUGIN), pane(PLUGIN, 0, None)]);
        assert!(screen.defer_for_migration(pane(OTHER, 0, None)).is_some());

        let deferred = screen.transfer.migration_deferred.make_contiguous();
        assert_eq!(names(deferred), [names(&[report(PLUGIN)])[0], "AddPlugin"]);
    }
}

/// A source that takes its session back restores its tabs and panes under new ids. A plugin pane
/// it held back was requested for the old ones, which other panes may use by now.
#[test]
fn a_recovered_source_places_late_plugin_panes_in_what_it_restored() {
    let mut harness = Harness::new();
    let screen = &mut harness.screen;
    let (mut inventory, _, _, _) = screen.migration_inventory(CLIENT).unwrap();
    inventory.tabs.clear();
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    screen.core.bus.senders.to_pty = harness.screen.core.bus.senders.to_pty.clone();
    screen.core.bus.senders.to_plugin = harness.screen.core.bus.senders.to_plugin.clone();
    inventory.instance_id = screen.core.instance_id.to_string();
    let terminal = |id| PaneId::Terminal(TerminalId::new(id));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = uuid::Uuid::new_v4().to_string();
    migration::save_snapshot(
        &path,
        &SessionMigrationSnapshot {
            terminals: vec![],
            format: SESSION_MIGRATION_FORMAT,
            operation: operation.clone(),
            inventory,
            phase: MigrationPhase::Released,
            tabs: vec![],
            mapping: SessionMigrationMap {
                tabs: vec![(TabId::new(3), TabId::new(5))],
                panes: vec![(terminal(1), terminal(11))],
            },
            errors: vec![],
            ownership: vec![],
        },
    )
    .unwrap();
    let (reply, adopted) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path,
        client: CLIENT,
        reply,
    });
    // Its tabs are still to come, so there is nowhere to place this one yet.
    hold_back(&mut screen, vec![pane(OTHER, 3, Some(terminal(1)))]);
    screen.session_migration(ScreenRequest::TabReplayed {
        operation: operation.clone(),
        tab: TabId::new(0),
    });
    adopted
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    // A pane under the id it has now, as when a commit that failed is tried again.
    new_tab(&mut screen, 21, TabId::new(6));
    hold_back(
        &mut screen,
        vec![
            pane(PLUGIN, 3, None),
            pane(PLUGIN, 3, Some(terminal(1))),
            pane(PLUGIN, 3, Some(terminal(21))),
            pane(PLUGIN, 4, Some(terminal(2))),
            ScreenInstruction::GiveUpSlot(terminal(1)),
            ScreenInstruction::GiveUpSlot(terminal(2)),
        ],
    );
    let finished = finish(&mut screen, &operation);
    let placed: Vec<_> = replayed(&mut screen)
        .into_iter()
        .map(|instruction| match instruction {
            ScreenInstruction::AddPlugin(request) => (
                request.tab_id,
                request.should_be_in_place,
                request.pane_id_to_replace,
                request.should_float,
            ),
            other => panic!("unexpected replay: {other:?}"),
        })
        .collect();
    let restored = Some(TabId::new(5));
    assert_eq!(
        placed,
        [
            (restored, true, Some(terminal(11)), None),
            (restored, false, None, None),
            (restored, true, Some(terminal(11)), None),
            (restored, true, Some(terminal(21)), None),
            (None, false, None, Some(true)),
        ]
    );

    screen.session_migration(ScreenRequest::PluginsResumed {
        operation,
        result: Ok(()),
    });
    finished.try_recv().unwrap().unwrap();
    // The slot that did not return has nothing left to give up.
    assert!(matches!(
        replayed(&mut screen).as_slice(),
        [ScreenInstruction::GiveUpSlot(slot)] if *slot == terminal(11)
    ));
}

/// Asks the screen to prepare the update, as the coordinator does every 100 ms, and returns the
/// work it waits for, or `None` once it goes on to the terminals.
fn poll_preparation(harness: &mut Harness, operation: &str) -> Option<Vec<PreparationWork>> {
    let (reply, prepared) = crossbeam::channel::bounded(1);
    harness
        .screen
        .session_migration(ScreenRequest::PrepareUpdate {
            operation: operation.into(),
            client: CLIENT,
            reply,
        });
    match prepared.try_recv() {
        Ok(Ok(MigrationPreparation::Waiting(work))) => Some(work),
        Ok(other) => panic!("unexpected preparation: {other:?}"),
        Err(_) => {
            assert!(harness.pty_instructions().iter().any(|instruction| {
                matches!(
                    instruction,
                    PtyInstruction::SessionMigration(PtyRequest::PrepareUpdate { .. })
                )
            }));
            None
        },
    }
}

/// Only the plugin thread knows whether a recorded load is one. While it does not say that the
/// load ended, the update waits; once it does, the update goes on.
#[test]
fn an_update_waits_for_a_load_until_the_plugin_thread_says_it_ended() {
    let record_resolving = |screen: &mut Screen| {
        screen.core.resolving_plugins.insert(PLUGIN, headless_run());
    };
    let record_animating = |screen: &mut Screen| {
        screen.core.animating_plugin_loads.insert(PLUGIN);
    };
    for record in [record_resolving as fn(&mut Screen), record_animating] {
        let mut harness = Harness::new();
        record(&mut harness.screen);
        let operation = uuid::Uuid::new_v4().to_string();
        for _ in 0..3 {
            assert_eq!(
                poll_preparation(&mut harness, &operation),
                Some(vec![PreparationWork::PluginLoad])
            );
            assert!(harness.plugin_instructions().iter().any(|instruction| {
                matches!(instruction, PluginInstruction::CheckLoads(plugins) if *plugins == [PLUGIN])
            }));
        }

        let Some(ScreenInstruction::PluginLoadsEnded(ended)) = harness
            .screen
            .defer_for_migration(ScreenInstruction::PluginLoadsEnded(vec![PLUGIN]))
        else {
            panic!("the answer must run while the update prepares");
        };
        harness.screen.plugin_loads_ended(ended).unwrap();
        assert_eq!(poll_preparation(&mut harness, &operation), None);
    }
}

/// A load that ended does not cover for one that has not.
#[test]
fn an_update_keeps_waiting_for_the_other_loads() {
    let mut harness = Harness::new();
    for plugin in [PLUGIN, OTHER] {
        harness
            .screen
            .core
            .resolving_plugins
            .insert(plugin, headless_run());
    }
    let operation = uuid::Uuid::new_v4().to_string();
    harness.screen.plugin_loads_ended(vec![PLUGIN]).unwrap();
    assert_eq!(
        poll_preparation(&mut harness, &operation),
        Some(vec![PreparationWork::PluginLoad])
    );
    assert!(harness.plugin_instructions().iter().any(|instruction| {
        matches!(instruction, PluginInstruction::CheckLoads(plugins) if *plugins == [OTHER])
    }));
}

#[test]
fn an_update_names_the_plugins_it_waits_for() {
    let mut harness = Harness::new();
    let (placed, _) = harness.add_plugin(OTHER);
    assert!(placed);
    let screen = &mut harness.screen;
    screen.core.resolving_plugins.insert(PLUGIN, headless_run());
    // One with a pane, and one whose pane is still to come.
    screen.core.animating_plugin_loads.insert(OTHER);
    screen.core.animating_plugin_loads.insert(PluginId::new(9));

    let expected = [
        "plugin_7 (…/to/headless/plugin)".to_owned(),
        "plugin_8 (…/to/headless/plugin)".to_owned(),
        "plugin_9".to_owned(),
    ];
    let (reply, named) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::LoadingPlugins { reply });
    assert_eq!(named.recv().unwrap().unwrap(), expected);

    let (reply, refused) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Prepare {
        operation: uuid::Uuid::new_v4().to_string(),
        client: CLIENT,
        reply,
    });
    let error = refused.recv().unwrap().unwrap_err();
    // What to do comes before the names, which a toast may cut.
    assert_eq!(
        error,
        format!("{PLUGINS_STILL_LOADING}: {}", expected.join(", "))
    );
    // A source update asks for nothing but this check before it builds. If a record missed the end
    // of its load, the refusal has to clear it, or every retry would be refused as well.
    assert!(harness.plugin_instructions().iter().any(|instruction| {
        matches!(instruction, PluginInstruction::CheckLoads(plugins)
            if *plugins == [PLUGIN, OTHER, PluginId::new(9)])
    }));
}

/// The names go into a notice that the server refuses above 8 KiB, which would end the update.
#[test]
fn an_update_names_only_so_many_loading_plugins() {
    // The second one has no width of its own.
    for character in ["\u{1f50c}", "\u{301}"] {
        let mut harness = Harness::new();
        let run = RunPluginOrAlias::RunPlugin(yinz_types::input::layout::RunPlugin {
            location: yinz_types::input::layout::RunPluginLocation::File(
                format!("/{}", character.repeat(5000)).into(),
            ),
            ..Default::default()
        });
        for id in 1..=100 {
            harness
                .screen
                .core
                .resolving_plugins
                .insert(PluginId::new(id), run.clone());
        }
        let (reply, named) = crossbeam::channel::bounded(1);
        harness
            .screen
            .session_migration(ScreenRequest::LoadingPlugins { reply });
        let names = named.recv().unwrap().unwrap();
        assert_eq!(names.len(), 6);
        assert!(
            names[0].starts_with(&format!("plugin_1 (…{character}")),
            "{}",
            names[0]
        );
        assert_eq!(names.last().unwrap(), "95 more");
        assert!(names.join(", ").len() < 8192 / 2);
    }
}

fn loading_names(plugins: &[&str]) -> Vec<String> {
    let mut harness = Harness::new();
    for (id, location) in (1..).zip(plugins) {
        let location =
            yinz_runtime::plugin_location::parse_plugin_location(location, None).unwrap();
        harness.screen.core.resolving_plugins.insert(
            PluginId::new(id),
            RunPluginOrAlias::RunPlugin(yinz_types::input::layout::RunPlugin {
                location,
                ..Default::default()
            }),
        );
    }
    let (reply, named) = crossbeam::channel::bounded(1);
    harness
        .screen
        .session_migration(ScreenRequest::LoadingPlugins { reply });
    named.recv().unwrap().unwrap()
}

/// A toast has little room, and a percent-encoded descriptor says little to its reader.
#[test]
fn an_update_names_a_git_plugin_by_its_repository() {
    for (location, name) in [
        (
            "git://plugin?repo=https%3A%2F%2Fgithub.com%2Facme%2Fissues.git&entrypoint=plugin.kdl",
            "github.com/acme/issues",
        ),
        (
            "git://plugin?repo=git%40github.com%3Aacme%2Ftools.git&entrypoint=panes%2Fplugin.kdl&branch=main",
            "github.com:acme/tools/panes",
        ),
        (
            "git://plugin?repo=%2Fsrc%2Fme%40work%2Fissues&entrypoint=plugin.kdl",
            "/src/me@work/issues",
        ),
    ] {
        assert_eq!(loading_names(&[location]), [format!("plugin_1 ({name})")]);
    }
}

/// Several plugins share the room, and what is left of each location tells them apart.
#[test]
fn an_update_shortens_the_locations_of_several_plugins() {
    let locations = ["issues", "reviews", "deploys", "metrics", "notes", "more"].map(|name| {
        format!(
            "git://plugin?repo=https%3A%2F%2Fgithub.com%2Facme-tools%2F{name}&entrypoint=plugin.kdl"
        )
    });
    let names = loading_names(&locations.each_ref().map(String::as_str));
    assert_eq!(
        names,
        [
            "plugin_1 (…ools/issues)",
            "plugin_2 (…ols/reviews)",
            "plugin_3 (…ols/deploys)",
            "plugin_4 (…ols/metrics)",
            "plugin_5 (…tools/notes)",
            "1 more",
        ]
    );
}
