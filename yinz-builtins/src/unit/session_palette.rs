use super::*;
use std::{collections::BTreeMap, time::Duration};
use yinz_plugin_sdk::{
    json,
    palette::{self, Command, Context, Root},
    protocol::decode_typed_reply,
    testing::{parent, Harness},
    types::{command_palette::MAX_DISPLAY_BYTES, data::EventType, session_destination::Entry},
    Capabilities, CommandType, Host, Plugin, TypedReply,
};

fn actor(id: u32, generation: u32) -> Actor {
    Actor {
        id,
        generation: Some(format!("00000000-0000-0000-0000-{generation:012x}")),
    }
}

fn scope() -> Scope {
    Scope {
        registration: "palette:1".into(),
        opening: 1,
        view: 1,
        revision: 0,
    }
}

fn entry(destination: Destination, name: Option<&str>, status: &str) -> Entry {
    Entry {
        destination,
        name: name.map(str::to_owned),
        status: status.into(),
        current: false,
        saved: false,
    }
}

fn inventory(entries: Vec<Entry>) -> Inventory {
    Inventory {
        current_machine: Destination::Remote("attached-host".into()),
        entries,
        current_server_only: false,
    }
}

fn tab(id: usize, position: usize, name: &str) -> TabInfo {
    TabInfo {
        tab_id: TabId::new(id),
        position: TabPosition::new(position),
        name: name.into(),
        ..Default::default()
    }
}

fn pane(id: PaneId, title: &str) -> PaneInfo {
    let mut pane = PaneInfo {
        id,
        title: title.into(),
        ..Default::default()
    };
    pane.focus.is_selectable = true;
    pane
}

fn session(name: &str, current: bool) -> SessionInfo {
    SessionInfo {
        name: SessionName::new(name),
        is_current_session: current,
        ..Default::default()
    }
}

fn observation<'a>(
    snapshot: &'a SessionListSnapshot,
    inventory: Option<&'a Inventory>,
) -> Observation<'a> {
    Observation {
        sessions: snapshot,
        inventory: inventory.map(Ok),
    }
}

fn selection(choice: &Choice) -> &Selection {
    let Action::Select(selection) = &choice.action else {
        panic!("expected destination")
    };
    selection
}

fn link(choice: &Choice) -> &PageLink {
    let Action::Navigate(link) = &choice.action else {
        panic!("expected page link")
    };
    link
}

fn poll_id(command: ScopedCommand, actor: &Actor) -> String {
    assert_eq!(&command.actor, actor);
    let PluginCommand::GetSessionInventory(id) = command.command else {
        panic!("expected inventory poll")
    };
    assert!(!id.is_empty() && id.len() <= 128);
    id
}

fn assert_cancel(cleanup: Option<ScopedCommand>, actor: &Actor, id: &str) {
    let cleanup = cleanup.expect("expected inventory cleanup");
    assert_eq!(&cleanup.actor, actor);
    assert_eq!(
        cleanup.command,
        PluginCommand::SwitchSessionDestination(SwitchRequest::Cancel(id.into()))
    );
}

struct PickerTest {
    model: Pickers,
    actor: Actor,
    scope: Scope,
    source: Source,
}

impl PickerTest {
    fn new(kind: Kind) -> Self {
        let actor = actor(1, 1);
        let scope = scope();
        let mut model = Pickers::default();
        let (source, cleanup) = model.open(&actor, &scope, kind);
        assert!(cleanup.is_none());
        Self {
            model,
            actor,
            scope,
            source,
        }
    }

    fn begin(&mut self) -> Invocation {
        self.scope.revision += 1;
        self.model
            .begin(&self.actor, &self.scope, &self.source)
            .unwrap()
    }

    fn page(&mut self, query: &str, observation: Observation<'_>) -> Vec<Choice> {
        let invocation = self.begin();
        assert_eq!(
            self.model.poll(&invocation).is_some(),
            self.source.picker.kind.uses_inventory()
        );
        self.model.page(&invocation, query, observation).unwrap()
    }

    fn resolve(&mut self, choice: &Choice, observation: Observation<'_>) -> Result<Intent, String> {
        let invocation = self.begin();
        assert_eq!(
            self.model.poll(&invocation).is_some(),
            self.source.picker.kind.uses_inventory()
        );
        self.model
            .resolve(&invocation, selection(choice), observation)
    }

    fn navigate(&mut self, choice: &Choice, query: &str) {
        let (source, initial_query) = self
            .model
            .navigate(&self.actor, &self.scope, link(choice))
            .unwrap();
        assert_eq!(initial_query, query);
        self.source = source;
        self.scope.view += 1;
    }
}

fn candidate(destination: Destination, name: &str, saved: bool) -> Intent {
    Intent::PrepareCandidate(SwitchTarget {
        destination,
        name: name.into(),
        saved,
    })
}

fn switch(name: &str, position: Option<usize>, pane: Option<PaneId>) -> Intent {
    Intent::ServerSwitch(ConnectToSession {
        name: Some(SessionName::new(name)),
        tab_position: position.map(TabPosition::new),
        pane_id: pane,
        ..Default::default()
    })
}

#[test]
fn searches_full_inventory_before_paging_and_preserves_ids_on_refresh() {
    let snapshot = SessionListSnapshot::default();
    let mut inventory = inventory(
        (0..205)
            .rev()
            .map(|n| {
                entry(
                    Destination::Local,
                    Some(&format!("session-{n:03}")),
                    "Running",
                )
            })
            .collect(),
    );
    let mut test = PickerTest::new(Kind::Sessions);
    let first = test.page("SS", observation(&snapshot, Some(&inventory)));
    assert_eq!(first.len(), 99);
    assert_eq!(first[0].label, "Local \\/ session\\-000");
    assert_eq!(first.last().unwrap().id, "page:next");
    test.navigate(first.last().unwrap(), "SS");
    let second = test.page("SS", observation(&snapshot, Some(&inventory)));
    assert_eq!(second.len(), 100);
    assert!(second[0].label.ends_with("098"));
    assert_eq!(second[98].id, "page:previous");
    assert_eq!(second[99].id, "page:next");
    assert_eq!(
        test.resolve(&second[0], observation(&snapshot, Some(&inventory))),
        Ok(candidate(Destination::Local, "session-098", false))
    );

    inventory.entries.reverse();
    assert_eq!(
        test.page("SS", observation(&snapshot, Some(&inventory)))[0].id,
        second[0].id
    );
    let edited = test.page("session", observation(&snapshot, Some(&inventory)));
    assert_eq!(edited[0].id, first[0].id);
    test.navigate(edited.last().unwrap(), "session");
    let mut shrunk = inventory.clone();
    shrunk.entries.truncate(98);
    let page = test.page("session", observation(&snapshot, Some(&shrunk)));
    assert_eq!(page.len(), 98);
    assert_eq!(page[0].id, first[0].id);
    shrunk.entries.clear();
    assert!(test
        .page("SS", observation(&snapshot, Some(&shrunk)))
        .is_empty());

    let late = test.page("SESS204", observation(&snapshot, Some(&inventory)));
    assert_eq!(late.len(), 1);
    assert!(late[0].label.ends_with("204"));
    let reset = test.page("", observation(&snapshot, Some(&inventory)));
    assert!(reset[0].label.ends_with("000"));
}

#[test]
fn models_status_rows_and_server_metadata_without_merging_equal_display_names() {
    let current = Destination::CurrentServer;
    let remote = Destination::Remote("attached-\x1b[31mhost".into());
    let mut state = session("same", true);
    state.connected_clients = 2;
    state.creation_time = Duration::from_secs(11);
    state.tabs.push(tab(3, 0, "Visible name"));
    let mut suppressed = pane(PaneId::from_legacy(2, false), "hidden");
    suppressed.focus.is_suppressed = true;
    state.panes.panes.insert(
        TabPosition::new(0),
        vec![
            pane(PaneId::from_legacy(1, false), "visible"),
            suppressed,
            PaneInfo::default(),
        ],
    );
    let snapshot = SessionListSnapshot {
        live_sessions: vec![state],
        resurrectable_sessions: vec![
            (SessionName::new("same"), Duration::from_secs(6)),
            (SessionName::new("old"), Duration::from_secs(7)),
        ],
    };
    let mut inventory = inventory(vec![
        Entry {
            current: true,
            ..entry(current.clone(), Some("same"), "Current session")
        },
        Entry {
            saved: true,
            ..entry(current.clone(), Some("same"), "Saved")
        },
        Entry {
            saved: true,
            ..entry(current, Some("old"), "Saved")
        },
        entry(remote.clone(), Some("same"), "Running"),
        entry(Destination::Local, None, "Loading"),
        entry(
            Destination::Remote("empty".into()),
            None,
            "No live sessions",
        ),
        entry(
            Destination::Remote("failed".into()),
            None,
            "Discovery failed",
        ),
    ]);
    let mut test = PickerTest::new(Kind::Sessions);
    let obs = || observation(&snapshot, Some(&inventory));
    let page = test.page("same", obs());
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].label, page[1].label);
    assert_ne!(page[0].id, page[1].id);
    let running = test.page("clients 2", obs());
    assert_eq!(running.len(), 1);
    assert!(running[0]
        .description
        .contains("Tabs\\: 1 · Panes\\: 1 · Clients\\: 2"));
    assert!(running[0].description.contains("Created 11s ago"));
    assert_eq!(
        test.resolve(&running[0], obs()),
        Ok(Intent::AlreadyAttached)
    );
    let saved = test.page("created 7s", obs());
    assert_eq!(saved.len(), 1);
    assert!(saved[0].label.ends_with("old"));
    assert_eq!(test.page("nolivesessions", obs()).len(), 1);
    let loading_id = test.page("Loading", obs())[0].id.clone();
    for message in ["Loading", "Discovery failed"] {
        let rows = test.page(message, obs());
        assert_eq!(rows.len(), 1);
        assert_eq!(test.resolve(&rows[0], obs()), Err(message.into()));
    }
    let remote_row = page.iter().find(|row| row.id != running[0].id).unwrap();
    assert_eq!(
        test.resolve(remote_row, obs()),
        Ok(candidate(remote, "same", false))
    );
    let local = inventory
        .entries
        .iter_mut()
        .find(|entry| entry.destination == Destination::Local)
        .unwrap();
    *local = entry(Destination::Local, Some("finished"), "Running");
    assert!(test
        .page("", observation(&snapshot, Some(&inventory)))
        .iter()
        .all(|choice| choice.id != loading_id));
    assert_eq!(
        test.page("finished", observation(&snapshot, Some(&inventory)))
            .len(),
        1
    );
}

#[test]
fn long_discovery_status_labels_keep_distinguishing_host_text() {
    let snapshot = SessionListSnapshot::default();
    let prefix = "common".repeat(48);
    let hosts = [
        ("east", "Discovery failed"),
        ("north", "Loading"),
        ("west", "No live sessions"),
    ];
    let inventory = inventory(
        hosts
            .iter()
            .map(|(region, status)| {
                entry(
                    Destination::Remote(format!("{prefix}-{region}")),
                    None,
                    status,
                )
            })
            .collect(),
    );
    let obs = || observation(&snapshot, Some(&inventory));
    let mut test = PickerTest::new(Kind::Sessions);
    let rows = test.page("", obs());
    assert_eq!(rows.len(), hosts.len());
    for (row, (region, status)) in rows.iter().zip(hosts) {
        assert!(row.label.contains(region), "{}", row.label);
        assert_eq!(row.description, status);
        assert_eq!(test.resolve(row, obs()), Err(status.into()));
        let matched = test.page(&format!("{prefix}-{region}"), obs());
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, row.id);
        assert_eq!(matched[0].label, row.label);
    }

    let mut loading = inventory.clone();
    loading.entries.truncate(2);
    loading.entries[0].status = "Loading".into();
    let mut test = PickerTest::new(Kind::Sessions);
    let before = test.page("", observation(&snapshot, Some(&loading)));
    assert_eq!(before.len(), 2);
    assert!(before[0].label.contains("east"));

    let mut refreshed = loading;
    refreshed.entries[0].status = "Discovery failed".into();
    refreshed.entries[1].name = Some("work".into());
    refreshed.entries[1].status = "Running".into();
    let after = || observation(&snapshot, Some(&refreshed));
    let rows = test.page("", after());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, before[0].id);
    assert_eq!(rows[0].label, before[0].label);
    assert_eq!(rows[0].description, "Discovery failed");
    assert_eq!(
        test.resolve(&rows[0], after()),
        Err("Discovery failed".into())
    );
    let matched = test.page(&format!("{prefix}-east"), after());
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].id, rows[0].id);

    let middle = "z".repeat(30);
    let tail = "y".repeat(32);
    let aliases = ["east", "west"].map(|region| {
        [
            format!("{prefix}-{region}-{middle}-a-{tail}-{region}-failed.net"),
            format!("{prefix}-{region}-{middle}-a-{tail}-{region}-ready.net"),
            format!("{prefix}-{region}-{middle}-b-{tail}-scanning.net"),
        ]
    });
    let mut mixed = Inventory {
        entries: aliases
            .iter()
            .flatten()
            .map(|alias| entry(Destination::Remote(alias.clone()), None, "loading…"))
            .collect(),
        ..refreshed
    };
    let loading = test.page("Loading", observation(&snapshot, Some(&mixed)));
    let failure = "discovery failed; check SSH and Yinz versions";
    let (groups, _) = mixed.entries.as_chunks_mut::<3>();
    for ([failed, ready, _], name) in groups.iter_mut().zip(["build", "deploy"]) {
        failed.status = failure.into();
        ready.name = Some(name.into());
        ready.status = "Running".into();
    }
    let obs = || observation(&snapshot, Some(&mixed));
    let failed = test.page("Discovery failed", obs());
    assert_eq!(failed.len(), 2);
    for (index, region) in ["east", "west"].into_iter().enumerate() {
        let row = &failed[index];
        assert!(row.label.contains(region), "{}", row.label);
        assert_eq!(row.id, loading[3 * index].id);
        let matched = test.page(&aliases[index][0], obs());
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, row.id);
        assert_eq!(test.resolve(row, obs()), Err(failure.into()));
    }
}

#[test]
fn saved_only_uses_server_snapshot_without_discovery() {
    let mut snapshot = SessionListSnapshot {
        live_sessions: vec![session("shadowed", false)],
        resurrectable_sessions: vec![
            (SessionName::new("shadowed"), Duration::ZERO),
            (SessionName::new("old"), Duration::from_secs(7)),
        ],
    };
    let mut test = PickerTest::new(Kind::Saved);
    let invocation = test.begin();
    assert!(test.model.poll(&invocation).is_none());
    let rows = test
        .model
        .page(&invocation, "", observation(&snapshot, None))
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].label.ends_with("old"));
    assert!(rows[0].description.contains("Created 7s ago"));
    assert_eq!(
        test.resolve(
            &rows[0],
            Observation {
                sessions: &snapshot,
                inventory: Some(Err("Inventory timed out".into())),
            }
        ),
        Ok(candidate(Destination::CurrentServer, "old", true))
    );
    snapshot.live_sessions.push(session("old", false));
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Err(STALE_SESSION.into())
    );
    snapshot.live_sessions.pop();
    snapshot.resurrectable_sessions.pop();
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Err(STALE_SESSION.into())
    );
    assert!(test.model.release(&test.actor, &test.source).is_none());
}

#[test]
fn same_name_on_local_and_ssh_alias_local_has_distinct_visible_routes() {
    let snapshot = SessionListSnapshot::default();
    let ssh = Destination::Remote("Local".into());
    let inventory = inventory(vec![
        entry(Destination::Local, Some("work"), "Running"),
        entry(ssh.clone(), Some("work"), "Running"),
    ]);
    let obs = || observation(&snapshot, Some(&inventory));
    let mut test = PickerTest::new(Kind::Sessions);
    let rows = test.page("work", obs());
    assert_eq!(rows.len(), 2);
    assert!(rows[0].label.starts_with("Local "));
    assert!(rows[1].label.starts_with("SSH Local "));
    assert_eq!(
        test.resolve(&rows[0], obs()),
        Ok(candidate(Destination::Local, "work", false))
    );
    let ssh_rows = test.page("ssh local", obs());
    assert_eq!(ssh_rows.len(), 1);
    assert_eq!(ssh_rows[0].id, rows[1].id);
    assert_eq!(
        test.resolve(&ssh_rows[0], obs()),
        Ok(candidate(ssh, "work", false))
    );
}

#[test]
fn long_ssh_aliases_keep_session_names_and_distinguish_clipped_label_collisions() {
    let snapshot = SessionListSnapshot::default();
    let prefix = "common".repeat(43);
    let padding = "x".repeat(245);
    let interior = "z".repeat(235);
    let common = "x".repeat(24);
    let tail = "x".repeat(230);
    let neighbor = "z".repeat(40);
    let east = format!("{common}east{tail}");
    let west = format!("{common}west{tail}");
    for expected in [
        vec![
            (format!("{prefix}-a"), "work", "-a"),
            (format!("{prefix}-b"), "work", "-b"),
        ],
        vec![
            (format!("{prefix}a-same-host-tail"), "work", "a-same"),
            (format!("{prefix}b-same-host-tail"), "work", "b-same"),
        ],
        vec![
            (
                format!("same-host-head-a-{padding}-same-host-tail"),
                "work",
                "head-a",
            ),
            (
                format!("same-host-head-b-{padding}-same-host-tail"),
                "work",
                "head-b",
            ),
        ],
        vec![
            (
                format!("shared-prefix-east-{interior}-shared-suffix"),
                "work",
                "east",
            ),
            (
                format!("shared-prefix-west-{interior}-shared-suffix"),
                "work",
                "west",
            ),
        ],
        vec![
            (prefix.clone(), "build", "common"),
            (prefix.clone(), "review", "common"),
        ],
        vec![
            (
                format!("{prefix}east-{neighbor}a-same-host-tail"),
                "work",
                "east",
            ),
            (
                format!("{prefix}east-{neighbor}b-same-host-tail"),
                "review",
                "east",
            ),
            (
                format!("{prefix}west-{neighbor}a-same-host-tail"),
                "work",
                "west",
            ),
            (
                format!("{prefix}west-{neighbor}b-same-host-tail"),
                "review",
                "west",
            ),
        ],
        vec![
            (east.clone(), "build", "east"),
            (east, "review", "east"),
            (west.clone(), "build", "west"),
            (west, "review", "west"),
        ],
    ] {
        let inventory = inventory(
            expected
                .iter()
                .map(|(alias, name, _)| {
                    entry(Destination::Remote(alias.clone()), Some(name), "Running")
                })
                .collect(),
        );
        let obs = || observation(&snapshot, Some(&inventory));
        let mut test = PickerTest::new(Kind::Sessions);
        let rows = test.page("", obs());
        assert_eq!(rows.len(), expected.len());
        let mut labels = HashSet::new();
        for (row, (alias, name, difference)) in rows.iter().zip(expected) {
            assert!(labels.insert(&row.label));
            assert!(
                row.label.contains(&escape_literal(difference)),
                "{}",
                row.label
            );
            assert!(row.label.ends_with(name), "{}", row.label);
            assert_eq!(row.description, "Running");
            assert_eq!(
                test.resolve(row, obs()),
                Ok(candidate(Destination::Remote(alias.clone()), name, false))
            );
            let matched = test.page(&format!("{alias} / {name}"), obs());
            assert_eq!(matched.len(), 1);
            assert_eq!(matched[0].id, row.id);
            assert_eq!(matched[0].label, row.label);
            assert!(test
                .page(name, obs())
                .iter()
                .any(|choice| { choice.id == row.id && choice.label == row.label }));
        }
    }
}

#[test]
fn disambiguates_repeated_excerpts_at_multibyte_alias_differences() {
    let snapshot = SessionListSnapshot::default();
    let prefix = "common".repeat(43);
    let middle = "z".repeat(32);
    let differences = ['é', 'ê', 'é', 'ê'];
    let aliases = ["a", "a", "b", "b"]
        .into_iter()
        .zip(differences)
        .map(|(group, ch)| format!("{prefix}{group}{middle}{ch}-same-host-tail"));
    let inventory = inventory(
        aliases
            .map(|alias| entry(Destination::Remote(alias), Some("work"), "Running"))
            .collect(),
    );
    let obs = || observation(&snapshot, Some(&inventory));
    let mut test = PickerTest::new(Kind::Sessions);
    let rows = test.page("work", obs());
    assert_eq!(rows.len(), differences.len());
    let mut labels = HashSet::new();
    for ((row, entry), ch) in rows.iter().zip(&inventory.entries).zip(differences) {
        assert!(labels.insert(&row.label));
        assert!(row.label.contains(ch) && row.label.ends_with("work"));
        assert_eq!(
            test.resolve(row, obs()),
            Ok(candidate(entry.destination.clone(), "work", false))
        );
    }
}

#[test]
fn revalidates_named_rows_against_fresh_polls_and_exact_destinations() {
    let snapshot = SessionListSnapshot::default();
    let remote = Destination::Remote("remembered".into());
    let current_row = entry(Destination::CurrentServer, Some("same"), "Running");
    let remote_row = entry(remote.clone(), Some("same"), "Running");
    let loading = inventory(vec![
        current_row.clone(),
        entry(remote.clone(), None, "Loading"),
    ]);
    let discovered = inventory(vec![current_row, remote_row.clone()]);
    // The host re-merges its own sessions while completed remote observations stay cached.
    let refreshed = inventory(vec![remote_row]);
    let mut test = PickerTest::new(Kind::Sessions);
    let page = test.page("same", observation(&snapshot, Some(&loading)));
    assert_eq!(page.len(), 1);
    let complete = test.page("same", observation(&snapshot, Some(&discovered)));
    assert_eq!(complete.len(), 2);
    assert_eq!(complete[0].id, page[0].id);
    assert_eq!(
        test.resolve(&complete[0], observation(&snapshot, Some(&refreshed))),
        Err(STALE_SESSION.into())
    );
    assert_eq!(
        test.resolve(&complete[1], observation(&snapshot, Some(&refreshed))),
        Ok(candidate(remote, "same", false))
    );

    let unpolled = test.begin();
    assert!(test
        .model
        .resolve(
            &unpolled,
            selection(&complete[1]),
            observation(&snapshot, Some(&refreshed))
        )
        .is_err());
    let failed = test.begin();
    assert!(test.model.poll(&failed).is_some());
    assert_eq!(
        test.model.resolve(
            &failed,
            selection(&complete[1]),
            Observation {
                sessions: &snapshot,
                inventory: Some(Err("Inventory timed out".into())),
            }
        ),
        Err("Inventory timed out".into())
    );
}

#[test]
fn refreshed_kind_transition_requires_reopening() {
    let live = SessionListSnapshot {
        live_sessions: vec![session("same", false)],
        ..Default::default()
    };
    let saved = SessionListSnapshot {
        resurrectable_sessions: vec![(SessionName::new("same"), Duration::ZERO)],
        ..Default::default()
    };
    for old_client in [false, true] {
        let running = Inventory {
            current_server_only: old_client,
            ..inventory(vec![entry(
                Destination::CurrentServer,
                Some("same"),
                "Running",
            )])
        };
        let checkpoint = Inventory {
            entries: vec![Entry {
                saved: true,
                status: "Saved".into(),
                ..running.entries[0].clone()
            }],
            ..running.clone()
        };
        for new_saved in [false, true] {
            let (old_snapshot, old_inventory, new_snapshot, new_inventory) = if new_saved {
                (&live, &running, &saved, &checkpoint)
            } else {
                (&saved, &checkpoint, &live, &running)
            };
            let before = || observation(old_snapshot, Some(old_inventory));
            let after = || observation(new_snapshot, Some(new_inventory));
            let mut test = PickerTest::new(Kind::Sessions);
            let first = test.page("same", before());
            assert_eq!(test.resolve(&first[0], after()), Err(STALE_SESSION.into()));
            let missing = Inventory {
                entries: vec![],
                ..new_inventory.clone()
            };
            assert_eq!(
                test.resolve(&first[0], observation(new_snapshot, Some(&missing))),
                Err(STALE_SESSION.into())
            );
            let refreshed = test.page("same", after());
            // Enter can invoke the sole visible row immediately after a refresh.
            assert_eq!(refreshed.len(), 1);
            assert_eq!(
                test.resolve(&refreshed[0], after()),
                Err(CHANGED_KIND.into())
            );
            assert_eq!(refreshed[0].id, first[0].id);
            assert_eq!(test.resolve(&first[0], after()), Err(STALE_SESSION.into()));
            assert!(test
                .page("same", observation(new_snapshot, Some(&missing)))
                .is_empty());
            let next_refresh = test.page("same", after());
            assert!(test.resolve(&next_refresh[0], after()).is_err());

            let (reopened, cleanup) = test.model.open(&test.actor, &test.scope, Kind::Sessions);
            assert_cancel(cleanup, &test.actor, &test.source.picker.request_id);
            test.source = reopened;
            let expected = || {
                if old_client {
                    switch("same", None, None)
                } else {
                    candidate(Destination::CurrentServer, "same", new_saved)
                }
            };
            let fresh = test.page("same", after());
            assert_eq!(test.resolve(&fresh[0], after()), Ok(expected()));

            let mut filtered = PickerTest::new(Kind::Sessions);
            assert!(filtered.page("zzz", before()).is_empty());
            let first_visible = filtered.page("same", after());
            assert_eq!(first_visible.len(), 1);
            assert_eq!(filtered.resolve(&first_visible[0], after()), Ok(expected()));

            let mut crowded = old_inventory.clone();
            crowded.entries.extend((0..PAGE_SIZE).map(|n| {
                entry(
                    Destination::CurrentServer,
                    Some(&format!("other-{n:03}")),
                    "Running",
                )
            }));
            let mut paged = PickerTest::new(Kind::Sessions);
            let first_page = paged.page("", observation(old_snapshot, Some(&crowded)));
            assert_eq!(first_page.len(), PAGE_SIZE + 1);
            assert_eq!(first_page[PAGE_SIZE].id, "page:next");
            assert!(first_page.iter().all(|row| !row.label.ends_with("same")));
            let first_visible = paged.page("same", after());
            assert_eq!(first_visible.len(), 1);
            assert_eq!(paged.resolve(&first_visible[0], after()), Ok(expected()));
        }
    }
}

#[test]
fn running_summary_filter_keeps_shown_session_after_it_becomes_saved() {
    let mut snapshot = SessionListSnapshot {
        live_sessions: vec![session("archive", false), session("work", false)],
        ..Default::default()
    };
    let mut inventory = inventory(vec![
        entry(Destination::CurrentServer, Some("archive"), "Running"),
        entry(Destination::CurrentServer, Some("work"), "Running"),
    ]);
    inventory.entries.extend((0..PAGE_SIZE).map(|n| {
        entry(
            Destination::Remote("other".into()),
            Some(&format!("reopen-switch-{n:03}")),
            "Running",
        )
    }));
    let mut test = PickerTest::new(Kind::Sessions);
    let before = || observation(&snapshot, Some(&inventory));
    let running = test.page("running tabs", before());
    assert_eq!(running.len(), 2);
    assert!(running[0].label.ends_with("archive"));
    let mut paged = PickerTest::new(Kind::Sessions);
    assert_eq!(paged.page("archive", before()).len(), 1);
    let full_page = paged.page("switch", before());
    assert_eq!(full_page.len(), PAGE_SIZE);

    snapshot.live_sessions.remove(0);
    snapshot
        .resurrectable_sessions
        .push((SessionName::new("archive"), Duration::ZERO));
    inventory.entries[0].saved = true;
    inventory.entries[0].status = "Saved".into();
    let after = || observation(&snapshot, Some(&inventory));
    for query in ["switch", "reopen"] {
        let refreshed = paged.page(query, after());
        assert!(refreshed
            .iter()
            .map(|row| &row.id)
            .eq(full_page.iter().map(|row| &row.id)));
    }

    let refreshed = test.page("running tabs", after());
    let archive = refreshed
        .iter()
        .find(|row| row.id == running[0].id)
        .expect("the highlighted row must survive the status and summary filter");
    assert!(archive.description.contains("Reopen Switch session"));
    assert_eq!(test.resolve(archive, after()), Err(CHANGED_KIND.into()));
    let work = refreshed
        .iter()
        .find(|row| row.id == running[1].id)
        .unwrap();
    assert_eq!(
        test.resolve(work, after()),
        Ok(candidate(Destination::CurrentServer, "work", false))
    );
}

#[test]
fn decodes_inventory_modes_and_preserves_successful_legacy_and_saved_routes() {
    let snapshot = SessionListSnapshot {
        live_sessions: vec![session("running", false)],
        resurrectable_sessions: vec![(SessionName::new("saved"), Duration::ZERO)],
    };
    let mut wire = json!({
        "current_machine": {"Remote": "attached-host"},
        "entries": [
            {"destination": "CurrentServer", "name": "running", "status": "Running", "current": false, "saved": false},
            {"destination": "CurrentServer", "name": "saved", "status": "Saved", "current": false, "saved": true}
        ]
    });
    let decode = |wire| {
        let TypedReply::Inventory(inventory) =
            decode_typed_reply(&CommandType::GetSessionInventory, wire).unwrap()
        else {
            panic!("expected decoded inventory")
        };
        inventory
    };
    let modern = decode(wire.clone());
    assert!(!modern.current_server_only);
    wire["current_server_only"] = json!(true);
    wire["current_machine"] = json!("CurrentServer");
    let legacy = decode(wire);
    assert!(legacy.current_server_only);

    let mut test = PickerTest::new(Kind::Sessions);
    let modern_obs = || observation(&snapshot, Some(&modern));
    let legacy_obs = || observation(&snapshot, Some(&legacy));
    let page = test.page("", modern_obs());
    assert_eq!(
        test.resolve(&page[0], modern_obs()),
        Ok(candidate(Destination::CurrentServer, "running", false))
    );
    assert_eq!(
        test.resolve(&page[1], modern_obs()),
        Ok(candidate(Destination::CurrentServer, "saved", true))
    );
    assert_eq!(
        test.resolve(&page[1], legacy_obs()),
        Err(STALE_SESSION.into())
    );
    let page = test.page("", legacy_obs());
    assert_eq!(
        test.resolve(&page[0], legacy_obs()),
        Ok(switch("running", None, None))
    );
    assert_eq!(
        test.resolve(&page[1], legacy_obs()),
        Ok(switch("saved", None, None))
    );
    let mut shadowed = snapshot.clone();
    shadowed.live_sessions.push(session("saved", false));
    assert_eq!(
        test.resolve(&page[1], observation(&shadowed, Some(&legacy))),
        Err(STALE_SESSION.into())
    );
    let no_longer_running = SessionListSnapshot::default();
    assert_eq!(
        test.resolve(&page[0], observation(&no_longer_running, Some(&legacy))),
        Err(STALE_SESSION.into())
    );

    let invalid = inventory(vec![Entry {
        saved: true,
        ..entry(
            Destination::Remote("other-host".into()),
            Some("saved"),
            "Saved",
        )
    }]);
    let page = test.page("", observation(&snapshot, Some(&invalid)));
    assert_eq!(
        test.resolve(&page[0], observation(&snapshot, Some(&invalid))),
        Err(STALE_SESSION.into())
    );
}

#[test]
fn local_tabs_resolve_by_unique_id_across_reorder_and_removal() {
    let mut current = session("current", true);
    current.tabs.push(tab(8, 0, "My tab"));
    let mut sibling = session("sibling", false);
    sibling.tabs = vec![tab(10, 0, "First tab"), tab(11, 1, "Second tab")];
    let mut snapshot = SessionListSnapshot {
        live_sessions: vec![sibling, current],
        ..Default::default()
    };
    let mut test = PickerTest::new(Kind::Tabs);
    let rows = test.page("", observation(&snapshot, None));
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Ok(Intent::FocusTab(TabId::new(8)))
    );
    assert_eq!(
        test.resolve(&rows[1], observation(&snapshot, None)),
        Ok(switch("sibling", Some(0), None))
    );
    snapshot.live_sessions[0].tabs[0].position = TabPosition::new(1);
    snapshot.live_sessions[0].tabs[1].position = TabPosition::new(0);
    assert_eq!(
        test.resolve(&rows[1], observation(&snapshot, None)),
        Ok(switch("sibling", Some(1), None))
    );
    assert_eq!(
        test.page("", observation(&snapshot, None))[2].id,
        rows[1].id
    );
    snapshot.live_sessions[0].tabs.remove(0);
    assert_eq!(
        test.resolve(&rows[1], observation(&snapshot, None)),
        Err("Tab no longer exists".into())
    );
}

#[test]
fn long_find_tab_labels_keep_distinct_positions() {
    let title = format!("{} shared title", "é".repeat(144));
    let mut current = session("current", true);
    current.tabs = vec![tab(8, 0, &title), tab(14, 1, &title)];
    let snapshot = SessionListSnapshot {
        live_sessions: vec![current],
        ..Default::default()
    };
    let obs = || observation(&snapshot, None);
    let mut test = PickerTest::new(Kind::Tabs);
    let rows = test.page("shared title", obs());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].description, rows[1].description);
    for (index, (row, id)) in rows.iter().zip([8, 14]).enumerate() {
        let number = index + 1;
        assert!(row.label.starts_with(&format!("Tab {number} · ")));
        assert!(row.label.ends_with('…'));
        assert_eq!(
            test.resolve(row, obs()),
            Ok(Intent::FocusTab(TabId::new(id)))
        );
        for query in [
            format!("Tab {number} current"),
            format!("Tab {number} · current"),
            format!("Tab {number} current shared title"),
            format!("shared title (tab {number})"),
        ] {
            let matched = test.page(&query, obs());
            assert_eq!(matched.len(), 1, "{query}");
            assert_eq!(matched[0].id, row.id);
        }
    }
}

#[test]
fn duplicate_checkpoint_tab_ids_block_tab_focus_but_allow_unique_pane_focus() {
    let mut sibling = session("sibling", false);
    sibling.tabs = vec![tab(0, 0, "First"), tab(9, 1, "Second")];
    let mut snapshot = SessionListSnapshot {
        live_sessions: vec![sibling],
        ..Default::default()
    };
    let mut test = PickerTest::new(Kind::Tabs);
    let unique = test.page("", observation(&snapshot, None));
    // Checkpoints that omit both IDs decode to the same default ID.
    snapshot.live_sessions[0].tabs[1].tab_id = TabId::default();
    assert_eq!(
        test.resolve(&unique[0], observation(&snapshot, None)),
        Err(AMBIGUOUS_TAB.into())
    );
    let ambiguous = test.page("", observation(&snapshot, None));
    assert_eq!(ambiguous.len(), 2);
    assert_ne!(ambiguous[0].id, ambiguous[1].id);
    for row in ambiguous {
        assert_eq!(
            test.resolve(&row, observation(&snapshot, None)),
            Err(AMBIGUOUS_TAB.into())
        );
    }

    let id = PaneId::from_legacy(5, false);
    snapshot.live_sessions[0]
        .panes
        .panes
        .insert(TabPosition::new(1), vec![pane(id, "Second tab shell")]);
    let mut test = PickerTest::new(Kind::Panes);
    let rows = test.page("shell", observation(&snapshot, None));
    assert_eq!(rows.len(), 1);
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Ok(switch("sibling", None, Some(id)))
    );
    snapshot.live_sessions[0]
        .panes
        .panes
        .insert(TabPosition::new(0), vec![pane(id, "Duplicate shell")]);
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Err("This pane cannot be identified uniquely".into())
    );
}

#[test]
fn typed_pane_focus_checks_eligibility_and_follows_moves_within_the_session() {
    let terminal = PaneId::from_legacy(4, false);
    let plugin = PaneId::from_legacy(4, true);
    let mut local = session("local", true);
    let long_name = format!("{} displayed name", "é".repeat(144));
    local.tabs = vec![tab(8, 0, &long_name), tab(9, 1, "Secondary")];
    let mut term = pane(terminal, "fallback shell title");
    term.process.exited = true;
    term.process.exit_status = Some(6);
    let mut plugin_pane = pane(plugin, "raw plugin title");
    plugin_pane.display_title = Some("display plugin title".into());
    local
        .panes
        .panes
        .insert(TabPosition::new(0), vec![plugin_pane, term]);
    let mut snapshot = SessionListSnapshot {
        live_sessions: vec![local],
        ..Default::default()
    };
    let mut test = PickerTest::new(Kind::Panes);
    let rows = test.page("displayed name", observation(&snapshot, None));
    assert_eq!(rows.len(), 2);
    assert!(rows[0].label.contains("fallback shell title"));
    assert!(rows[0].description.starts_with("Tab 1 · Exited \\(6\\) · "));
    assert!(rows[0].description.ends_with('…'));
    assert!(rows[1].label.contains("display plugin title"));
    assert!(rows[1].description.starts_with("Tab 1 · Running · "));
    assert!(rows[1].description.ends_with('…'));
    for query in [
        "displayed name Exited (6)",
        "Tab 1 · Exited (6) · local",
        "Tab 1 · Exited (6) · local displayed name",
    ] {
        let exited = test.page(query, observation(&snapshot, None));
        assert_eq!(exited.len(), 1, "{query}");
        assert_eq!(exited[0].id, rows[0].id);
    }
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Ok(Intent::FocusPane(terminal))
    );
    assert_eq!(
        test.resolve(&rows[1], observation(&snapshot, None)),
        Ok(Intent::FocusPane(plugin))
    );
    let state = &mut snapshot.live_sessions[0];
    state.is_current_session = false;
    let original = state.panes.panes.get_mut(&TabPosition::new(0)).unwrap();
    let moved = original.remove(0);
    state.panes.panes.insert(TabPosition::new(1), vec![moved]);

    assert_eq!(
        test.resolve(&rows[1], observation(&snapshot, None)),
        Ok(switch("local", Some(0), Some(plugin)))
    );
    let refreshed = test.page("", observation(&snapshot, None));
    assert_eq!(refreshed.len(), 2);
    assert_eq!(refreshed[1].id, rows[1].id);
    assert!(refreshed[1].description.contains("Secondary"));
    assert_eq!(
        test.resolve(&refreshed[1], observation(&snapshot, None)),
        Ok(switch("local", Some(1), Some(plugin)))
    );
    snapshot.live_sessions[0]
        .panes
        .panes
        .get_mut(&TabPosition::new(0))
        .unwrap()[0]
        .focus
        .is_suppressed = true;
    assert!(test
        .resolve(&rows[0], observation(&snapshot, None))
        .is_err());
    assert_eq!(test.page("", observation(&snapshot, None)).len(), 1);
    snapshot.live_sessions[0]
        .panes
        .panes
        .get_mut(&TabPosition::new(1))
        .unwrap()[0]
        .focus
        .is_selectable = false;
    assert!(test
        .resolve(&rows[1], observation(&snapshot, None))
        .is_err());
    snapshot.live_sessions[0].panes.panes.clear();
    assert!(test
        .resolve(&rows[1], observation(&snapshot, None))
        .is_err());

    let local = &mut snapshot.live_sessions[0];
    local.is_current_session = true;
    let shared = "x".repeat(233);
    for (index, id) in [terminal, plugin].into_iter().enumerate() {
        let tab = &mut local.tabs[index];
        tab.name.clone_from(&shared);
        local
            .panes
            .panes
            .insert(tab.position, vec![pane(id, "shell")]);
    }
    let obs = || observation(&snapshot, None);
    let rows = test.page("shell", obs());
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].description, rows[1].description);
    for (index, id) in [terminal, plugin].into_iter().enumerate() {
        let number = index + 1;
        assert!(rows[index]
            .description
            .starts_with(&format!("Tab {number} · Running · ")));
        assert!(rows[index].description.ends_with('…'));
        for query in [
            format!("{shared} (tab {number})"),
            rows[index].description.clone(),
        ] {
            let matched = test.page(&query, obs());
            assert_eq!(matched.len(), 1, "{query}");
            assert_eq!(matched[0].id, rows[index].id);
        }
        assert_eq!(test.resolve(&rows[index], obs()), Ok(Intent::FocusPane(id)));
    }
}

#[test]
fn back_from_child_preserves_discovery_and_owner_release_cancels_once() {
    let snapshot = SessionListSnapshot::default();
    let inventory = inventory(
        (0..100)
            .map(|n| entry(Destination::Local, Some(&format!("work-{n:03}")), "Running"))
            .collect(),
    );
    let mut test = PickerTest::new(Kind::Sessions);
    let owner = test.source.clone();
    assert!(owner.owns_picker());
    let start = test.begin();
    let id = poll_id(test.model.poll(&start).unwrap(), &test.actor);
    let first = test
        .model
        .page(&start, "work", observation(&snapshot, Some(&inventory)))
        .unwrap();
    test.navigate(first.last().unwrap(), "work");
    assert!(!test.source.owns_picker());
    let child = test.source.clone();
    let child_query = test.begin();
    assert_eq!(
        poll_id(test.model.poll(&child_query).unwrap(), &test.actor),
        id
    );
    let page = test
        .model
        .page(
            &child_query,
            "work",
            observation(&snapshot, Some(&inventory)),
        )
        .unwrap();
    assert_eq!(page.len(), 3);
    assert!(page[0].label.ends_with("098"));

    assert!(test.model.release(&test.actor, &child).is_none());
    test.source = owner.clone();
    test.scope.view = 1;
    let again = test.page("work", observation(&snapshot, Some(&inventory)));
    test.navigate(again.last().unwrap(), "work");
    let again = test.begin();
    assert_eq!(poll_id(test.model.poll(&again).unwrap(), &test.actor), id);
    assert_cancel(test.model.release(&test.actor, &owner), &test.actor, &id);
    assert!(test.model.release(&test.actor, &owner).is_none());
    assert!(test.model.poll(&again).is_none());
    assert!(test
        .model
        .page(&again, "", observation(&snapshot, Some(&inventory)))
        .is_err());

    let (reopened, cleanup) = test.model.open(&test.actor, &test.scope, Kind::Sessions);
    assert!(cleanup.is_none());
    assert!(test.model.release(&test.actor, &owner).is_none());
    assert!(test.model.release(&test.actor, &child).is_none());
    assert!(test
        .model
        .navigate(&test.actor, &test.scope, link(first.last().unwrap()))
        .is_err());
    let fresh = test
        .model
        .begin(&test.actor, &test.scope, &reopened)
        .unwrap();
    let fresh_id = poll_id(test.model.poll(&fresh).unwrap(), &test.actor);
    assert_ne!(fresh_id, id);
    assert_cancel(
        test.model.release(&test.actor, &reopened),
        &test.actor,
        &fresh_id,
    );
}

#[test]
fn isolates_actors_openings_revisions_and_uncertain_inventory_dispatch() {
    let snapshot = SessionListSnapshot::default();
    let inventory = inventory(vec![entry(Destination::Local, Some("work"), "Running")]);
    let obs = || observation(&snapshot, Some(&inventory));
    let mut test = PickerTest::new(Kind::Sessions);
    let original = test.source.clone();
    let shown = test.page("", obs());
    let old = test.begin();
    let old_id = poll_id(test.model.poll(&old).unwrap(), &test.actor);
    let newer = test.begin();
    assert!(test.model.page(&old, "", obs()).is_err());
    assert!(test.model.poll(&old).is_none());
    assert!(test
        .model
        .begin(&test.actor, &old.scope, &original)
        .is_none());
    assert_eq!(
        poll_id(test.model.poll(&newer).unwrap(), &test.actor),
        old_id
    );
    test.model.cancel_query(&newer);
    assert!(test.model.page(&newer, "", obs()).is_err());
    let failed = test.begin();
    assert_eq!(
        poll_id(test.model.poll(&failed).unwrap(), &test.actor),
        old_id
    );
    assert_eq!(
        test.model
            .page(
                &failed,
                "",
                Observation {
                    sessions: &snapshot,
                    inventory: Some(Err("host timeout".into())),
                }
            )
            .unwrap_err(),
        "host timeout"
    );

    let other = actor(2, 2);
    let (other_source, cleanup) = test.model.open(&other, &test.scope, Kind::Sessions);
    assert!(cleanup.is_none());
    let other_call = test
        .model
        .begin(&other, &test.scope, &other_source)
        .unwrap();
    let other_id = poll_id(test.model.poll(&other_call).unwrap(), &other);
    assert_ne!(other_id, old_id);
    assert!(test.model.begin(&other, &test.scope, &original).is_none());
    assert!(test.model.release(&other, &original).is_none());
    let wrong_registration = Scope {
        registration: "wrong".into(),
        ..test.scope.clone()
    };
    let another_opening = Scope {
        opening: 2,
        ..test.scope.clone()
    };
    for scope in [&wrong_registration, &another_opening] {
        assert!(test.model.begin(&test.actor, scope, &original).is_none());
    }

    let reused = actor(test.actor.id, 3);
    let (replacement, cleanup) = test.model.open(&reused, &another_opening, Kind::Sessions);
    assert_cancel(cleanup, &test.actor, &old_id);
    assert!(test
        .model
        .begin(&test.actor, &test.scope, &original)
        .is_none());
    assert!(test.model.release(&reused, &original).is_none());
    let call = test
        .model
        .begin(&reused, &another_opening, &replacement)
        .unwrap();
    let new_id = poll_id(test.model.poll(&call).unwrap(), &reused);
    assert_ne!(new_id, old_id);
    assert!(test
        .model
        .resolve(&call, selection(&shown[0]), obs())
        .is_err());
    assert_eq!(test.model.page(&call, "", obs()).unwrap().len(), 1);
    assert!(test
        .model
        .resolve(&old, selection(&shown[0]), obs())
        .is_err());
    assert_cancel(test.model.release(&other, &other_source), &other, &other_id);
    assert_cancel(test.model.release(&reused, &replacement), &reused, &new_id);

    let (never_polled, cleanup) = test.model.open(&reused, &another_opening, Kind::Sessions);
    assert!(cleanup.is_none());
    assert!(test.model.release(&reused, &never_polled).is_none());
}

#[test]
fn full_long_text_page_fits_sdk_wire_and_selection_uses_unclipped_identity() {
    struct Guest(Vec<Choice>);
    impl Plugin for Guest {
        const CAPABILITIES: Capabilities = Capabilities {
            palette: true,
            ..Capabilities::NONE
        };
        fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
            let actions = self
                .0
                .iter()
                .map(|row| {
                    let mut choice = palette::Choice::new(&row.id, &row.label, |_, _| {
                        Ok(palette::Outcome::Close)
                    });
                    choice.description = row.description.clone();
                    choice
                })
                .collect();
            palette::register(host, "test", "Test", Root::Static(actions)).unwrap();
        }
    }

    let long = "é🙂\"\\*[]\n".repeat(180);
    let snapshot = SessionListSnapshot::default();
    let inventory = inventory(
        (0..205)
            .map(|n| {
                entry(
                    Destination::Remote(format!("{n:03}{long}")),
                    Some(&format!("{long}sentinel-{n:03}")),
                    &long,
                )
            })
            .collect(),
    );
    let mut test = PickerTest::new(Kind::Sessions);
    let obs = || observation(&snapshot, Some(&inventory));
    let page = test.page("", obs());
    test.navigate(page.last().unwrap(), "");
    let page = test.page("", obs());
    assert_eq!(page.len(), 100);
    assert_eq!(page[98].id, "page:previous");
    assert_eq!(page[99].id, "page:next");
    assert!(page[0].label.ends_with('…'));
    assert!(page[0].description.ends_with('…'));
    assert!(!page[0].label.contains("sentinel"));
    let wire = Reply::Actions {
        actions: page
            .iter()
            .enumerate()
            .map(|(i, row)| palette::Action {
                id: row.id.clone(),
                label: row.label.clone(),
                description: row.description.clone(),
                handle: format!("palette:{}", i + 2),
                aliases: vec![],
                cells: None,
            })
            .collect(),
    };
    wire.validate().unwrap();
    assert!(serde_json::to_vec(&wire).unwrap().len() < MAX_DISPLAY_BYTES);
    let mut harness = Harness::start(Guest(page), parent()).unwrap();
    harness
        .expect(
            PluginCommand::Subscribe([EventType::BeforeClose].into()),
            TypedReply::Unit(()),
        )
        .unwrap();
    harness
        .expect(
            PluginCommand::CommandPalette(Command::Register {
                id: "test".into(),
                title: "Test".into(),
                registration: scope().registration.clone(),
                static_actions: true,
            }),
            TypedReply::Unit(()),
        )
        .unwrap();
    assert_eq!(
        harness
            .register_provider(test.actor.clone(), "test")
            .unwrap(),
        scope().registration
    );
    harness
        .expect(
            PluginCommand::CommandPalette(Command::Reply {
                scope: scope(),
                result: Ok(wire),
            }),
            TypedReply::Unit(()),
        )
        .unwrap();
    harness
        .discover(
            test.actor.clone(),
            scope(),
            Context {
                client_id: test.actor.id,
                pane_id: PaneId::default(),
                tab_id: 0,
                current_project: None,
                timezone: None,
                viewport: None,
            },
            "",
            None,
        )
        .unwrap();
    harness.verify().unwrap();

    let matched = test.page("SENTINEL-204", obs());
    assert_eq!(matched.len(), 1);
    assert_eq!(
        test.resolve(&matched[0], obs()),
        Ok(candidate(
            Destination::Remote(format!("204{long}")),
            &format!("{long}sentinel-204"),
            false,
        ))
    );
}

#[test]
fn oversized_initial_query_cannot_open_a_page_and_production_still_uses_steel() {
    let test = PickerTest::new(Kind::Sessions);
    let link = PageLink {
        picker: test.source.picker.clone(),
        page: 1,
        query: "\"".repeat(MAX_DISPLAY_BYTES / 2),
    };
    assert!(test
        .model
        .navigate(&test.actor, &test.scope, &link)
        .unwrap_err()
        .contains("exceeds 256 KiB"));
    assert_eq!(
        crate::lookup("session-palette").unwrap().destination,
        crate::Destination::Steel
    );
}
