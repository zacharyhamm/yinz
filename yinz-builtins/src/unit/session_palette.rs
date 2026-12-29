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
        bookmarks: Vec::new(),
        current_server_only: false,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
    }
}

fn tab(id: usize, position: usize, name: &str) -> TabInfo {
    TabInfo {
        tab_id: TabId::new(id),
        position: TabPosition::new(position),
        name: name.into(),
        incarnation: Some(format!("lifetime-{id}")),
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
        self.page_keeping(query, None, observation)
    }

    /// The page for a request that names the highlighted row.
    fn page_keeping(
        &mut self,
        query: &str,
        selected: Option<&str>,
        observation: Observation<'_>,
    ) -> Vec<Choice> {
        let invocation = self.begin();
        assert_eq!(
            self.model.poll(&invocation).is_some(),
            self.source.picker.kind.uses_inventory()
        );
        self.model
            .page(&invocation, query, selected, observation)
            .unwrap()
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

fn switch(name: &str) -> Intent {
    Intent::ServerSwitch(ConnectToSession {
        name: Some(SessionName::new(name)),
        ..Default::default()
    })
}

/// Switch to the tab with ID `tab`, or to a pane in it.
fn switch_to_tab(name: &str, tab: usize, position: usize, pane: Option<PaneId>) -> Intent {
    Intent::ServerSwitch(ConnectToSession {
        name: Some(SessionName::new(name)),
        tab_position: Some(TabPosition::new(position)),
        pane_id: pane,
        tab_incarnation: Some(format!("lifetime-{tab}")),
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
    let running = test.page("current session", obs());
    assert_eq!(running.len(), 1);
    assert!(running[0]
        .description
        .contains("Tabs\\: 1 · Panes\\: 1 · Clients\\: 2"));
    assert!(running[0].description.contains("Created 11s ago"));
    assert_eq!(
        test.resolve(&running[0], obs()),
        Ok(Intent::AlreadyAttached)
    );
    let saved = test.page("saved", obs());
    assert_eq!(saved.len(), 1);
    assert!(saved[0].label.ends_with("old"));
    assert!(saved[0].description.contains("Created 7s ago"));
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
fn a_search_for_a_name_does_not_match_the_counts_and_ages_of_other_rows() {
    let names = ["alpha", "beta", "test", "work"];
    let age = Duration::from_secs(8);
    let live = names.map(|name| {
        let mut state = session(name, name == "work");
        state.connected_clients = 1;
        state.creation_time = age;
        state.tabs = vec![tab(0, 0, "logs"), tab(1, 1, "panes")];
        state
    });
    let running = SessionListSnapshot {
        live_sessions: live.into(),
        ..Default::default()
    };
    let saved = SessionListSnapshot {
        resurrectable_sessions: names.map(|name| (SessionName::new(name), age)).into(),
        ..Default::default()
    };
    for (kind, snapshot, is_saved, current_server_only) in [
        (Kind::Sessions, &running, false, false),
        (Kind::Sessions, &running, false, true),
        (Kind::Sessions, &saved, true, false),
        (Kind::Sessions, &saved, true, true),
        (Kind::Saved, &saved, true, false),
    ] {
        let status = if is_saved { "Saved" } else { "Running" };
        let inventory = Inventory {
            current_machine: Destination::Local,
            bookmarks: vec![yinz_plugin_sdk::types::session_destination::Bookmark {
                destination: Destination::Local,
                name: "alpha".into(),
                slot: 1,
            }],
            current_server_only,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
            entries: names
                .map(|name| Entry {
                    current: !is_saved && name == "work",
                    saved: is_saved,
                    ..entry(Destination::CurrentServer, Some(name), status)
                })
                .into(),
        };
        let obs = || observation(snapshot, kind.uses_inventory().then_some(&inventory));
        let mut test = PickerTest::new(kind);
        let all = test.page("", obs());
        assert_eq!(all.len(), names.len());
        assert!(all
            .iter()
            .all(|row| row.description.contains("Created 8s ago")));
        for name in ["beta", "test"] {
            let found = test.page(name, obs());
            assert_eq!(found.len(), 1, "{name}: {found:?}");
            let expected = if current_server_only {
                switch(name)
            } else {
                candidate(Destination::CurrentServer, name, is_saved)
            };
            assert_eq!(test.resolve(&found[0], obs()), Ok(expected));
        }
        assert_eq!(test.page(status, obs()).len(), names.len());
        assert!(test.page("created 8s", obs()).is_empty());
        if is_saved && kind == Kind::Sessions && !current_server_only {
            let found = test.page("bookmark 1", obs());
            assert_eq!(found.len(), 1);
            assert_eq!(
                found[0].description,
                escape_literal("Saved · Enter to restore · Bookmark 1 · Created 8s ago")
            );
            assert_eq!(
                test.resolve(&found[0], obs()),
                Ok(candidate(Destination::CurrentServer, "alpha", true))
            );
            assert!(test.page("Ctrl+Shift+1", obs()).is_empty());
        }
    }

    let mut tabs = PickerTest::new(Kind::Tabs);
    let found = tabs.page("work panes", observation(&running, None));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].description, "Panes\\: 0");
    assert_eq!(
        tabs.resolve(&found[0], observation(&running, None)),
        Ok(Intent::FocusTab(TabId::new(1)))
    );
}

/// The row shows the tab number first, but is searched in the order that it always was.
#[test]
fn a_search_for_a_pane_does_not_match_the_order_its_row_is_shown_in() {
    let zsh = PaneId::from_legacy(0, false);
    let live = ["api-dev", "beta", "notes", "web"].map(|name| {
        let mut state = session(name, name == "web");
        state.tabs = vec![tab(0, 0, "Tab #1")];
        let panes = vec![pane(zsh, "zsh")];
        state.panes.panes.insert(TabPosition::new(0), panes);
        state
    });
    let snapshot = SessionListSnapshot {
        live_sessions: live.into(),
        ..Default::default()
    };
    let obs = || observation(&snapshot, None);
    let mut test = PickerTest::new(Kind::Panes);
    let all = test.page("", obs());
    let shown: Vec<_> = all.iter().map(|row| row.description.as_str()).collect();
    assert_eq!(
        shown,
        [
            "Tab 1 · Running · api\\-dev · Tab \\#1",
            "Tab 1 · Running · beta · Tab \\#1",
            "Tab 1 · Running · notes · Tab \\#1",
            "Tab 1 · Running · web · Tab \\#1",
        ]
    );
    for query in ["beta", "zsh beta", "beta · Tab #1 (tab 1) · Running"] {
        let found = test.page(query, obs());
        assert_eq!(found.len(), 1, "{query}: {found:?}");
        assert_eq!(found[0].id, all[1].id);
    }
    assert_eq!(test.page("zsh tab 1 running", obs()).len(), all.len());
    assert!(test.page("Tab 1 · Running · beta", obs()).is_empty());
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
        .page(&invocation, "", None, observation(&snapshot, None))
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
    assert!(!modern.supports_remote_session_listing);
    let mut capable = wire.clone();
    capable["supports_remote_session_listing"] = json!(true);
    assert!(decode(capable).supports_remote_session_listing);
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
    assert_eq!(test.resolve(&page[0], legacy_obs()), Ok(switch("running")));
    assert_eq!(test.resolve(&page[1], legacy_obs()), Ok(switch("saved")));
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
        Ok(switch_to_tab("sibling", 10, 0, None))
    );
    snapshot.live_sessions[0].tabs[0].position = TabPosition::new(1);
    snapshot.live_sessions[0].tabs[1].position = TabPosition::new(0);
    assert_eq!(
        test.resolve(&rows[1], observation(&snapshot, None)),
        Ok(switch_to_tab("sibling", 10, 1, None))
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
fn duplicate_checkpoint_tab_ids_block_tab_and_cross_session_pane_focus() {
    let mut sibling = session("sibling", false);
    sibling.tabs = vec![tab(0, 0, "First"), tab(9, 1, "Second")];
    let mut snapshot = SessionListSnapshot {
        live_sessions: vec![sibling],
        ..Default::default()
    };
    let mut test = PickerTest::new(Kind::Tabs);
    let unique = test.page("", observation(&snapshot, None));
    // Checkpoints that omit both IDs decode to the same default ID.
    for tab in &mut snapshot.live_sessions[0].tabs {
        tab.tab_id = TabId::default();
        tab.incarnation = None;
    }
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
        Err(UNCONFIRMED.into())
    );
    snapshot.live_sessions[0].is_current_session = true;
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Ok(Intent::FocusPane(id))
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
        "shell title local",
        "local · displayed name (tab 1) · Exited (6)",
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
        Ok(switch_to_tab("local", 8, 0, Some(plugin)))
    );
    let refreshed = test.page("", observation(&snapshot, None));
    assert_eq!(refreshed.len(), 2);
    assert_eq!(refreshed[1].id, rows[1].id);
    assert!(refreshed[1].description.contains("Secondary"));
    assert_eq!(
        test.resolve(&refreshed[1], observation(&snapshot, None)),
        Ok(switch_to_tab("local", 9, 1, Some(plugin)))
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
        let matched = test.page(&format!("{shared} (tab {number})"), obs());
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, rows[index].id);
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
        .page(
            &start,
            "work",
            None,
            observation(&snapshot, Some(&inventory)),
        )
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
            None,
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
        .page(&again, "", None, observation(&snapshot, Some(&inventory)))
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
    assert!(test.model.page(&old, "", None, obs()).is_err());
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
    assert!(test.model.page(&newer, "", None, obs()).is_err());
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
                None,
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
    assert_eq!(test.model.page(&call, "", None, obs()).unwrap().len(), 1);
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
                status: row.status,
                resolves: row.resolves.clone(),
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
fn a_replaced_tab_is_a_new_row_and_the_old_one_is_refused() {
    for current in [true, false] {
        let mut owner = session("work", current);
        owner.tabs = vec![tab(8, 0, "editor")];
        let id = PaneId::from_legacy(3, false);
        owner
            .panes
            .panes
            .insert(TabPosition::new(0), vec![pane(id, "shell")]);
        let mut snapshot = SessionListSnapshot {
            live_sessions: vec![owner],
            ..Default::default()
        };
        let mut tabs = PickerTest::new(Kind::Tabs);
        let mut panes = PickerTest::new(Kind::Panes);
        let tab_row = &tabs.page("", observation(&snapshot, None))[0];
        let pane_row = &panes.page("", observation(&snapshot, None))[0];
        // The same ID, position, name and pane belong to a later tab.
        snapshot.live_sessions[0].tabs[0].incarnation = Some("later".into());
        let obs = || observation(&snapshot, None);
        assert_eq!(tabs.resolve(tab_row, obs()), Err(STALE_TAB.into()));
        assert_eq!(panes.resolve(pane_row, obs()), Err(STALE_TAB.into()));
        let replaced = &tabs.page("", obs())[0];
        assert_ne!(replaced.id, tab_row.id);
        assert_eq!(replaced.label, tab_row.label);
        assert!(tabs.resolve(replaced, obs()).is_ok());
    }
}

/// A later server numbers its panes from zero again, so an equal ID is an unrelated pane.
#[test]
fn a_restarted_session_has_new_pane_rows_and_a_moved_pane_keeps_its_row() {
    let id = PaneId::from_legacy(3, false);
    let state = |tabs: Vec<TabInfo>, holder: usize, title: &str| {
        let mut owner = session("work", false);
        owner.tabs = tabs;
        let panes = vec![pane(id, title)];
        owner.panes.panes.insert(TabPosition::new(holder), panes);
        SessionListSnapshot {
            live_sessions: vec![owner],
            ..Default::default()
        }
    };
    let mut test = PickerTest::new(Kind::Panes);
    let listed = state(vec![tab(0, 0, "one"), tab(1, 1, "two")], 0, "vim");
    let held = test.page("", observation(&listed, None)).remove(0);

    // Its tab closes after it moves to the other one, which is then joined by a new tab.
    for snapshot in [
        state(vec![tab(0, 0, "one"), tab(1, 1, "two")], 1, "vim"),
        state(vec![tab(1, 0, "two")], 0, "vim"),
        state(vec![tab(1, 0, "two"), tab(2, 1, "three")], 1, "vim"),
    ] {
        let page = test.page_keeping("", Some(&held.id), observation(&snapshot, None));
        assert_eq!(page[0].id, held.id);
    }

    let restarted = state(
        vec![TabInfo {
            incarnation: Some("new-server".into()),
            ..tab(1, 0, "two")
        }],
        0,
        "production shell",
    );
    let page = test.page_keeping("", Some(&held.id), observation(&restarted, None));
    assert_eq!(page.len(), 1);
    assert_ne!(page[0].id, held.id);
    let again = test.page("", observation(&restarted, None));
    assert_eq!(again[0].id, page[0].id);

    test.page("", observation(&SessionListSnapshot::default(), None));
    let returned = test.page_keeping("", Some(&held.id), observation(&restarted, None));
    assert_ne!(returned[0].id, held.id);
    assert_ne!(returned[0].id, page[0].id);
}

#[test]
fn tabs_without_an_incarnation_can_be_focused_only_in_this_session() {
    for kind in [Kind::Tabs, Kind::Panes] {
        let mut owner = session("work", false);
        owner.tabs = vec![TabInfo {
            incarnation: None,
            ..tab(8, 0, "editor")
        }];
        let id = PaneId::from_legacy(3, false);
        owner
            .panes
            .panes
            .insert(TabPosition::new(0), vec![pane(id, "shell")]);
        let mut snapshot = SessionListSnapshot {
            live_sessions: vec![owner],
            ..Default::default()
        };
        let mut test = PickerTest::new(kind);
        let row = &test.page("", observation(&snapshot, None))[0];
        let error = test.resolve(row, observation(&snapshot, None)).unwrap_err();
        assert!(error.contains("Use Switch session"), "{error}");
        snapshot.live_sessions[0].is_current_session = true;
        let expected = match kind {
            Kind::Tabs => Intent::FocusTab(TabId::new(8)),
            _ => Intent::FocusPane(id),
        };
        assert_eq!(
            test.resolve(row, observation(&snapshot, None)),
            Ok(expected)
        );
    }
}

/// The session `same` while it runs, and while only its saved state is left.
fn both_kinds(old_client: bool) -> [(SessionListSnapshot, Inventory, Intent); 2] {
    let entry = entry(Destination::CurrentServer, Some("same"), "Running");
    let running = Inventory {
        current_server_only: old_client,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
        ..inventory(vec![entry.clone()])
    };
    let saved = Inventory {
        entries: vec![Entry {
            saved: true,
            status: "Saved".into(),
            ..entry
        }],
        ..running.clone()
    };
    let intent = |saved| {
        if old_client {
            switch("same")
        } else {
            candidate(Destination::CurrentServer, "same", saved)
        }
    };
    [
        (
            SessionListSnapshot {
                live_sessions: vec![session("same", false)],
                ..Default::default()
            },
            running,
            intent(false),
        ),
        (
            SessionListSnapshot {
                resurrectable_sessions: vec![(SessionName::new("same"), Duration::ZERO)],
                ..Default::default()
            },
            saved,
            intent(true),
        ),
    ]
}

#[test]
fn a_session_that_changes_between_running_and_saved_is_a_new_row() {
    for old_client in [false, true] {
        let kinds = both_kinds(old_client);
        for (old, new) in [(0, 1), (1, 0)] {
            let before = || observation(&kinds[old].0, Some(&kinds[old].1));
            let after = || observation(&kinds[new].0, Some(&kinds[new].1));
            let mut test = PickerTest::new(Kind::Sessions);
            let shown = test.page("same", before());
            assert_eq!(test.resolve(&shown[0], after()), Err(STALE_SESSION.into()));
            // Naming the old row cannot keep it: the palette asks for a new selection.
            let refreshed = test.page_keeping("same", Some(&shown[0].id), after());
            assert_eq!(refreshed.len(), 1);
            assert_ne!(refreshed[0].id, shown[0].id);
            assert_eq!(test.resolve(&shown[0], after()), Err(STALE_SESSION.into()));
            let intent = test.resolve(&refreshed[0], after()).unwrap();
            assert_eq!(intent, kinds[new].2);
        }
    }
}

#[test]
fn a_kind_change_in_a_cancelled_result_does_not_affect_later_rows() {
    let kinds = both_kinds(false);
    let running = || observation(&kinds[0].0, Some(&kinds[0].1));
    let saved = || observation(&kinds[1].0, Some(&kinds[1].1));
    let mut test = PickerTest::new(Kind::Sessions);
    let shown = test.page("same", running());
    // The screen discards this result: the user never sees the saved row.
    let discarded = test.page("same", saved());
    let cancelled = test.begin();
    test.model.poll(&cancelled).unwrap();
    test.model.cancel_query(&cancelled);
    assert!(test.model.page(&cancelled, "same", None, saved()).is_err());

    let again = test.page_keeping("same", Some(&shown[0].id), running());
    assert_eq!(again[0].id, shown[0].id);
    assert!(again.iter().all(|row| row.id != discarded[0].id));
    assert_eq!(
        test.resolve(&again[0], running()).unwrap(),
        kinds[0].2,
        "the row is an ordinary destination"
    );
    let matched = test.page("running", running());
    assert_eq!(matched.len(), 1, "a search sees only the current summary");
    assert!(test.page("saved", running()).is_empty());
}

#[test]
fn a_failed_switch_restarts_discovery() {
    let snapshot = SessionListSnapshot::default();
    let inventory = inventory(vec![entry(Destination::Local, Some("work"), "Running")]);
    let mut test = PickerTest::new(Kind::Sessions);
    let first = test.begin();
    let old = poll_id(test.model.poll(&first).unwrap(), &test.actor);
    let rows = test
        .model
        .page(&first, "", None, observation(&snapshot, Some(&inventory)))
        .unwrap();
    let chosen = selection(&rows[0]);
    assert!(test.model.restart_discovery(&actor(2, 2), chosen).is_none());
    assert_cancel(
        test.model.restart_discovery(&test.actor, chosen),
        &test.actor,
        &old,
    );
    assert!(
        test.model.restart_discovery(&test.actor, chosen).is_none(),
        "nothing was requested since"
    );
    let next = test.begin();
    let new = poll_id(test.model.poll(&next).unwrap(), &test.actor);
    assert_ne!(new, old);
    let again = test
        .model
        .page(&next, "", None, observation(&snapshot, Some(&inventory)))
        .unwrap();
    assert_eq!(again[0].id, rows[0].id, "rows keep their IDs");
    assert_cancel(
        test.model.release(&test.actor, &test.source),
        &test.actor,
        &new,
    );
}

/// What a client reports for `box` after a failed switch: first that it is asking, and then
/// either the sessions or why there are none.
#[test]
fn a_machine_that_has_not_answered_keeps_its_sessions_until_it_does() {
    let snapshot = SessionListSnapshot::default();
    let host = || Destination::Remote("box".into());
    let reply = |name, status| inventory(vec![entry(host(), name, status)]);
    let running = || reply(Some("work"), "Running");
    let failed = "discovery failed; check SSH and Yinz versions";
    let mut test = PickerTest::new(Kind::Sessions);
    let held = test
        .page("", observation(&snapshot, Some(&running())))
        .remove(0);

    for (status, answer) in [
        (LOADING, Err(STILL_LOADING.to_owned())),
        (
            failed,
            Ok(Intent::DiscoverAgain(format!("Checking again: {failed}"))),
        ),
        (LOADING, Err(STILL_LOADING.to_owned())),
    ] {
        let restarted = test
            .model
            .restart_discovery(&test.actor, selection(&held))
            .is_some();
        assert!(restarted);
        let reply = reply(None, status);
        let rows = test.page_keeping("", Some(&held.id), observation(&snapshot, Some(&reply)));
        let [machine, kept] = rows.as_slice() else {
            panic!("{rows:?}")
        };
        assert!(machine.status && !kept.status);
        assert_eq!((&kept.id, &kept.label), (&held.id, &held.label));
        assert_eq!(kept.description, "Running · Not confirmed");
        let found = test.page("running", observation(&snapshot, Some(&reply)));
        assert_eq!(found[0].id, held.id);
        // The reason why the machine did not answer is searched, but not "Not confirmed".
        let core = test.page("core", observation(&snapshot, Some(&reply)));
        assert!(core.iter().all(|row| row.status), "{core:?}");
        let answered = test.resolve(kept, observation(&snapshot, Some(&reply)));
        assert_eq!(answered, answer);
    }

    let back = test.page("", observation(&snapshot, Some(&running())));
    assert_eq!(back.len(), 1);
    assert_eq!(
        (&back[0].id, &back[0].description),
        (&held.id, &held.description)
    );
    assert_eq!(
        test.resolve(&back[0], observation(&snapshot, Some(&running()))),
        Ok(candidate(host(), "work", false))
    );

    // An answer without the session, or a machine that is no longer known, ends it.
    for gone in [
        reply(None, NO_SESSIONS),
        reply(Some("other"), "Running"),
        inventory(vec![]),
    ] {
        let held = test
            .page("", observation(&snapshot, Some(&running())))
            .remove(0);
        let rows = test.page_keeping("", Some(&held.id), observation(&snapshot, Some(&gone)));
        assert!(rows.iter().all(|row| row.id != held.id), "{rows:?}");
        assert_eq!(
            test.resolve(&held, observation(&snapshot, Some(&gone))),
            Err(STALE_SESSION.into())
        );
        // It does not come back when the machine is asked again.
        let loading = reply(None, LOADING);
        let rows = test.page("work", observation(&snapshot, Some(&loading)));
        assert!(rows.is_empty(), "{rows:?}");
    }
}

#[test]
fn remote_creation_distinguishes_an_empty_host_from_a_failed_or_unfinished_scan() {
    let snapshot = SessionListSnapshot::default();
    let host = Destination::Remote("box".into());
    let empty = inventory(vec![entry(host.clone(), None, NO_SESSIONS)]);
    let mut picker = PickerTest::new(Kind::Sessions);
    let create = picker
        .page("box", observation(&snapshot, Some(&empty)))
        .remove(0);
    assert!(!create.status);
    for status in [LOADING, "discovery failed"] {
        let changed = inventory(vec![entry(host.clone(), None, status)]);
        assert!(picker.page("box", observation(&snapshot, Some(&changed)))[0].status);
        assert_eq!(
            picker.resolve(&create, observation(&snapshot, Some(&changed))),
            Err(STALE_SESSION.into())
        );
    }
    let running = inventory(vec![
        entry(host.clone(), Some("one"), "Running"),
        entry(host, Some("two"), "Running"),
        entry(Destination::Local, None, NO_SESSIONS),
    ]);
    assert_eq!(
        picker.resolve(&create, observation(&snapshot, Some(&running))),
        Err(STALE_SESSION.into())
    );
    let mut hosts = PickerTest::new(Kind::RemoteHosts);
    let rows = hosts.page("", observation(&snapshot, Some(&running)));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].label, escape_literal("attached-host"));
    assert_eq!(rows[1].label, "box");
}

#[test]
fn host_status_rows_are_marked_and_sessions_are_not() {
    let snapshot = SessionListSnapshot {
        resurrectable_sessions: vec![(SessionName::new("old"), Duration::ZERO)],
        ..Default::default()
    };
    let remote = |name: &str| Destination::Remote(name.into());
    let mut entries = vec![
        entry(remote("a-loading"), None, "loading…"),
        entry(remote("b-empty"), None, "No live sessions"),
        entry(remote("c-failed"), None, "Discovery failed"),
        entry(remote("d-host"), Some("loading"), "Running"),
        Entry {
            saved: true,
            ..entry(Destination::CurrentServer, Some("old"), "Saved")
        },
    ];
    entries.extend(
        (0..PAGE_SIZE).map(|n| entry(remote("e-host"), Some(&format!("work-{n:03}")), "Running")),
    );
    let inventory = inventory(entries);
    let mut test = PickerTest::new(Kind::Sessions);
    let page = test.page("", observation(&snapshot, Some(&inventory)));
    let marked: Vec<_> = page
        .iter()
        .filter(|row| row.status)
        .map(|row| row.description.as_str())
        .collect();
    assert_eq!(marked, ["loading…", "No live sessions", "Discovery failed"]);
    let more = page.last().unwrap();
    assert_eq!((more.id.as_str(), more.status), ("page:next", false));

    // A tab that cannot be identified keeps its ordinary row and its refusal.
    let mut sibling = session("sibling", false);
    sibling.tabs = [0, 1]
        .map(|position| TabInfo {
            position: TabPosition::new(position),
            ..Default::default()
        })
        .into();
    let snapshot = SessionListSnapshot {
        live_sessions: vec![sibling],
        ..Default::default()
    };
    let mut test = PickerTest::new(Kind::Tabs);
    let rows = test.page("", observation(&snapshot, None));
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| !row.status));
    assert_eq!(
        test.resolve(&rows[0], observation(&snapshot, None)),
        Err(AMBIGUOUS_TAB.into())
    );
}

/// Sessions on one machine, listed by name.
struct Paged {
    test: PickerTest,
    names: Vec<String>,
}

impl Paged {
    fn new(count: usize) -> Self {
        Self {
            test: PickerTest::new(Kind::Sessions),
            names: (0..count).map(|n| format!("r{n:03}")).collect(),
        }
    }

    fn request(&mut self, query: &str, selected: Option<&str>) -> Vec<Choice> {
        let inventory = inventory(
            self.names
                .iter()
                .map(|name| entry(Destination::Local, Some(name), "Running"))
                .collect(),
        );
        self.test.page_keeping(
            query,
            selected,
            observation(&SessionListSnapshot::default(), Some(&inventory)),
        )
    }

    /// The names that one page lists, and its navigation rows.
    fn rows(page: &[Choice]) -> (Vec<String>, Vec<&str>) {
        let (rows, turns): (Vec<_>, Vec<_>) =
            page.iter().partition(|row| row.id.starts_with("row:"));
        (
            rows.iter()
                .map(|row| row.label.rsplit(' ').next().unwrap().to_owned())
                .collect(),
            turns.iter().map(|row| row.id.as_str()).collect(),
        )
    }

    fn assert_window(page: &[Choice], first: &str, last: &str, turns: &[&str]) {
        let (names, actual) = Self::rows(page);
        assert_eq!(names.first().unwrap(), first);
        assert_eq!(names.last().unwrap(), last);
        assert_eq!(actual, turns);
    }

    fn remove(&mut self, name: &str) {
        self.names.retain(|n| n != name);
    }
}

#[test]
fn page_window_follows_the_highlight_pushed_out_by_an_insertion() {
    let mut list = Paged::new(98);
    let page = list.request("", None);
    Paged::assert_window(&page, "r000", "r097", &[]);
    let last = page[97].id.clone();
    list.names.push("a".into());
    let page = list.request("", Some(&last));
    Paged::assert_window(&page, "r000", "r097", &["page:previous"]);
    assert_eq!(page[97].id, last);
    // The window stays where it is while it shows the highlight.
    let page = list.request("", Some(&page[40].id));
    Paged::assert_window(&page, "r000", "r097", &["page:previous"]);
}

#[test]
fn page_window_follows_the_highlight_pulled_back_by_a_removal() {
    let mut list = Paged::new(250);
    let page = list.request("", None);
    list.test.navigate(page.last().unwrap(), "");
    let page = list.request("", None);
    Paged::assert_window(&page, "r098", "r195", &["page:previous", "page:next"]);
    let first = page[0].id.clone();
    list.remove("r010");
    let page = list.request("", Some(&first));
    Paged::assert_window(&page, "r098", "r195", &["page:previous", "page:next"]);
    assert_eq!(page[0].id, first);
}

#[test]
fn page_window_follows_the_highlight_only_while_it_is_listed() {
    let mut list = Paged::new(250);
    let page = list.request("", None);
    list.test.navigate(page.last().unwrap(), "");
    let page = list.request("", None);
    let gone = page[5].id.clone();
    list.remove("r103");
    let page = list.request("", Some(&gone));
    assert!(page.iter().all(|row| row.id != gone));
    Paged::assert_window(&page, "r098", "r196", &["page:previous", "page:next"]);

    // A row that no longer matches is gone for this query.
    let hidden = page[0].id.clone();
    let page = list.request("r2", Some(&hidden));
    assert!(page.iter().all(|row| row.id != hidden));
    assert_eq!(Paged::rows(&page).0[0], "r002");
}

#[test]
fn page_window_follows_the_highlight_into_a_new_query_only_when_named() {
    for named in [false, true] {
        let mut list = Paged::new(250);
        let page = list.request("", None);
        list.test.navigate(page.last().unwrap(), "");
        let page = list.request("", None);
        let chosen = page[90].id.clone();
        let page = list.request("r", named.then_some(chosen.as_str()));
        if named {
            Paged::assert_window(&page, "r091", "r188", &["page:previous", "page:next"]);
            assert_eq!(page[97].id, chosen);
        } else {
            Paged::assert_window(&page, "r000", "r097", &["page:next"]);
        }
    }
}

#[test]
fn page_window_follows_the_highlight_but_not_a_navigation_row() {
    let mut list = Paged::new(250);
    let page = list.request("", None);
    list.names.push("a".into());
    let next = page.last().unwrap().id.clone();
    assert_eq!(next, "page:next");
    let page = list.request("", Some(&next));
    Paged::assert_window(&page, "a", "r096", &["page:next"]);
}

#[test]
fn page_window_follows_the_highlight_after_a_result_nobody_saw() {
    let mut list = Paged::new(98);
    let page = list.request("", None);
    let (first, last) = (page[0].id.clone(), page[97].id.clone());
    list.names.push("a".into());
    // The screen cancels this request after the model answered it.
    list.request("", Some(&last));
    let page = list.request("", Some(&first));
    assert!(page.iter().any(|row| row.id == first));
    list.remove("a");
    let page = list.request("", Some(&last));
    Paged::assert_window(&page, "r001", "r097", &["page:previous"]);
}

#[test]
fn page_window_follows_the_highlight_and_every_row_stays_reachable() {
    let mut list = Paged::new(250);
    let page = list.request("", None);
    let last = page[97].id.clone();
    for n in 0..5 {
        list.names.push(format!("a{n}"));
    }
    let page = list.request("", Some(&last));
    Paged::assert_window(&page, "r000", "r097", &["page:previous", "page:next"]);
    let shifted = (list.test.source.clone(), list.test.scope.view);
    let mut seen: HashSet<String> = Paged::rows(&page).0.into_iter().collect();
    for turn in ["page:previous", "page:next"] {
        (list.test.source, list.test.scope.view) = shifted.clone();
        let mut page = list.request("", None);
        while let Some(row) = page.iter().find(|row| row.id == turn) {
            list.test.navigate(row, "");
            page = list.request("", None);
            seen.extend(Paged::rows(&page).0);
        }
    }
    assert_eq!(seen, list.names.iter().cloned().collect());
}

/// The model cannot know whether the screen showed, dropped or never received a reply.
#[test]
fn page_window_follows_the_highlight_between_requests_naming_different_rows() {
    let mut list = Paged::new(98);
    let page = list.request("", None);
    let (middle, last) = (page[50].id.clone(), page[97].id.clone());
    list.names.push("new".into());
    let page = list.request("", Some(&middle));
    Paged::assert_window(&page, "new", "r096", &["page:next"]);
    let page = list.request("", Some(&last));
    Paged::assert_window(&page, "r000", "r097", &["page:previous"]);

    // A row that no recent reply contained.
    let mut list = Paged::new(400);
    let first = list.request("", None);
    list.test.navigate(first.last().unwrap(), "");
    let second = list.request("", None);
    list.test.navigate(second.last().unwrap(), "");
    list.request("", None);
    let page = list.request("", Some(&first[10].id));
    Paged::assert_window(&page, "r010", "r107", &["page:previous", "page:next"]);
}

#[test]
fn oversized_initial_query_cannot_open_a_page() {
    let test = PickerTest::new(Kind::Sessions);
    let link = PageLink {
        picker: test.source.picker.clone(),
        start: PAGE_SIZE,
        query: "\"".repeat(MAX_DISPLAY_BYTES / 2),
    };
    assert!(test
        .model
        .navigate(&test.actor, &test.scope, &link)
        .unwrap_err()
        .contains("exceeds 256 KiB"));
}

#[test]
fn bookmarks_sort_by_shortcut_and_match_the_actual_machine() {
    use yinz_plugin_sdk::types::session_destination::Bookmark;
    let mut list = inventory(vec![
        entry(Destination::Local, Some("same"), "Running"),
        entry(Destination::CurrentServer, Some("same"), "Running"),
        entry(Destination::Local, Some("z"), "Running"),
    ]);
    list.bookmarks = vec![
        Bookmark {
            destination: Destination::Local,
            name: "z".into(),
            slot: 4,
        },
        Bookmark {
            destination: list.current_machine.clone(),
            name: "same".into(),
            slot: 2,
        },
    ];
    let snapshot = SessionListSnapshot::default();
    let mut picker = PickerTest::new(Kind::Sessions);
    let page = picker.page("", observation(&snapshot, Some(&list)));
    assert_eq!(page[0].label, escape_literal("attached-host / same"));
    assert!(page[0]
        .description
        .contains(&escape_literal("Ctrl+Shift+2")));
    assert_eq!(page[1].label, escape_literal("Local / z"));
    assert!(page[1]
        .description
        .contains(&escape_literal("Ctrl+Shift+4")));
    assert_eq!(page[2].description, "Running");
    let found = picker.page("Ctrl+Shift+4", observation(&snapshot, Some(&list)));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, escape_literal("Local / z"));
    assert_eq!(
        picker
            .page("bookmark", observation(&snapshot, Some(&list)))
            .len(),
        2
    );
    list.bookmarks.clear();
    assert!(picker
        .page("bookmark", observation(&snapshot, Some(&list)))
        .is_empty());
    list.bookmarks.push(Bookmark {
        destination: Destination::Local,
        name: "same".into(),
        slot: 2,
    });
    let found = picker.page("Ctrl+Shift+2", observation(&snapshot, Some(&list)));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, escape_literal("Local / same"));
    assert_eq!(
        picker.resolve(&found[0], observation(&snapshot, Some(&list))),
        Ok(candidate(Destination::Local, "same", false))
    );
}

#[test]
fn the_local_reservation_is_selectable_only_in_the_regular_switcher() {
    let mut list = inventory(vec![
        entry(Destination::Local, Some("same"), "Running"),
        entry(Destination::CurrentServer, Some("same"), "Running"),
    ]);
    list.bookmarks.push(Bookmark {
        destination: Destination::Local,
        name: "same".into(),
        slot: 1,
    });
    let snapshot = SessionListSnapshot::default();
    assert_eq!(inventory_rows(&list, &snapshot, true).len(), 2);
    list.supports_reserved_local_bookmark = true;
    let switcher = inventory_rows(&list, &snapshot, false);
    assert_eq!(switcher.len(), 2);
    assert!(switcher[0].description.contains("Ctrl+Shift+1"));
    let assignments = inventory_rows(&list, &snapshot, true);
    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].label, "attached-host / same");
}
