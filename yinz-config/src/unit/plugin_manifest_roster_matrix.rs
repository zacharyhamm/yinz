//! Fixed receipt contract. All numbers and identities here are inert examples.
//! A slot belongs to its enclosing case. A resource can also name a different
//! subject, so summaries cannot pool successes or refusals.
use super::{Provenance, Side, Stage, Status};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum CaseKind {
    Provider,
    Hint,
    Existing,
    Missing,
    Outside,
    Restricted,
    LongRoute,
    Hardlink,
    SelectionChange,
    Detached,
    Deep,
    Transition,
    Headroom,
    Restoration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Outcome {
    Inside,
    Absent,
    Escaped,
    Denied,
    Changed,
    DirectoryGone,
    RootGone,
    Accounted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Role {
    Caller,
    Root,
    Parent,
    Reader,
    Terminal,
}

// Role, fd slot and acquisition generation within this case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Owner(Role, u8, u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Op {
    Identify,
    MountProbe,
    ScopeProbe,
    Select,
    HintName,
    Held,
    Accessible,
    Named,
    Live,
    Route,
    CheckAccess,
    Visit,
    Drain,
    Account,
    Finish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Slot(Stage, Side, Owner, Op, u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Node {
    Directory,
    Regular,
}

// Type, device, inode and unique mount ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Object(Node, u64, u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Source {
    Descriptor,
    Hint,
    Relative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Form {
    Alias,
    Child,
    Component,
    Route,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Access {
    Search,
    ReadOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Value {
    Unmeasured,
    Provider(Object, Vec<Form>),
    Selection(Source, Object, Form, Object),
    Object(Object),
    Name(Object, Vec<u8>, Result<Object, i32>),
    Links(Object, u32),
    Route(Vec<u8>, Object),
    // Effective uid, permission bits, effective access and operation result.
    Access(u32, u16, Access, Result<Object, i32>),
    Error(Op, i32),
    Window(Window),
    Released(Owner, u8),
    Subjects(u8),
    Stop(Outcome, Op, Owner),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Observation(u16, Slot, Value);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Window {
    Lookup,
    Interior,
    Leaf,
    Reverse,
    Rooted,
    Drained,
    Cleanup,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Key(String, Outcome, Stage, Window, u8, Owner);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Peak {
    total: u8,
    directories: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Action {
    Acquire(Owner),
    Transfer(Owner),
    Sample(Vec<Owner>),
    Close(Owner),
    Release(Owner),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Descriptor(Owner, Object, i32, i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    callers: [Descriptor; 2],
    mode: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Totals {
    acquired: u8,
    released: u8,
    transferred: u8,
    closed: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Reading {
    Unmeasured,
    Activity {
        actions: Vec<Action>,
        peak: Peak,
    },
    Drained {
        last_live: Vec<Owner>,
        last_release: Option<Owner>,
        remaining: u8,
        reached: u8,
        peak: Peak,
    },
    Spare {
        alongside: Vec<Owner>,
        simultaneous: Vec<u8>,
        returned: Vec<u8>,
    },
    Restored {
        before: Inventory,
        after: Inventory,
        totals: Totals,
        fixture_removed: bool,
        outer_restored: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Resource(u16, Key, Reading);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    id: String,
    kind: CaseKind,
    origin: Provenance,
    status: Status,
    operand: String,
    outcome: Outcome,
    facts: Vec<Observation>,
    resources: Vec<Resource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Probes {
    origin: Provenance,
    declared: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Deficit {
    MissingCase(String),
    MissingObservation(String, Slot),
    MissingResource(String, Key),
    Duplicate(String),
    Extra(String),
    Order(String),
    Observation(String, Slot),
    Resource(String, Key),
    Header(String),
    Capabilities,
    Provenance,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("matrix deficits: {0:?}")]
struct Deficits(Vec<Deficit>);

use Action::*;
use CaseKind::*;
use Node::*;
use Op::*;
use Outcome::*;
use Role::*;
use Side::{Original, Rooted};
use Stage::{Closing, Initial};
use Window::{Cleanup, Drained, Interior, Leaf, Lookup, Reverse};

const BASE: Owner = Owner(Caller, 3, 0);
const ROOT: Owner = Owner(Root, 4, 0);
const DIRECTORY: Object = Object(Directory, 1, 10, 7);
const ANCHOR: Object = Object(Directory, 1, 11, 7);
const PROVIDER: Object = Object(Directory, 2, 20, 8);
const FILE: Object = Object(Regular, 1, 12, 7);
const OTHER: Object = Object(Directory, 1, 13, 7);

struct Requirement {
    id: &'static str,
    kind: CaseKind,
    operand: &'static str,
    outcome: Outcome,
    facts: Vec<(Slot, Value)>,
    resources: Vec<(Key, Reading)>,
}

impl Requirement {
    fn fact(&mut self, pass: Stage, side: Side, owner: Owner, op: Op, position: u8, value: Value) {
        self.facts
            .push((Slot(pass, side, owner, op, position), value));
    }

    fn stop(&mut self, pass: Stage) {
        let &(Slot(_, side, owner, op, position), _) = self.facts.last().expect("last operation");
        self.fact(
            pass,
            side,
            owner,
            Finish,
            position,
            Value::Stop(self.outcome, op, owner),
        );
    }

    fn require_pass(&mut self, pass: Stage) {
        let generation = if pass == Initial { 1 } else { 6 };
        let (parent, depth) = if self.kind == Deep {
            (Owner(Parent, 5, generation + 2), 3)
        } else {
            (Owner(Parent, 5, generation), 1)
        };
        let subject = if self.kind == Existing {
            Object(Directory, 1, 14, 7)
        } else {
            FILE
        };
        if self.kind == Provider && pass == Initial {
            self.fact(
                pass,
                Original,
                BASE,
                Identify,
                0,
                Value::Provider(
                    PROVIDER,
                    vec![Form::Alias, Form::Child, Form::Component, Form::Route],
                ),
            );
            self.fact(
                pass,
                Original,
                BASE,
                MountProbe,
                0,
                Value::Object(DIRECTORY),
            );
            self.fact(
                pass,
                Original,
                BASE,
                ScopeProbe,
                0,
                Value::Error(ScopeProbe, libc::ENOSYS),
            );
        }
        let (source, form) = match self.kind {
            Hint => (Source::Hint, Form::Child),
            LongRoute | Deep => (Source::Relative, Form::Route),
            Provider => (Source::Descriptor, Form::Alias),
            _ => (Source::Descriptor, Form::Component),
        };
        let changed = pass == Closing && self.outcome == Changed;
        self.fact(
            pass,
            Original,
            BASE,
            Select,
            0,
            Value::Selection(
                source,
                PROVIDER,
                form,
                if changed { OTHER } else { DIRECTORY },
            ),
        );
        if changed {
            return;
        }
        if self.kind == Hint {
            self.fact(
                pass,
                Original,
                BASE,
                HintName,
                0,
                Value::Name(DIRECTORY, b"hint".to_vec(), Ok(FILE)),
            );
        }
        self.fact(pass, Original, BASE, Held, 0, Value::Object(DIRECTORY));
        self.fact(
            pass,
            Original,
            BASE,
            Live,
            0,
            Value::Links(DIRECTORY, u32::from(self.outcome != DirectoryGone)),
        );
        if self.outcome == DirectoryGone {
            return;
        }
        self.fact(pass, Rooted, ROOT, Held, 0, Value::Object(ANCHOR));
        self.fact(
            pass,
            Rooted,
            ROOT,
            Live,
            0,
            Value::Links(ANCHOR, u32::from(self.outcome != RootGone)),
        );
        if self.outcome == RootGone {
            return;
        }
        if self.kind == Restricted {
            for (phase, mode, access) in [
                (0, 0o700, Access::Search),
                (
                    1,
                    if self.outcome == Denied { 0o400 } else { 0o100 },
                    if self.outcome == Denied {
                        Access::ReadOnly
                    } else {
                        Access::Search
                    },
                ),
            ] {
                self.fact(
                    pass,
                    Original,
                    BASE,
                    Held,
                    phase + 1,
                    Value::Object(DIRECTORY),
                );
                self.fact(pass, Rooted, ROOT, Accessible, phase, Value::Object(ANCHOR));
                let result = if phase == 1 && self.outcome == Denied {
                    Err(libc::EACCES)
                } else {
                    Ok(FILE)
                };
                self.fact(
                    pass,
                    Original,
                    BASE,
                    CheckAccess,
                    phase,
                    Value::Access(1000, mode, access, result),
                );
            }
            if self.outcome == Denied {
                return;
            }
        }
        if self.kind == LongRoute || self.outcome == Escaped || self.kind == Deep {
            self.fact(
                pass,
                Original,
                BASE,
                Route,
                0,
                Value::Route(
                    self.operand.as_bytes().to_vec(),
                    if self.outcome == Escaped {
                        OTHER
                    } else {
                        DIRECTORY
                    },
                ),
            );
            if self.outcome == Escaped {
                return;
            }
        }
        if self.kind == Deep {
            for (offset, window) in [(0, Interior), (1, Interior), (2, Leaf)] {
                self.fact(
                    pass,
                    Rooted,
                    Owner(Parent, 5, generation + offset),
                    Visit,
                    offset + 1,
                    Value::Window(window),
                );
            }
        }
        let name = self
            .operand
            .rsplit('/')
            .next()
            .expect("terminal")
            .as_bytes();
        let result = if self.kind == Missing {
            Err(libc::ENOENT)
        } else {
            Ok(subject)
        };
        self.fact(pass, Rooted, parent, Held, depth, Value::Object(DIRECTORY));
        self.fact(
            pass,
            Rooted,
            parent,
            Named,
            depth,
            Value::Name(DIRECTORY, name.to_vec(), result),
        );
        if self.kind == Hardlink {
            self.fact(
                pass,
                Rooted,
                parent,
                Named,
                2,
                Value::Name(DIRECTORY, b"second".to_vec(), Ok(FILE)),
            );
        }
        if self.kind == Missing {
            self.fact(
                pass,
                Rooted,
                parent,
                Named,
                2,
                Value::Name(DIRECTORY, name.to_vec(), result),
            );
        }
        if self.kind == Deep {
            self.fact(
                pass,
                Rooted,
                Owner(Parent, 5, generation + 3),
                Visit,
                2,
                Value::Window(Reverse),
            );
            self.fact(
                pass,
                Rooted,
                Owner(Parent, 5, generation + 4),
                Visit,
                1,
                Value::Window(Window::Rooted),
            );
        }
        if self.kind == Transition && pass == Initial {
            self.fact(pass, Original, BASE, Drain, 0, Value::Released(parent, 0));
        }
    }
}

// The terminal names are modeled bytes, independent of host NAME_MAX.
fn requirements() -> Vec<Requirement> {
    let mut cases = Vec::new();
    for (id, kind, operand, outcome) in [
        ("N-provider", Provider, "alias", Inside),
        ("N-hint", Hint, "hint", Inside),
        ("N-dir-existing", Existing, "existing", Inside),
        ("N-dir-missing", Missing, "missing", Absent),
        ("N-outside", Outside, "../outside", Escaped),
        ("N-restricted-success", Restricted, "allowed", Inside),
        ("N-restricted-unavailable", Restricted, "denied", Denied),
        (
            "N-long-inside",
            LongRoute,
            "inside/abcdefghijklmnopqrstuvwxyz0123456789",
            Inside,
        ),
        (
            "N-long-outside",
            LongRoute,
            "../outside/abcdefghijklmnopqrstuvwxyz0123456789",
            Escaped,
        ),
        ("N-hardlink", Hardlink, "first", Inside),
        ("N-selection-change", SelectionChange, "change", Changed),
        ("N-detached-directory", Detached, "directory", DirectoryGone),
        ("N-detached-root", Detached, "root", RootGone),
        ("N-deep", Deep, "a/b/leaf", Inside),
        ("N-transition", Transition, "transition", Inside),
        ("N-headroom", Headroom, "windows", Accounted),
        ("N-restoration", Restoration, "cases", Accounted),
    ] {
        let mut case = Requirement {
            id,
            kind,
            operand,
            outcome,
            facts: vec![],
            resources: vec![],
        };
        let mut end = Initial;
        if outcome == Accounted {
            case.fact(Initial, Original, BASE, Account, 0, Value::Subjects(15));
        } else {
            case.require_pass(Initial);
            if matches!(outcome, Inside | Absent | Changed) {
                end = Closing;
                case.require_pass(Closing);
            }
        }
        case.stop(end);
        cases.push(case);
    }
    require_resources(&mut cases);
    cases
}

// A pass can stop before acquiring a parent. The first live window then
// contains only caller descriptors. A deep walk reuses slots, never owners.
fn required_windows(kind: CaseKind, outcome: Outcome, pass: Stage) -> Vec<(Window, u8)> {
    if kind == Deep {
        vec![
            (Interior, 1),
            (Interior, 2),
            (Leaf, 3),
            (Reverse, 2),
            (Window::Rooted, 1),
        ]
    } else if matches!(outcome, Escaped | Denied | DirectoryGone | RootGone)
        || (outcome == Changed && pass == Closing)
    {
        vec![(Lookup, 0)]
    } else {
        vec![(Window::Rooted, 1)]
    }
}

fn required_inventory() -> Inventory {
    Inventory {
        callers: [
            Descriptor(BASE, DIRECTORY, 1, libc::O_PATH),
            Descriptor(ROOT, ANCHOR, 1, libc::O_PATH),
        ],
        mode: 0o700,
    }
}

fn require_resources(cases: &mut [Requirement]) {
    let mut spares = Vec::new();
    let mut restorations = Vec::new();
    for case in cases.iter_mut() {
        let mut end = Initial;
        let mut totals = Totals {
            acquired: 0,
            released: 0,
            transferred: 0,
            closed: 0,
        };
        let mut add = |pass, window, depth, owner, reading| {
            let key = Key(case.id.into(), case.outcome, pass, window, depth, owner);
            case.resources.push((key.clone(), reading));
            key
        };
        if case.outcome != Accounted {
            for pass in [Initial, Closing] {
                if pass == Closing && !matches!(case.outcome, Inside | Absent | Changed) {
                    break;
                }
                end = pass;
                let mut last = vec![];
                let mut reached = 0;
                let mut peak = Peak {
                    total: 0,
                    directories: 0,
                };
                for (index, (window, depth)) in required_windows(case.kind, case.outcome, pass)
                    .into_iter()
                    .enumerate()
                {
                    let generation = (if pass == Initial { 1 } else { 6 }) + index as u8;
                    let parent = Owner(Parent, 5, generation);
                    let reader = Owner(Reader, 6, generation);
                    let file = Owner(Terminal, 7, generation);
                    let mut live = vec![];
                    if window != Lookup {
                        live.extend([parent, reader]);
                        if window == Leaf {
                            live.push(file);
                        }
                    }
                    let mut actions: Vec<_> = live.iter().copied().map(Acquire).collect();
                    if !live.is_empty() {
                        actions.push(Transfer(reader));
                        totals.transferred += 1;
                        totals.closed += 1;
                    }
                    actions.push(Sample(live.clone()));
                    for &owner in live.iter().rev() {
                        actions.push(if owner == reader {
                            Close(owner)
                        } else {
                            Release(owner)
                        });
                    }
                    let current = Peak {
                        total: live.len() as u8,
                        directories: if live.is_empty() { 0 } else { 2 },
                    };
                    peak.total = peak.total.max(current.total);
                    peak.directories = peak.directories.max(current.directories);
                    reached = reached.max(depth);
                    totals.acquired += current.total;
                    totals.released += current.total;
                    let key = add(
                        pass,
                        window,
                        depth,
                        live.first().copied().unwrap_or(BASE),
                        Reading::Activity {
                            actions,
                            peak: current,
                        },
                    );
                    let mut alongside = vec![BASE, ROOT];
                    alongside.extend(&live);
                    spares.push((
                        key,
                        Reading::Spare {
                            alongside,
                            simultaneous: (8..16).collect(),
                            returned: (8..16).rev().collect(),
                        },
                    ));
                    last = live;
                }
                let release = last.first().copied();
                add(
                    pass,
                    Drained,
                    reached,
                    release.unwrap_or(BASE),
                    Reading::Drained {
                        last_live: last,
                        last_release: release,
                        remaining: 0,
                        reached,
                        peak,
                    },
                );
            }
        }
        let cleanup = Reading::Restored {
            before: required_inventory(),
            after: required_inventory(),
            totals,
            fixture_removed: true,
            outer_restored: true,
        };
        let key = add(end, Cleanup, 0, BASE, cleanup.clone());
        if case.outcome != Accounted {
            restorations.push((key, cleanup));
        }
    }
    for (id, mut summary) in [("N-headroom", spares), ("N-restoration", restorations)] {
        let owner = cases
            .iter_mut()
            .find(|case| case.id == id)
            .expect("fixed summary");
        summary.append(&mut owner.resources);
        owner.resources = summary;
    }
}

fn unique<T: Ord>(mut items: impl Iterator<Item = T>) -> bool {
    let mut seen = BTreeSet::new();
    items.all(|item| seen.insert(item)) && !seen.is_empty()
}

fn validate_contract(cases: &[Requirement]) {
    assert_eq!(cases.len(), 17);
    assert!(unique(cases.iter().map(|c| c.id)));
    for case in cases {
        assert!(!case.id.is_empty() && !case.operand.is_empty());
        assert!(unique(case.facts.iter().map(|f| f.0)), "{}", case.id);
        assert!(unique(case.resources.iter().map(|r| &r.0)), "{}", case.id);
    }
}

// Compare inventories before order, payloads or cross-case accounting.
// An omitted owner suppresses only deficits inside that missing row.
fn inventory<'a, T: Ord + ?Sized + 'a>(
    owner: &str,
    expected: impl Iterator<Item = &'a T>,
    received: impl Iterator<Item = &'a T>,
    missing: impl Fn(&T) -> Deficit,
    deficits: &mut Vec<Deficit>,
) {
    let keys: Vec<_> = expected.collect();
    let mut seen = BTreeSet::new();
    for key in received {
        if !seen.insert(key) {
            deficits.push(Deficit::Duplicate(owner.into()));
        } else if !keys.contains(&key) {
            deficits.push(Deficit::Extra(owner.into()));
        }
    }
    for key in keys {
        if !seen.contains(key) {
            deficits.push(missing(key));
        }
    }
}

fn compare(cases: &[Requirement], rows: &[Row]) -> Result<(), Deficits> {
    use Deficit::*;
    let mut errors = Vec::new();
    inventory(
        "matrix",
        cases.iter().map(|c| c.id),
        rows.iter().map(|r| r.id.as_str()),
        |id| MissingCase(id.into()),
        &mut errors,
    );
    for case in cases {
        let id = case.id;
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            continue;
        };
        inventory(
            id,
            case.facts.iter().map(|f| &f.0),
            row.facts.iter().map(|f| &f.1),
            |s| MissingObservation(id.into(), *s),
            &mut errors,
        );
        inventory(
            id,
            case.resources.iter().map(|r| &r.0),
            row.resources.iter().map(|r| &r.1),
            |k| MissingResource(id.into(), k.clone()),
            &mut errors,
        );
    }
    if !errors.is_empty() {
        return Err(Deficits(errors));
    }
    for (case, row) in cases.iter().zip(rows) {
        let id = case.id;
        if row.id != id {
            return Err(Deficits(vec![Order("matrix".into())]));
        }
        if row.kind != case.kind
            || row.operand != case.operand
            || row.outcome != case.outcome
            || row.status != Status::Complete
        {
            return Err(Deficits(vec![Header(id.into())]));
        }
        for (i, ((slot, value), fact)) in case.facts.iter().zip(&row.facts).enumerate() {
            if *slot != fact.1 {
                return Err(Deficits(vec![Order(id.into())]));
            }
            if usize::from(fact.0) != i || *value != fact.2 {
                return Err(Deficits(vec![Observation(id.into(), *slot)]));
            }
        }
        // Exact activity includes generation, each stream transfer and close,
        // the live sample, ordered release, zero boundary and both peaks.
        for (i, ((key, reading), resource)) in case.resources.iter().zip(&row.resources).enumerate()
        {
            if *key != resource.1 {
                return Err(Deficits(vec![Order(id.into())]));
            }
            if usize::from(resource.0) != i || *reading != resource.2 {
                return Err(Deficits(vec![Resource(id.into(), key.clone())]));
            }
        }
    }
    reconcile(rows)
}

// Cross-check the independently keyed summaries against the subject, only
// after both inventories have passed. No received depth sets a loop bound.
fn reconcile(rows: &[Row]) -> Result<(), Deficits> {
    for summary in rows.iter().filter(|row| row.outcome == Accounted) {
        for Resource(_, key, reading) in &summary.resources {
            let Key(id, _, pass, window, depth, owner) = key;
            if id == &summary.id {
                continue;
            }
            let error = || Deficits(vec![Deficit::Resource(summary.id.clone(), key.clone())]);
            let subject = rows.iter().find(|row| row.id == *id).ok_or_else(error)?;
            let resource = subject
                .resources
                .iter()
                .find(|r| r.1 == *key)
                .ok_or_else(error)?;
            let matches = match (reading, &resource.2) {
                (Reading::Spare { alongside, .. }, Reading::Activity { actions, .. }) => {
                    let observed = actions.iter().any(
                        |a| matches!(a, Sample(live) if alongside.get(2..) == Some(live.as_slice())),
                    );
                    let site = match (subject.kind, window) {
                        (_, Lookup) => Slot(*pass, Original, BASE, Select, 0),
                        (Deep, _) => Slot(*pass, Rooted, *owner, Visit, *depth),
                        _ => Slot(*pass, Rooted, *owner, Held, *depth),
                    };
                    observed
                        && subject.facts.iter().any(|f| {
                            f.1 == site && (site.3 != Visit || f.2 == Value::Window(*window))
                        })
                },
                (Reading::Restored { .. }, other) => reading == other,
                _ => false,
            };
            if !matches {
                return Err(error());
            }
        }
    }
    Ok(())
}

pub(super) fn verify(
    profile: super::Profile,
    origin: super::Origin,
    probes: &Probes,
    rows: &[Row],
) -> anyhow::Result<()> {
    let cases = requirements();
    validate_contract(&cases);
    if probes.declared != [Identify, MountProbe, ScopeProbe] {
        return Err(Deficits(vec![Deficit::Capabilities]).into());
    }
    compare(&cases, rows)?;
    // There is no trusted full Native producer in this split. Rewriting
    // every wire tag cannot turn the inert invocation into one.
    let expected = match profile {
        super::Profile::Modeled => Provenance::Modeled,
        super::Profile::Native => Provenance::Native,
        _ => unreachable!("ordinary reports have their own preflight"),
    };
    let trusted = match origin {
        super::Origin::Inert => Some(Provenance::Modeled),
        super::Origin::DirectoryChild(_) | super::Origin::OrdinaryChild => None,
    };
    if trusted != Some(expected)
        || probes.origin != expected
        || rows.iter().any(|r| r.origin != expected)
    {
        return Err(Deficits(vec![Deficit::Provenance]).into());
    }
    Ok(())
}

#[path = "plugin_manifest_roster_controls.rs"]
mod controls;
pub use controls::{matrix, reception, resources};
