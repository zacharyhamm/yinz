//! No production call may contribute a fact to the inert receipt.
use super::*;

const INERT: Invocation = Invocation {
    profile: Profile::DirectoryControl,
    origin: Origin::Inert,
};

fn inert() -> Suite {
    let mut suite = Suite {
        soft: 256,
        hard: 512,
        cap: 64,
        baseline: Slots::new(),
        rows: vec![],
        final_slots: Slots::new(),
        final_limits: (256, 512),
    };
    for (i, (id, _)) in CASES.into_iter().enumerate() {
        let mut s = Setup {
            root: 0,
            base: 1,
            target: 2,
            provider: 3,
            parent_pid: 0,
            pid: 123,
            tid: 124,
            uid: 500,
            gid: 500,
            filesystem: [1, 1, libc::PROC_SUPER_MAGIC],
            nodes: BTreeMap::new(),
            listing: vec![],
            outside: vec![],
            forms: vec![],
            scoped: vec![],
            access: vec![],
            capacity: (4..15).collect(),
            occupied: 4,
            available: 60,
            name_max: 255,
            before: Slots::new(),
        };
        for (index, (label, _, _, kind)) in layout(i, &s)
            .into_iter()
            .chain([
                ("worktree", 0, String::new(), DIR),
                ("fixture", 0, String::new(), DIR),
            ])
            .enumerate()
        {
            let proc = matches!(
                label,
                "proc" | "thread" | "pid" | "task" | "tid" | "provider" | "magic"
            );
            s.nodes.insert(
                label.into(),
                Node {
                    object: Object(
                        kind,
                        if proc { 2 } else { 1 },
                        if label == "worktree" {
                            100
                        } else {
                            1 + index as u64
                        },
                        true,
                        if proc { 30 } else { 20 },
                    ),
                    mask: 0x4101,
                    owner: 500,
                    mode: 0o700,
                    links: 1,
                },
            );
        }
        for (fd, key) in [(0, "repo"), (1, "base"), (2, "team"), (3, "provider")] {
            s.before.insert(fd, (s.nodes[key].object, 1, 32768));
        }
        s.forms = forms(i, &s)
            .into_iter()
            .map(|(fd, path, key)| (fd, path, s.nodes.get(key).cloned().ok_or(libc::ENOENT)))
            .collect();
        let route = if i == 3 { "base" } else { "team" };
        s.scoped = vec![
            (route.into(), Ok(s.nodes[route].object)),
            ("2/.".into(), Err(libc::ELOOP)),
            ("./via/2".into(), Err(libc::ELOOP)),
        ];
        if i == 3 {
            s.outside = vec![
                (0, s.nodes["fixture"].clone()),
                (1, s.nodes["slash"].clone()),
                (2, s.nodes["slash"].clone()),
            ]
        } else {
            s.listing = [".", "..", "team", "base"]
                .into_iter()
                .map(String::from)
                .enumerate()
                .collect()
        }
        if i >= 4 {
            let team = &s.nodes["team"];
            let leaf = &s.nodes["leaf"];
            for mode in [0o700, if i == 4 { 0o100 } else { 0o400 }, 0o700] {
                let mut d = team.clone();
                d.mode = mode;
                let lookup = if mode == 0o400 {
                    Err(libc::EACCES)
                } else {
                    Ok(leaf.clone())
                };
                s.access.push(Access {
                    held: d.clone(),
                    prefix: d,
                    sibling: s.nodes["control"].clone(),
                    effective: [
                        if mode == 0o100 { libc::EACCES } else { 0 },
                        if mode == 0o400 { libc::EACCES } else { 0 },
                    ],
                    read: if mode == 0o100 {
                        Err(libc::EACCES)
                    } else {
                        Ok(team.object)
                    },
                    direct: lookup.clone(),
                    alias: lookup,
                });
            }
        }
        let (trace, result) = expectations(i, &s).unwrap();
        suite.rows.push(Row {
            id: id.into(),
            source: Provenance::Modeled,
            status: Status::Complete,
            operand: operand(i, 2),
            after: s.before.clone(),
            setup: s,
            trace,
            result,
            restored: Slots::new(),
            removed: true,
        });
    }
    suite
}

fn wire(s: Suite) -> String {
    encode(&Preflight::Directory(Box::new(s)), &[], &[]).unwrap()
}
fn deficit(s: &Suite, edit: impl FnOnce(&mut Suite)) -> String {
    let mut bad = s.clone();
    edit(&mut bad);
    let direct = verify(&bad, Origin::Inert).unwrap_err();
    let received = receive(INERT, true, wire(bad).as_bytes()).unwrap_err();
    let message = format!("{direct:#}");
    assert_eq!(message, format!("{received:#}"));
    message
}

fn reject(s: &Suite, reason: &str, edit: impl FnOnce(&mut Suite)) {
    let message = deficit(s, edit);
    assert!(message.contains(reason), "{reason}: {message}");
}

pub(super) fn run() {
    let suite = inert();
    let report = wire(suite.clone());
    let bytes = report.as_bytes();
    assert_eq!(receive(INERT, true, bytes).unwrap(), report);
    for invocation in [
        live(1),
        ordinary(true),
        Invocation {
            profile: Profile::Native,
            origin: Origin::DirectoryChild(1),
        },
        Invocation {
            profile: Profile::Directory,
            origin: Origin::Inert,
        },
    ] {
        assert!(receive(invocation, true, bytes).is_err());
    }
    let mut relabeled = suite.clone();
    for r in &mut relabeled.rows {
        r.source = Provenance::Native;
    }
    let relabeled = wire(relabeled);
    for invocation in [
        INERT,
        live(1),
        Invocation {
            profile: Profile::Directory,
            origin: Origin::Inert,
        },
        Invocation {
            profile: Profile::Native,
            origin: Origin::DirectoryChild(1),
        },
    ] {
        assert!(receive(invocation, true, relabeled.as_bytes()).is_err());
    }
    assert!(receive(INERT, false, bytes).is_err());
    for bad in [
        &bytes[..bytes.len() - 1],
        &bytes[..bytes.len() / 2],
        b"\xff",
        &[bytes, bytes].concat(),
        report.replace("\n", "\r\n").as_bytes(),
    ] {
        assert!(receive(INERT, true, bad).is_err());
    }
    for (i, r) in suite.rows.iter().enumerate() {
        reject(&suite, &format!("missing cases {{\"{}\"}}", r.id), |s| {
            s.rows.remove(i);
        });
        reject(&suite, "restoration", |s| s.rows[i].removed = false);
        reject(&suite, "provenance", |s| {
            s.rows[i].source = Provenance::Native
        });
        for edit in 0..6 {
            reject(&suite, "owner, peak or stream", |s| {
                let t = &mut s.rows[i].trace;
                match edit {
                    0 => t.peak += 1,
                    1 => t.directory_peak += 1,
                    2 => t.acquired += 1,
                    3 => t.released += 1,
                    4 => t.transfers += 1,
                    _ => t.closed += 1,
                }
            });
        }
    }
    reject(
        &suite,
        "N-dir-existing prerequisite: missing worktree",
        |s| {
            s.rows[1].setup.nodes.remove("worktree");
            s.rows.swap(0, 1);
        },
    );
    reject(&suite, "N-dir-missing charge 1 ", |s| {
        s.rows[2].trace.work.remove(1);
        s.rows[1].setup.gid += 1;
    });
    reject(&suite, "mixed invocations", |s| s.rows[1].setup.gid += 1);
    reject(
        &suite,
        "effective UID is 0, run as a non-root fixture owner",
        |s| s.rows[0].setup.uid = 0,
    );
    reject(&suite, "process ID 0 must be nonzero", |s| {
        s.rows[0].setup.pid = 0
    });
    reject(&suite, "thread ID 0 must be nonzero", |s| {
        s.rows[0].setup.tid = 0
    });
    reject(
        &suite,
        r#"NAME_MAX is 7 bytes, "existing" requires 8 bytes"#,
        |s| s.rows[1].setup.name_max = 7,
    );
    reject(&suite, "order, provenance", |s| {
        s.rows[0].status = Status::Incomplete
    });
    reject(&suite, "order", |s| s.rows.swap(0, 1));
    reject(&suite, "duplicate", |s| s.rows.push(s.rows[0].clone()));
    reject(&suite, "operation 0", |s| s.rows[0].trace.events.swap(0, 1));
    reject(&suite, "operation 1", |s| {
        let e = s.rows[5].trace.events[0].clone();
        s.rows[5].trace.events.push(e)
    });
    reject(&suite, "production result", |s| {
        s.rows[3].result.stop = None
    });
    reject(&suite, "production result", |s| {
        s.rows[5].result.stop.as_mut().unwrap().2 = Some(libc::ENOENT)
    });
    reject(&suite, "production result", |s| {
        s.rows[1].result.passes[1].endpoint.as_mut().unwrap().1 = "other".into()
    });
    reject(&suite, "production result", |s| {
        s.rows[2].result.passes[1].endpoint.as_mut().unwrap().0 =
            s.rows[2].setup.nodes["repo"].object
    });
    reject(&suite, "outer inventory", |s| {
        s.final_slots
            .insert(64, (s.rows[0].setup.nodes["team"].object, 0, 0));
    });
    reject(&suite, "limits", |s| s.final_limits.0 = 64);
    reject(&suite, "operation", |s| {
        let events = &mut s.rows[0].trace.events;
        for event in events {
            if let Release(ref mut owner, _) = event.2 {
                owner.1 += 1;
                return;
            }
        }
    });
}

// Every omission round-trips the full six-case report. Partition the sweep
// across nextest processes to keep each test within the unit timeout.
pub(super) fn omissions(part: usize, parts: usize) {
    let suite = inert();
    let mut slots = (0..parts).cycle();
    let mut selected = || slots.next().unwrap() == part;
    for (i, r) in suite.rows.iter().enumerate() {
        let id = &r.id;
        for key in r.setup.nodes.keys() {
            if !selected() {
                continue;
            }
            let message = deficit(&suite, |s| {
                s.rows[i].setup.nodes.remove(key);
            });
            assert_eq!(message, format!("{id} prerequisite: missing {key}"));
        }
        for (fd, key) in [(0, "repo"), (1, "base"), (2, "team"), (3, "provider")] {
            if !selected() {
                continue;
            }
            let message = deficit(&suite, |s| {
                s.rows[i].setup.before.remove(&fd);
            });
            assert_eq!(message, format!("{id} prerequisite: {key} fd {fd}"));
        }
        macro_rules! omit {
            ($section:ident, $field:ident, $label:literal) => {
                for j in 0..r.$section.$field.len() {
                    if !selected() {
                        continue;
                    }
                    let expected = format!("{id} {} {j} ", $label);
                    let message = deficit(&suite, |s| {
                        let _ = s.rows[i].$section.$field.remove(j);
                    });
                    assert!(message.starts_with(&expected), "{expected}: {message}");
                }
            };
        }
        omit!(setup, forms, "prerequisite: provider form");
        omit!(setup, scoped, "prerequisite: scoped");
        omit!(setup, access, "prerequisite: effective access");
        omit!(setup, capacity, "prerequisite: capacity");
        omit!(setup, listing, "prerequisite: listing");
        omit!(setup, outside, "prerequisite: outside parent");
        omit!(trace, events, "operation");
        omit!(trace, work, "charge");
    }
}
