use super::*;
use std::cell::RefCell;
use yinz_plugin_sdk::{
    json, protocol,
    testing::{parent, Harness},
    types::{
        data::PluginCapabilities,
        internal_ids::DataRowId,
        plugin_data::{ApplyReport, DataSchemaInfo},
    },
    Actor, Event, Plugin,
};

type Step = Box<dyn FnOnce(&mut Host<'_>)>;

#[derive(Default)]
struct Adapter(RefCell<Option<Step>>);

impl Plugin for Adapter {
    fn load(&mut self, _: BTreeMap<String, String>, _: &mut Host<'_>) {}

    fn update(&mut self, _: Event, host: &mut Host<'_>) -> bool {
        self.0.take().unwrap()(host);
        false
    }
}

struct Test {
    harness: Harness<Adapter>,
    store: std::rc::Rc<RefCell<OwnershipStore>>,
}

fn actor() -> Actor {
    Actor {
        id: 1,
        generation: Some("00000000-0000-0000-0000-000000000001".into()),
    }
}

impl Test {
    fn new(host_id: &str, client: u32) -> Self {
        let mut harness = Harness::start(Adapter::default(), parent()).unwrap();
        harness.load(actor(), BTreeMap::new(), false).unwrap();
        let store = OwnershipStore::new(host_id.into(), ClientId::new(client));
        Self {
            harness,
            store: std::rc::Rc::new(RefCell::new(store)),
        }
    }

    fn run<T: 'static>(
        &mut self,
        step: impl FnOnce(&mut OwnershipStore, &mut Host<'_>) -> T + 'static,
    ) -> T {
        let store = self.store.clone();
        let result = std::rc::Rc::new(RefCell::new(None));
        let output = result.clone();
        self.harness.plugin().0.replace(Some(Box::new(move |host| {
            output.replace(Some(step(&mut store.borrow_mut(), host)));
        })));
        self.harness.update(actor(), Event::InputReceived).unwrap();
        self.harness.verify().unwrap();
        result.take().unwrap()
    }

    fn remember(&mut self, record: &Record, saved: bool, info: &ModeInfo) -> Result<()> {
        let (record, info) = (record.clone(), info.clone());
        self.run(move |store, host| store.remember(&record, saved, &info, host))
    }

    fn records(&mut self, info: &ModeInfo) -> Vec<Record> {
        let info = info.clone();
        self.run(move |store, host| store.records(&info, host).unwrap())
    }

    fn defined(&mut self) {
        self.harness
            .expect(
                Command::DataDefineEntity {
                    namespace: None,
                    def: entity(),
                    allow_destructive: false,
                },
                TypedReply::DataSchema(DataSchemaInfo {
                    namespace: "configuration".into(),
                    entity: ENTITY.into(),
                    version: 1,
                    created: false,
                    attrs_added: vec![],
                    indexes_created: vec![],
                    full_text_rebuilt: false,
                }),
            )
            .unwrap();
    }

    fn read(&mut self, uid: &str, row: Option<(i64, String)>) {
        self.harness
            .expect(
                Command::DataFetch {
                    request: FetchRequest::entity(ENTITY)
                        .filter(Pred::eq("uid", uid))
                        .select(["rev", "record"]),
                },
                TypedReply::DataFetch(DataRows {
                    columns: vec!["rev".into(), "record".into()],
                    rows: row
                        .into_iter()
                        .map(|(rev, record)| vec![DataValue::Int(rev), DataValue::Text(record)])
                        .collect(),
                    ..DataRows::default()
                }),
            )
            .unwrap();
    }

    fn put(&mut self, kind: Kind, uid: &str, client: u32, record: &Record, rev: i64, won: bool) {
        let mut row = Mutation::put(ENTITY)
            .uid(uid)
            .set("host_id", "host")
            .set("record", text(record))
            .expect_rev(DataRevision::new(rev));
        row = match kind {
            Kind::Client => row
                .set("kind", "client")
                .set("yinz_session_name", "work")
                .set("client_id", i64::from(client)),
            Kind::Saved => row.set("kind", "saved"),
        };
        let command = Command::DataApply {
            namespace: None,
            mutations: vec![row.build()],
        };
        if won {
            self.harness
                .expect(
                    command,
                    TypedReply::DataApply(ApplyReport {
                        rows_written: 1,
                        rows_deleted: 0,
                        ids: vec![DataRowId::new(1)],
                        per_mutation: vec![1],
                    }),
                )
                .unwrap();
        } else {
            self.harness.expect_raw(
                protocol::encode_command(command).unwrap(),
                Err("data conflict: something else wrote it first".into()),
            );
        }
    }
}

const CLIENT: &str = r#"["client","host","work",1]"#;
const SAVED: &str = r#"["saved","host"]"#;

fn text(record: &Record) -> String {
    serde_json::to_string(record).unwrap()
}

fn key(text: &str) -> KeyWithModifier {
    text.parse().unwrap()
}

/// A keymap with a New Pane shortcut under each of these chords, and a record that owns `leader`.
fn keymap(chords: &[&str]) -> ModeInfo {
    ModeInfo {
        mode: Normal,
        base_mode: Some(Normal),
        session_name: Some("work".into()),
        keybinds: vec![(
            Normal,
            chords
                .iter()
                .map(|chord| (key(chord), vec![NEW_PANE]))
                .collect(),
        )],
        capabilities: PluginCapabilities::default(),
        ..ModeInfo::default()
    }
}

fn record(leader: &str) -> Record {
    Record {
        ownership: ManagedOwnership {
            base: Normal,
            primary: FamilyOwnership::Unknown,
            secondary: FamilyOwnership::Selected {
                leader: Some(key(leader)),
                slots: [(Normal, ManagedKey::Leader)].into(),
            },
        },
        witness: Witness::default(),
    }
}

#[test]
fn rows_are_guarded_by_the_revision_that_was_read_or_written() {
    let mut test = Test::new("host", 1);
    let info = keymap(&["Alt n"]);
    test.defined();
    test.read(CLIENT, None);
    test.read(SAVED, Some((4, text(&record("Super n")))));
    assert_eq!(test.records(&info), [record("Super n")]);
    assert_eq!(test.records(&info), [record("Super n")]);

    // Only a save writes the shared row.
    test.put(Kind::Client, CLIENT, 1, &record("Alt n"), 0, true);
    test.remember(&record("Alt n"), false, &info).unwrap();
    test.put(Kind::Client, CLIENT, 1, &record("Alt n"), 1, true);
    test.put(Kind::Saved, SAVED, 1, &record("Alt n"), 4, true);
    test.remember(&record("Alt n"), true, &info).unwrap();
    assert_eq!(test.records(&info), [record("Alt n"), record("Alt n")]);
}

#[test]
fn clients_do_not_share_a_row_and_a_renamed_session_gets_its_own() {
    let mut test = Test::new("host", 2);
    let mut info = keymap(&["Alt n"]);
    let mine = r#"["client","host","work",2]"#;
    test.defined();
    test.read(mine, None);
    test.put(Kind::Client, mine, 2, &record("Alt n"), 0, true);
    test.remember(&record("Alt n"), false, &info).unwrap();
    info.session_name = Some("renamed".into());
    test.read(r#"["client","host","renamed",2]"#, None);
    test.read(SAVED, None);
    assert!(test.records(&info).is_empty());
}

#[test]
fn unreadable_records_are_replaced() {
    let mut test = Test::new("host", 1);
    let info = keymap(&["Alt n"]);
    test.defined();
    test.read(CLIENT, Some((7, "{}".into())));
    test.read(SAVED, None);
    assert!(test.records(&info).is_empty());
    test.put(Kind::Client, CLIENT, 1, &record("Alt n"), 7, true);
    test.remember(&record("Alt n"), false, &info).unwrap();
}

#[test]
fn nothing_is_stored_without_an_identity() {
    let mut unnamed = keymap(&["Alt n"]);
    unnamed.session_name = None;
    for (host, info) in [("", keymap(&["Alt n"])), ("host", unnamed)] {
        let mut test = Test::new(host, 1);
        assert!(test.records(&info).is_empty());
        test.remember(&record("Alt n"), true, &info).unwrap();
    }
}

#[test]
fn a_conflicting_row_is_kept_only_when_it_describes_the_keymap() {
    let info = keymap(&["Alt n"]);
    let mut fitting = record("Alt n");
    fitting.witness.secondary = [(Normal, key("Super n"))].into();
    let stale = record("Super n");
    for (kind, uid) in [(Kind::Client, CLIENT), (Kind::Saved, SAVED)] {
        for (other, rewrite) in [
            (&fitting, None),
            (&stale, Some(true)),
            (&stale, Some(false)),
        ] {
            let mut test = Test::new("host", 1);
            test.defined();
            test.read(CLIENT, None);
            test.read(SAVED, None);
            test.records(&info);
            if kind == Kind::Saved {
                test.put(Kind::Client, CLIENT, 1, &record("Alt n"), 0, true);
            }
            test.put(kind, uid, 1, &record("Alt n"), 0, false);
            test.read(uid, Some((3, text(other))));
            if let Some(won) = rewrite {
                test.put(kind, uid, 1, &record("Alt n"), 3, won);
            }
            let result = test.remember(&record("Alt n"), kind == Kind::Saved, &info);
            assert_eq!(
                result.is_err(),
                rewrite == Some(false),
                "{kind:?} {rewrite:?}"
            );
            let kept = if rewrite == Some(true) {
                &record("Alt n")
            } else {
                other
            };
            let expected = match kind {
                Kind::Client => vec![kept.clone()],
                Kind::Saved => vec![record("Alt n"), kept.clone()],
            };
            assert_eq!(test.records(&info), expected);
        }
    }
}

#[test]
fn a_failed_client_row_does_not_stop_the_saved_row() {
    let mut test = Test::new("host", 1);
    let info = keymap(&["Alt n"]);
    test.defined();
    test.read(CLIENT, None);
    test.read(SAVED, None);
    test.records(&info);
    test.put(Kind::Client, CLIENT, 1, &record("Alt n"), 0, false);
    test.read(CLIENT, Some((2, text(&record("Super n")))));
    test.put(Kind::Client, CLIENT, 1, &record("Alt n"), 2, false);
    test.put(Kind::Saved, SAVED, 1, &record("Alt n"), 0, true);
    assert!(test.remember(&record("Alt n"), true, &info).is_err());
}

#[test]
fn records_fit_only_the_keymap_they_describe() {
    let record = record("Alt n");
    let describes = |chords: &[&str]| describes(&record, &keymap(chords), &record.ownership);
    assert!(describes(&["Alt n"]));
    assert!(!describes(&["Super n"]));
    assert!(!describes(&["Alt n", "Super n"]));
    let restored: Record = serde_json::from_str(&text(&record)).unwrap();
    assert_eq!(restored, record);
    assert_eq!(json!(restored), json!(record));
}
