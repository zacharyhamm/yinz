//! Three independent descriptions: the verifier's contract in matrix,
//! the omission targets below, and a literal inert run further down.
use super::super::{self as roster, Invocation, Origin, Preflight, Profile};
use super::*;

const MODEL: Invocation = Invocation {
    profile: Profile::Modeled,
    origin: Origin::Inert,
};
const NATIVE: Invocation = Invocation {
    profile: Profile::Native,
    origin: Origin::Inert,
};

struct Targets {
    id: &'static str,
    slots: Vec<Slot>,
    keys: Vec<Key>,
}

fn targets() -> Vec<Targets> {
    // ID, final outcome and last reachable pass. No lookup in either
    // the verifier or the received report selects omission targets.
    let mut result = vec![];
    let mut spare_keys = vec![];
    let mut restored_keys = vec![];
    let base = Owner(Caller, 3, 0);
    let root = Owner(Root, 4, 0);
    for (id, outcome, end) in [
        ("N-provider", Inside, Closing),
        ("N-hint", Inside, Closing),
        ("N-dir-existing", Inside, Closing),
        ("N-dir-missing", Absent, Closing),
        ("N-outside", Escaped, Initial),
        ("N-restricted-success", Inside, Closing),
        ("N-restricted-unavailable", Denied, Initial),
        ("N-long-inside", Inside, Closing),
        ("N-long-outside", Escaped, Initial),
        ("N-hardlink", Inside, Closing),
        ("N-selection-change", Changed, Closing),
        ("N-detached-directory", DirectoryGone, Initial),
        ("N-detached-root", RootGone, Initial),
        ("N-deep", Inside, Closing),
        ("N-transition", Inside, Closing),
        ("N-headroom", Accounted, Initial),
        ("N-restoration", Accounted, Initial),
    ] {
        let mut slots = vec![];
        let mut keys = vec![];
        for (pass, g) in [(Initial, 1), (Closing, 6)] {
            let parent = Owner(Parent, 5, g);
            let original = |op, pos| Slot(pass, Original, base, op, pos);
            let rooted = |op| Slot(pass, Rooted, root, op, 0);
            if outcome == Accounted {
                slots.extend([original(Account, 0), original(Finish, 0)]);
                keys = if id == "N-headroom" {
                    spare_keys.clone()
                } else {
                    restored_keys.clone()
                };
                break;
            }
            if id == "N-provider" && pass == Initial {
                slots.extend([
                    original(Identify, 0),
                    original(MountProbe, 0),
                    original(ScopeProbe, 0),
                ]);
            }
            slots.push(original(Select, 0));
            let changed = id == "N-selection-change" && pass == Closing;
            if id == "N-hint" {
                slots.push(original(HintName, 0))
            }
            if !changed {
                slots.extend([original(Held, 0), original(Live, 0)]);
                if id != "N-detached-directory" {
                    slots.extend([rooted(Held), rooted(Live)])
                }
            }
            if matches!(id, "N-restricted-success" | "N-restricted-unavailable") {
                slots.extend([
                    original(Held, 1),
                    rooted(Accessible),
                    original(CheckAccess, 0),
                    original(Held, 2),
                    Slot(pass, Rooted, root, Accessible, 1),
                    original(CheckAccess, 1),
                ]);
            }
            if matches!(
                id,
                "N-long-inside" | "N-long-outside" | "N-outside" | "N-deep"
            ) {
                slots.push(original(Route, 0));
            }
            let early = end == Initial || changed;
            if early {
                slots.push(match id {
                    "N-detached-root" => rooted(Finish),
                    "N-restricted-unavailable" => original(Finish, 1),
                    _ => original(Finish, 0),
                });
            } else if id == "N-deep" {
                let deep = |offset, op, d| Slot(pass, Rooted, Owner(Parent, 5, g + offset), op, d);
                slots.extend([
                    deep(0, Visit, 1),
                    deep(1, Visit, 2),
                    deep(2, Visit, 3),
                    deep(2, Held, 3),
                    deep(2, Named, 3),
                    deep(3, Visit, 2),
                    deep(4, Visit, 1),
                ]);
                if pass == Closing {
                    slots.push(deep(4, Finish, 1))
                }
            } else {
                let terminal = |op, pos| Slot(pass, Rooted, parent, op, pos);
                slots.extend([terminal(Held, 1), terminal(Named, 1)]);
                let repeated = matches!(id, "N-hardlink" | "N-dir-missing");
                if repeated {
                    slots.push(terminal(Named, 2))
                }
                if id == "N-transition" && pass == Initial {
                    slots.push(original(Drain, 0))
                }
                if pass == Closing {
                    slots.push(terminal(Finish, if repeated { 2 } else { 1 }))
                }
            }
            let key = |window, depth, owner| Key(id.into(), outcome, pass, window, depth, owner);
            let mut window = |w, d, o| {
                let k = key(w, d, o);
                spare_keys.push(k.clone());
                keys.push(k);
            };
            if id == "N-deep" {
                window(Interior, 1, parent);
                window(Interior, 2, Owner(Parent, 5, g + 1));
                window(Leaf, 3, Owner(Parent, 5, g + 2));
                window(Reverse, 2, Owner(Parent, 5, g + 3));
                window(Window::Rooted, 1, Owner(Parent, 5, g + 4));
                keys.push(key(Drained, 3, Owner(Parent, 5, g + 4)));
            } else if early {
                window(Lookup, 0, base);
                keys.push(key(Drained, 0, base));
            } else {
                window(Window::Rooted, 1, parent);
                keys.push(key(Drained, 1, parent));
            }
            if pass == end {
                break;
            }
        }
        let cleanup = Key(id.into(), outcome, end, Cleanup, 0, base);
        if outcome != Accounted {
            restored_keys.push(cleanup.clone())
        }
        keys.push(cleanup);
        result.push(Targets { id, slots, keys });
    }
    result
}

// Literal observations. The helpers here write repeated measurements for
// this fixture only. They never consult the target list or requirements.
const CALLER_FD: Owner = Owner(Caller, 3, 0);
const ROOT_FD: Owner = Owner(Root, 4, 0);
const DIR: Object = Object(Directory, 1, 10, 7);
const REPO: Object = Object(Directory, 1, 11, 7);
const DEVICE: Object = Object(Directory, 2, 20, 8);
const REG: Object = Object(Regular, 1, 12, 7);
const OUT: Object = Object(Directory, 1, 13, 7);

fn row(id: &str, kind: CaseKind, operand: &str, outcome: Outcome) -> Row {
    Row {
        id: id.into(),
        kind,
        origin: Provenance::Modeled,
        status: Status::Complete,
        operand: operand.into(),
        outcome,
        facts: vec![],
        resources: vec![],
    }
}

impl Row {
    fn observe(&mut self, pass: Stage, owner: Owner, op: Op, pos: u8, value: Value) {
        let side = if owner == CALLER_FD { Original } else { Rooted };
        self.facts.push(Observation(
            self.facts.len() as u16,
            Slot(pass, side, owner, op, pos),
            value,
        ));
    }

    fn selected(&mut self, pass: Stage, source: Source, form: Form, object: Object) {
        self.observe(
            pass,
            CALLER_FD,
            Select,
            0,
            Value::Selection(source, DEVICE, form, object),
        );
    }

    fn held_directory(&mut self, pass: Stage, links: u32) {
        self.observe(pass, CALLER_FD, Held, 0, Value::Object(DIR));
        self.observe(pass, CALLER_FD, Live, 0, Value::Links(DIR, links));
    }

    fn held_root(&mut self, pass: Stage, links: u32) {
        self.observe(pass, ROOT_FD, Held, 0, Value::Object(REPO));
        self.observe(pass, ROOT_FD, Live, 0, Value::Links(REPO, links));
    }

    fn access(
        &mut self,
        pass: Stage,
        phase: u8,
        mode: u16,
        access: Access,
        result: Result<Object, i32>,
    ) {
        self.observe(pass, CALLER_FD, Held, phase + 1, Value::Object(DIR));
        self.observe(pass, ROOT_FD, Accessible, phase, Value::Object(REPO));
        self.observe(
            pass,
            CALLER_FD,
            CheckAccess,
            phase,
            Value::Access(1000, mode, access, result),
        );
    }

    fn finish(&mut self, pass: Stage, owner: Owner, op: Op, pos: u8) {
        self.observe(
            pass,
            owner,
            Finish,
            pos,
            Value::Stop(self.outcome, op, owner),
        );
    }

    fn record(&mut self, key: Key, reading: Reading) {
        self.resources
            .push(Resource(self.resources.len() as u16, key, reading));
    }

    fn key(&self, pass: Stage, window: Window, depth: u8, owner: Owner) -> Key {
        Key(self.id.clone(), self.outcome, pass, window, depth, owner)
    }

    fn sample(&mut self, spares: &mut Row, pass: Stage, window: Window, depth: u8, generation: u8) {
        let p = Owner(Parent, 5, generation);
        let r = Owner(Reader, 6, generation);
        let f = Owner(Terminal, 7, generation);
        let (owner, actions, total, directories, alongside) = match window {
            Lookup => (
                CALLER_FD,
                vec![Sample(vec![])],
                0,
                0,
                vec![CALLER_FD, ROOT_FD],
            ),
            Leaf => (
                p,
                vec![
                    Acquire(p),
                    Acquire(r),
                    Acquire(f),
                    Transfer(r),
                    Sample(vec![p, r, f]),
                    Release(f),
                    Close(r),
                    Release(p),
                ],
                3,
                2,
                vec![CALLER_FD, ROOT_FD, p, r, f],
            ),
            _ => (
                p,
                vec![
                    Acquire(p),
                    Acquire(r),
                    Transfer(r),
                    Sample(vec![p, r]),
                    Close(r),
                    Release(p),
                ],
                2,
                2,
                vec![CALLER_FD, ROOT_FD, p, r],
            ),
        };
        let key = self.key(pass, window, depth, owner);
        self.record(
            key.clone(),
            Reading::Activity {
                actions,
                peak: Peak { total, directories },
            },
        );
        spares.record(
            key,
            Reading::Spare {
                alongside,
                simultaneous: vec![8, 9, 10, 11, 12, 13, 14, 15],
                returned: vec![15, 14, 13, 12, 11, 10, 9, 8],
            },
        );
    }

    fn empty_pass(&mut self, spares: &mut Row, pass: Stage) {
        self.sample(spares, pass, Lookup, 0, 0);
        self.record(
            self.key(pass, Drained, 0, CALLER_FD),
            Reading::Drained {
                last_live: vec![],
                last_release: None,
                remaining: 0,
                reached: 0,
                peak: Peak {
                    total: 0,
                    directories: 0,
                },
            },
        );
    }

    fn drained(&mut self, pass: Stage, g: u8, reached: u8, total: u8) {
        let last = Owner(Parent, 5, g);
        self.record(
            self.key(pass, Drained, reached, last),
            Reading::Drained {
                last_live: vec![last, Owner(Reader, 6, g)],
                last_release: Some(last),
                remaining: 0,
                reached,
                peak: Peak {
                    total,
                    directories: 2,
                },
            },
        );
    }

    fn restored(&mut self, pass: Stage, count: u8, streams: u8, summary: Option<&mut Row>) {
        let snapshot = Inventory {
            callers: [
                Descriptor(CALLER_FD, DIR, 1, libc::O_PATH),
                Descriptor(ROOT_FD, REPO, 1, libc::O_PATH),
            ],
            mode: 0o700,
        };
        let key = self.key(pass, Cleanup, 0, CALLER_FD);
        let reading = Reading::Restored {
            before: snapshot,
            after: snapshot,
            totals: Totals {
                acquired: count,
                released: count,
                transferred: streams,
                closed: streams,
            },
            fixture_removed: true,
            outer_restored: true,
        };
        if let Some(other) = summary {
            other.record(key.clone(), reading.clone())
        }
        self.record(key, reading);
    }
}

fn literal() -> Vec<Row> {
    let mut rows = vec![];
    let mut spares = row("N-headroom", Headroom, "windows", Accounted);
    let mut restored = row("N-restoration", Restoration, "cases", Accounted);
    for mut r in [
        row("N-provider", Provider, "alias", Inside),
        row("N-hint", Hint, "hint", Inside),
        row("N-dir-existing", Existing, "existing", Inside),
        row("N-dir-missing", Missing, "missing", Absent),
        row("N-outside", Outside, "../outside", Escaped),
        row("N-restricted-success", Restricted, "allowed", Inside),
        row("N-restricted-unavailable", Restricted, "denied", Denied),
        row(
            "N-long-inside",
            LongRoute,
            "inside/abcdefghijklmnopqrstuvwxyz0123456789",
            Inside,
        ),
        row(
            "N-long-outside",
            LongRoute,
            "../outside/abcdefghijklmnopqrstuvwxyz0123456789",
            Escaped,
        ),
        row("N-hardlink", Hardlink, "first", Inside),
        row("N-selection-change", SelectionChange, "change", Changed),
        row("N-detached-directory", Detached, "directory", DirectoryGone),
        row("N-detached-root", Detached, "root", RootGone),
        row("N-deep", Deep, "a/b/leaf", Inside),
        row("N-transition", Transition, "transition", Inside),
    ] {
        if r.kind == Provider {
            r.observe(
                Initial,
                CALLER_FD,
                Identify,
                0,
                Value::Provider(
                    DEVICE,
                    vec![Form::Alias, Form::Child, Form::Component, Form::Route],
                ),
            );
            r.observe(Initial, CALLER_FD, MountProbe, 0, Value::Object(DIR));
            r.observe(
                Initial,
                CALLER_FD,
                ScopeProbe,
                0,
                Value::Error(ScopeProbe, libc::ENOSYS),
            );
        }
        for (pass, g) in [(Initial, 1), (Closing, 6)] {
            match r.kind {
                Provider => r.selected(pass, Source::Descriptor, Form::Alias, DIR),
                Hint => {
                    r.selected(pass, Source::Hint, Form::Child, DIR);
                    r.observe(
                        pass,
                        CALLER_FD,
                        HintName,
                        0,
                        Value::Name(DIR, b"hint".to_vec(), Ok(REG)),
                    );
                },
                Deep | LongRoute => r.selected(pass, Source::Relative, Form::Route, DIR),
                SelectionChange if pass == Closing => {
                    r.selected(Closing, Source::Descriptor, Form::Component, OUT);
                    r.finish(Closing, CALLER_FD, Select, 0);
                    r.empty_pass(&mut spares, Closing);
                    break;
                },
                _ => r.selected(pass, Source::Descriptor, Form::Component, DIR),
            }
            if r.outcome == DirectoryGone {
                r.held_directory(Initial, 0);
                r.finish(Initial, CALLER_FD, Live, 0);
                r.empty_pass(&mut spares, Initial);
                break;
            }
            r.held_directory(pass, 1);
            if r.outcome == RootGone {
                r.held_root(Initial, 0);
                r.finish(Initial, ROOT_FD, Live, 0);
                r.empty_pass(&mut spares, Initial);
                break;
            }
            r.held_root(pass, 1);
            if r.kind == Restricted {
                r.access(pass, 0, 0o700, Access::Search, Ok(REG));
                if r.outcome == Denied {
                    r.access(Initial, 1, 0o400, Access::ReadOnly, Err(libc::EACCES));
                    r.finish(Initial, CALLER_FD, CheckAccess, 1);
                    r.empty_pass(&mut spares, Initial);
                    break;
                }
                r.access(pass, 1, 0o100, Access::Search, Ok(REG));
            }
            if r.outcome == Escaped {
                r.observe(
                    Initial,
                    CALLER_FD,
                    Route,
                    0,
                    Value::Route(r.operand.as_bytes().to_vec(), OUT),
                );
                r.finish(Initial, CALLER_FD, Route, 0);
                r.empty_pass(&mut spares, Initial);
                break;
            }
            if matches!(r.kind, LongRoute | Deep) {
                r.observe(
                    pass,
                    CALLER_FD,
                    Route,
                    0,
                    Value::Route(r.operand.as_bytes().to_vec(), DIR),
                );
            }
            let (p, depth) = if r.kind == Deep {
                r.observe(pass, Owner(Parent, 5, g), Visit, 1, Value::Window(Interior));
                r.observe(
                    pass,
                    Owner(Parent, 5, g + 1),
                    Visit,
                    2,
                    Value::Window(Interior),
                );
                r.observe(pass, Owner(Parent, 5, g + 2), Visit, 3, Value::Window(Leaf));
                (Owner(Parent, 5, g + 2), 3)
            } else {
                (Owner(Parent, 5, g), 1)
            };
            r.observe(pass, p, Held, depth, Value::Object(DIR));
            let name = match r.kind {
                Deep => b"leaf".to_vec(),
                LongRoute => b"abcdefghijklmnopqrstuvwxyz0123456789".to_vec(),
                _ => r.operand.as_bytes().to_vec(),
            };
            let result = match r.kind {
                Missing => Err(libc::ENOENT),
                Existing => Ok(Object(Directory, 1, 14, 7)),
                _ => Ok(REG),
            };
            r.observe(pass, p, Named, depth, Value::Name(DIR, name, result));
            let position = match r.kind {
                Hardlink => {
                    r.observe(
                        pass,
                        p,
                        Named,
                        2,
                        Value::Name(DIR, b"second".to_vec(), Ok(REG)),
                    );
                    2
                },
                Missing => {
                    r.observe(
                        pass,
                        p,
                        Named,
                        2,
                        Value::Name(DIR, b"missing".to_vec(), Err(libc::ENOENT)),
                    );
                    2
                },
                _ => 1,
            };
            if r.kind == Transition && pass == Initial {
                r.observe(
                    Initial,
                    CALLER_FD,
                    Drain,
                    0,
                    Value::Released(Owner(Parent, 5, 1), 0),
                );
            }
            if r.kind == Deep {
                r.observe(
                    pass,
                    Owner(Parent, 5, g + 3),
                    Visit,
                    2,
                    Value::Window(Reverse),
                );
                let last = Owner(Parent, 5, g + 4);
                r.observe(pass, last, Visit, 1, Value::Window(Window::Rooted));
                if pass == Closing {
                    r.finish(Closing, last, Visit, 1)
                }
                r.sample(&mut spares, pass, Interior, 1, g);
                r.sample(&mut spares, pass, Interior, 2, g + 1);
                r.sample(&mut spares, pass, Leaf, 3, g + 2);
                r.sample(&mut spares, pass, Reverse, 2, g + 3);
                r.sample(&mut spares, pass, Window::Rooted, 1, g + 4);
                r.drained(pass, g + 4, 3, 3);
            } else {
                if pass == Closing {
                    r.finish(Closing, p, Named, position)
                }
                r.sample(&mut spares, pass, Window::Rooted, 1, g);
                r.drained(pass, g, 1, 2);
            }
        }
        match r.outcome {
            Inside if r.kind == Deep => r.restored(Closing, 22, 10, Some(&mut restored)),
            Inside | Absent => r.restored(Closing, 4, 2, Some(&mut restored)),
            Changed => r.restored(Closing, 2, 1, Some(&mut restored)),
            _ => r.restored(Initial, 0, 0, Some(&mut restored)),
        }
        rows.push(r);
    }
    for mut summary in [spares, restored] {
        summary.observe(Initial, CALLER_FD, Account, 0, Value::Subjects(15));
        summary.finish(Initial, CALLER_FD, Account, 0);
        summary.restored(Initial, 0, 0, None);
        rows.push(summary);
    }
    rows
}

#[derive(Clone)]
struct Report {
    probes: Probes,
    rows: Vec<Row>,
}

impl Report {
    fn encode(&self) -> String {
        roster::encode(&Preflight::Matrix(self.probes.clone()), &[], &self.rows).unwrap()
    }

    fn reject(&self, invocation: Invocation, expected: Vec<Deficit>) {
        let direct = roster::verify(
            invocation,
            &Preflight::Matrix(self.probes.clone()),
            &[],
            &self.rows,
            true,
        )
        .unwrap_err();
        let wire = roster::receive(invocation, true, self.encode().as_bytes()).unwrap_err();
        for error in [direct, wire] {
            assert_eq!(
                error.downcast::<Deficits>().expect("semantic failure").0,
                expected
            );
        }
    }

    fn mutate(&self, expected: Deficit, change: impl FnOnce(&mut Report)) {
        let mut copy = self.clone();
        change(&mut copy);
        copy.reject(MODEL, vec![expected]);
    }

    fn resource(&self, index: usize, at: usize, change: impl FnOnce(&mut Reading)) {
        let t = &targets()[index];
        self.mutate(Deficit::Resource(t.id.into(), t.keys[at].clone()), |m| {
            change(&mut m.rows[index].resources[at].2)
        });
    }

    fn fact(&self, index: usize, at: usize, change: impl FnOnce(&mut Observation)) {
        let t = &targets()[index];
        self.mutate(Deficit::Observation(t.id.into(), t.slots[at]), |m| {
            change(&mut m.rows[index].facts[at])
        });
    }
}

fn complete() -> Report {
    let report = Report {
        probes: Probes {
            origin: Provenance::Modeled,
            declared: vec![Identify, MountProbe, ScopeProbe],
        },
        rows: literal(),
    };
    roster::verify(
        MODEL,
        &Preflight::Matrix(report.probes.clone()),
        &[],
        &report.rows,
        true,
    )
    .unwrap();
    let bytes = report.encode();
    assert_eq!(
        roster::receive(MODEL, true, bytes.as_bytes()).unwrap(),
        bytes
    );
    report.reject(NATIVE, vec![Deficit::Provenance]);

    let expected = targets();
    let contract = requirements();
    assert_eq!(expected.len(), 17);
    assert_eq!(report.rows.len(), 17);
    assert!(unique(expected.iter().map(|t| t.id)));
    for ((t, c), r) in expected.iter().zip(contract).zip(&report.rows) {
        assert_eq!((t.id, t.id), (c.id, r.id.as_str()));
        assert!(unique(t.slots.iter()) && unique(t.keys.iter()));
        assert!(
            t.slots.iter().copied().eq(c.facts.iter().map(|f| f.0)),
            "{} contract slots",
            t.id
        );
        assert!(
            t.slots.iter().copied().eq(r.facts.iter().map(|f| f.1)),
            "{} observed slots",
            t.id
        );
        assert!(
            t.keys.iter().eq(c.resources.iter().map(|v| &v.0)),
            "{} contract keys",
            t.id
        );
        assert!(
            t.keys.iter().eq(r.resources.iter().map(|v| &v.1)),
            "{} observed keys",
            t.id
        );
    }
    report
}

pub fn matrix() {
    let report = complete();
    let mut omissions = 0;
    for (i, t) in targets().into_iter().enumerate() {
        report.mutate(Deficit::MissingCase(t.id.into()), |m| {
            m.rows.remove(i);
        });
        for (j, slot) in t.slots.into_iter().enumerate() {
            report.mutate(Deficit::MissingObservation(t.id.into(), slot), |m| {
                m.rows[i].facts.remove(j);
            });
            omissions += 1;
        }
    }
    assert_eq!(omissions, 220);
    eprintln!("Modeled omissions: 17 cases, {omissions} observations");
    let t = targets();
    let mut multiple = report.clone();
    multiple.rows[3].facts.remove(1);
    multiple.rows[5].resources.remove(2);
    multiple.rows.remove(1);
    multiple.reject(
        MODEL,
        vec![
            Deficit::MissingCase("N-hint".into()),
            Deficit::MissingObservation("N-dir-missing".into(), t[3].slots[1]),
            Deficit::MissingResource("N-restricted-success".into(), t[5].keys[2].clone()),
        ],
    );

    for change in [
        (|p: &mut Probes| {
            p.declared.pop();
        }) as fn(&mut Probes),
        |p| p.declared.push(Named),
        |p| p.declared[2] = MountProbe,
    ] {
        report.mutate(Deficit::Capabilities, |m| change(&mut m.probes))
    }
    report.fact(0, 1, |f| f.2 = Value::Unmeasured);
    report.fact(0, 2, |f| f.2 = Value::Object(DIR));
    report.fact(0, 2, |f| f.2 = Value::Error(ScopeProbe, libc::EPERM));
    report.fact(1, 0, |f| {
        f.2 = Value::Selection(Source::Descriptor, DEVICE, Form::Child, DIR)
    });
    report.fact(1, 1, |f| f.2 = Value::Name(OUT, b"hint".to_vec(), Ok(REG)));
    report.fact(3, 7, |f| {
        f.2 = Value::Name(DIR, b"missing".to_vec(), Ok(REG))
    });
    report.fact(9, 7, |f| f.2 = Value::Name(DIR, b"first".to_vec(), Ok(REG)));
    report.fact(10, 7, |f| {
        f.2 = Value::Selection(Source::Descriptor, DEVICE, Form::Component, DIR)
    });
    report.fact(11, 3, |f| f.2 = Value::Stop(RootGone, Live, ROOT_FD));
    report.fact(12, 4, |f| f.2 = Value::Links(REPO, 1));
    report.fact(5, 10, |f| {
        f.2 = Value::Access(1000, 0o400, Access::ReadOnly, Err(libc::EACCES))
    });
    report.fact(6, 10, |f| {
        f.2 = Value::Access(1000, 0o100, Access::Search, Ok(REG))
    });
    report.fact(6, 10, |f| {
        f.2 = Value::Access(1000, 0o400, Access::ReadOnly, Err(libc::EPERM))
    });
    report.fact(6, 9, |f| f.2 = Value::Unmeasured);
    report.fact(0, 1, |f| f.0 = 0);
    report.fact(0, 2, |f| f.0 = u16::MAX);
    for slot in [
        Slot(Closing, Original, CALLER_FD, Identify, 0),
        Slot(Initial, Rooted, CALLER_FD, Identify, 0),
        Slot(Initial, Original, ROOT_FD, Identify, 0),
        Slot(Initial, Original, Owner(Caller, 3, 1), Identify, 0),
    ] {
        let mut copy = report.clone();
        copy.rows[0].facts[0].1 = slot;
        copy.reject(
            MODEL,
            vec![
                Deficit::Extra("N-provider".into()),
                Deficit::MissingObservation("N-provider".into(), t[0].slots[0]),
            ],
        );
    }
}

pub fn resources() {
    let report = complete();
    let mut omissions = 0;
    for (i, t) in targets().into_iter().enumerate() {
        for (j, key) in t.keys.into_iter().enumerate() {
            report.mutate(Deficit::MissingResource(t.id.into(), key), |m| {
                m.rows[i].resources.remove(j);
            });
            omissions += 1;
        }
    }
    assert_eq!(omissions, 123);
    eprintln!("Modeled omissions: {omissions} resource keys");
    let deep = &targets()[13];
    report.mutate(
        Deficit::Resource(deep.id.into(), deep.keys[1].clone()),
        |m| {
            m.rows[13].resources[1].0 = 0;
        },
    );
    report.mutate(Deficit::Extra("N-headroom".into()), |m| {
        let mut extra = m.rows[15].resources[0].clone();
        let Key(_, _, _, _, depth, _) = &mut extra.1;
        *depth = 99;
        m.rows[15].resources.push(extra);
    });
    report.resource(13, 11, |v| {
        if let Reading::Drained { reached, .. } = v {
            *reached = 2
        }
    });
    report.resource(13, 5, |v| {
        if let Reading::Drained { peak, .. } = v {
            peak.directories = 3
        }
    });
    report.resource(13, 2, |v| {
        if let Reading::Activity { peak, .. } = v {
            peak.total = 2
        }
    });
    report.resource(13, 1, |v| {
        if let Reading::Activity { actions, .. } = v {
            actions[0] = Acquire(Owner(Parent, 5, 1))
        }
    });
    report.resource(14, 1, |v| {
        if let Reading::Drained { remaining, .. } = v {
            *remaining = 1
        }
    });
    report.resource(14, 1, |v| {
        if let Reading::Drained { last_release, .. } = v {
            *last_release = None
        }
    });
    report.resource(14, 2, |v| {
        if let Reading::Activity { actions, .. } = v {
            actions[0] = Acquire(Owner(Parent, 5, 1))
        }
    });
    report.resource(14, 0, |v| {
        if let Reading::Activity { actions, .. } = v {
            actions.swap(1, 2)
        }
    });
    report.resource(14, 0, |v| {
        if let Reading::Activity { actions, .. } = v {
            actions.push(Release(Owner(Parent, 5, 1)))
        }
    });
    report.resource(14, 0, |v| {
        if let Reading::Activity { actions, .. } = v {
            actions[4] = Close(Owner(Parent, 5, 1))
        }
    });
    report.resource(14, 0, |v| {
        if let Reading::Activity { actions, .. } = v {
            actions[0] = Acquire(Owner(Parent, 3, 1))
        }
    });
    report.resource(15, 0, |v| {
        if let Reading::Spare { simultaneous, .. } = v {
            simultaneous.pop();
        }
    });
    report.resource(15, 0, |v| {
        if let Reading::Spare { simultaneous, .. } = v {
            simultaneous.fill(8)
        }
    });
    report.resource(15, 0, |v| {
        if let Reading::Spare { simultaneous, .. } = v {
            simultaneous[0] = 5
        }
    });
    report.resource(15, 0, |v| {
        if let Reading::Spare { returned, .. } = v {
            returned.pop();
        }
    });
    report.resource(15, 0, |v| *v = report.rows[15].resources[1].2.clone());
    report.resource(16, 0, |v| {
        if let Reading::Restored { after, .. } = v {
            after.callers[0].0 = Owner(Caller, 4, 0)
        }
    });
    report.resource(16, 0, |v| {
        if let Reading::Restored { after, .. } = v {
            after.callers[0].1 = OUT
        }
    });
    report.resource(16, 0, |v| {
        if let Reading::Restored { after, .. } = v {
            after.callers[0].2 = 0
        }
    });
    report.resource(16, 0, |v| {
        if let Reading::Restored { after, .. } = v {
            after.callers[0].3 = 0
        }
    });
    report.resource(16, 5, |v| {
        if let Reading::Restored { after, .. } = v {
            after.mode = 0o100
        }
    });
    report.resource(16, 6, |v| {
        if let Reading::Restored { after, .. } = v {
            after.mode = 0o400
        }
    });
    report.resource(16, 4, |v| {
        if let Reading::Restored { totals, .. } = v {
            totals.acquired = 1;
            totals.released = 1
        }
    });
    report.resource(0, 4, |v| {
        if let Reading::Restored { totals, .. } = v {
            totals.closed = 1
        }
    });
    report.resource(16, 14, |v| {
        if let Reading::Restored { totals, .. } = v {
            totals.released = 0
        }
    });
    report.resource(16, 11, |v| {
        if let Reading::Restored {
            fixture_removed, ..
        } = v
        {
            *fixture_removed = false
        }
    });
    report.resource(16, 12, |v| {
        if let Reading::Restored { outer_restored, .. } = v {
            *outer_restored = false
        }
    });
    report.resource(16, 15, |v| *v = Reading::Unmeasured);

    report.mutate(Deficit::Order("N-transition".into()), |m| {
        let facts = &mut m.rows[14].facts;
        facts.swap(7, 8);
        facts[7].0 = 7;
        facts[8].0 = 8;
    });
    let mut delayed = report.clone();
    let resources = &mut delayed.rows[14].resources;
    resources.swap(1, 2);
    resources[1].0 = 1;
    resources[2].0 = 2;
    delayed.reject(MODEL, vec![Deficit::Order("N-transition".into())]);
}

pub fn reception() {
    let report = complete();
    let provider = || "N-provider".to_string();
    let matrix = || "matrix".to_string();
    report.mutate(Deficit::Order(matrix()), |m| m.rows.swap(0, 1));
    report.mutate(Deficit::Duplicate(matrix()), |m| {
        m.rows.push(m.rows[0].clone())
    });
    report.mutate(Deficit::Extra(matrix()), |m| {
        let mut extra = m.rows[0].clone();
        extra.id = "extra".into();
        m.rows.push(extra);
    });
    let mut substitution = report.clone();
    substitution.rows[1] = substitution.rows[0].clone();
    substitution.reject(
        MODEL,
        vec![
            Deficit::Duplicate(matrix()),
            Deficit::MissingCase("N-hint".into()),
        ],
    );
    for status in [Status::Failed, Status::Incomplete] {
        report.mutate(Deficit::Header(provider()), |m| m.rows[0].status = status);
    }
    report.mutate(Deficit::Header(provider()), |m| m.rows[0].kind = Hint);
    report.mutate(Deficit::Header(provider()), |m| {
        m.rows[0].operand = "other".into()
    });
    report.mutate(Deficit::Header(provider()), |m| m.rows[0].outcome = Denied);
    report.mutate(Deficit::Order(provider()), |m| {
        let facts = &mut m.rows[0].facts;
        facts.swap(1, 2);
        facts[1].0 = 1;
        facts[2].0 = 2;
    });
    report.mutate(Deficit::Order(provider()), |m| {
        let resources = &mut m.rows[0].resources;
        resources.swap(0, 1);
        resources[0].0 = 0;
        resources[1].0 = 1;
    });
    report.mutate(Deficit::Duplicate(provider()), |m| {
        let r = &mut m.rows[0];
        r.facts.push(r.facts[0].clone());
    });
    report.mutate(Deficit::Duplicate(provider()), |m| {
        let r = &mut m.rows[0];
        r.resources.push(r.resources[0].clone());
    });
    report.mutate(Deficit::Extra("N-outside".into()), |m| {
        let closing = m.rows[1].facts[8].clone();
        m.rows[4].facts.push(closing);
    });
    report.mutate(Deficit::Provenance, |m| {
        m.rows[1].origin = Provenance::Native
    });
    let mut relabeled = report.clone();
    relabeled.probes.origin = Provenance::Native;
    for r in &mut relabeled.rows {
        r.origin = Provenance::Native
    }
    for invocation in [MODEL, NATIVE] {
        relabeled.reject(invocation, vec![Deficit::Provenance]);
    }
    let mut partial = report.clone();
    partial.rows.remove(7);
    partial.reject(NATIVE, vec![Deficit::MissingCase("N-long-inside".into())]);

    report.reject(
        Invocation {
            profile: Profile::Modeled,
            origin: Origin::OrdinaryChild,
        },
        vec![Deficit::Provenance],
    );
    let bytes = report.encode();
    let (measured, ordinary) = roster::modeled(false);
    let baseline = roster::encode(&Preflight::Measured(measured), &ordinary, &[]).unwrap();
    assert_eq!(
        roster::receive(roster::CONTROL, true, baseline.as_bytes()).unwrap(),
        baseline
    );
    let both = roster::encode(
        &Preflight::Matrix(report.probes.clone()),
        &ordinary,
        &report.rows,
    )
    .unwrap();
    let unavailable = Preflight::Unavailable(roster::Unavailable::new(
        "roster",
        "statx",
        roster::Shortfall::Statx(libc::ENOSYS),
    ));
    let shortfall = roster::encode(&unavailable, &[], &[]).unwrap();
    let mixed = roster::encode(&unavailable, &[], &report.rows).unwrap();
    let lines: Vec<_> = bytes.split_inclusive('\n').collect();
    let last = lines.last().unwrap();
    for profile in [MODEL, NATIVE] {
        let fail = |success, input: &[u8], message: &str| {
            let err = roster::receive(profile, success, input).unwrap_err();
            assert!(
                err.to_string().contains(message),
                "expected {message}, got {err:#}"
            );
        };
        fail(false, bytes.as_bytes(), "child failed");
        fail(true, &[255], "invalid roster bytes");
        fail(true, b"", "missing final restoration");
        fail(true, baseline.as_bytes(), "ordinary records");
        fail(true, both.as_bytes(), "ordinary records");
        fail(true, shortfall.as_bytes(), "missing matrix prerequisites");
        fail(true, mixed.as_bytes(), "missing matrix prerequisites");
        for (bad, reason) in [
            (lines[1..].concat(), "unexpected roster line"),
            (lines[..18].concat(), "missing final restoration"),
            (
                format!("{}{last}{}", lines[0], lines[1..].concat()),
                "unexpected roster line",
            ),
            (format!("{}{bytes}", lines[0]), "unexpected roster line"),
            (format!("{bytes}{bytes}"), "unexpected roster line"),
            (format!("noise{bytes}"), "missing roster prefix"),
            (
                bytes.replacen(roster::PREFIX, "", 1),
                "missing roster prefix",
            ),
            (bytes.replacen("{", "{!", 1), "malformed roster line"),
            (
                bytes.replacen("\"id\":", "\"extra\":0,\"id\":", 1),
                "malformed roster line",
            ),
            (
                bytes.replacen("\"id\":", "\"id\":\"x\",\"id\":", 1),
                "malformed roster line",
            ),
            (
                bytes.replacen("\"status\":\"Complete\",", "", 1),
                "malformed roster line",
            ),
            (
                bytes[..bytes.len() - 4].to_string(),
                "malformed roster line",
            ),
            (bytes.trim_end().into(), "noncanonical"),
            (bytes.replace('\n', "\r\n"), "noncanonical"),
            (bytes.replacen("{", "{ ", 1), "noncanonical"),
        ] {
            fail(true, bad.as_bytes(), reason)
        }
    }
}
