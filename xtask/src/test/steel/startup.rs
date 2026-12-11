use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const S: u64 = 1_000_000_000;
const NAMES: [&str; 17] = [
    "pending",
    "revoked",
    "exec_revoked",
    "promotion_queued",
    "exec_queued",
    "refused",
    "short_publication",
    "short_ack",
    "short_promotion_grant",
    "short_exec_grant",
    "exec_enoent",
    "witness_closed",
    "before_ready",
    "unpublished",
    "report_stop",
    "report_unwind",
    "late_child",
];

fn number(v: &Value) -> Result<u64> {
    v.as_u64().context("missing unsigned observation")
}
fn pid(v: &Value) -> Result<u64> {
    let p = number(v)?;
    ensure!((2..=i32::MAX as u64).contains(&p), "invalid PID");
    Ok(p)
}

// The runner defines the expected graph from the selected test alone.
// Concurrent helper exits and abort wakes have separate predecessor edges.
#[derive(Default)]
struct Graph {
    nodes: Vec<&'static str>,
    edges: Vec<(&'static str, &'static str)>,
}
impl Graph {
    fn chain(&mut self, names: &[&'static str]) {
        for &key in names {
            if !self.nodes.contains(&key) {
                self.nodes.push(key);
            }
        }
        for pair in names.windows(2) {
            self.edges.push((pair[0], pair[1]));
        }
    }
}

struct Spec {
    graph: Graph,
    grants: Vec<(u64, bool)>,
    result: &'static str,
    child: bool,
    limits: [u64; 5],
}
fn spec(name: &str) -> Spec {
    let mut g = Graph::default();
    let child = matches!(
        name,
        "late_child" | "exec_queued" | "report_unwind" | "before_ready" | "unpublished"
    );
    let result = match name {
        "pending" | "refused" => "ETIMEDOUT",
        "short_promotion_grant" | "short_exec_grant" => "EPROTO",
        "exec_enoent" | "witness_closed" | "report_stop" => "ENOENT",
        "before_ready" => "deadline",
        "unpublished" => "unpublished",
        _ if child => "cancelled",
        _ => "ECANCELED",
    };
    let mut grants = Vec::new();
    let mut main = vec!["armed", "caller_park", "spawn", "pending"];
    if name == "pending" {
        main.push("expired");
    } else {
        if name == "witness_closed" {
            main.push("reader_closed");
        }
        main.push("witness64");
        for first in [true, false] {
            let (publication, park, issue, close, release, read, decision, action) = if first {
                (
                    if name == "short_publication" {
                        "publication63"
                    } else {
                        "publication64"
                    },
                    "park1",
                    "issue1",
                    "close1",
                    "release1",
                    "read1",
                    "decision1",
                    "leader",
                )
            } else {
                (
                    if name == "short_ack" {
                        "ack63"
                    } else {
                        "ack64"
                    },
                    "park2",
                    "issue2",
                    "close2",
                    "release2",
                    "read2",
                    "decision2",
                    "exec",
                )
            };
            main.extend([publication, park]);
            if !first && name == "refused" {
                main.extend(["withheld", release, read, "expired"]);
                grants.push((0, false));
                break;
            }
            let denied = if first {
                matches!(name, "revoked" | "short_publication")
            } else {
                matches!(name, "exec_revoked" | "short_ack" | "promotion_queued")
            };
            let short = name
                == if first {
                    "short_promotion_grant"
                } else {
                    "short_exec_grant"
                };
            if denied && !main.contains(&"cancel") {
                main.push("cancel");
            }
            main.push(issue);
            if name
                == if first {
                    "promotion_queued"
                } else {
                    "exec_queued"
                }
            {
                main.push("cancel");
            }
            main.extend([close, release, read, decision]);
            grants.push((
                if denied {
                    0
                } else if short {
                    63
                } else {
                    64
                },
                true,
            ));
            if denied || short {
                break;
            }
            main.push(action);
        }
    }
    if name == "late_child" {
        main.extend([
            "cancel",
            "sent",
            "controller_exit",
            "controller_join",
            "completion",
        ]);
    }
    main.push("compared");
    if child {
        main.extend(["owned", "challenge"]);
        match name {
            "before_ready" => main.extend(["receive", "evaluate", "ready_park", "empty"]),
            "unpublished" => main.push("panic"),
            "report_unwind" => main.extend([
                "owner_park",
                "cancel",
                "sent",
                "inject",
                "abort",
                "abort_owner",
                "owner_wake",
                "denied",
            ]),
            _ => main.push("denied"),
        }
        main.push("disposed");
    } else {
        main.push("refusal");
    }
    main.push("result");
    if !main.contains(&"cancel") {
        main.push("cancel");
    }
    if !main.contains(&"sent") {
        main.push("sent");
    }
    g.chain(&main);
    g.chain(&["result", "owner_exit", "owner_join"]);
    g.chain(&[
        "sent",
        "controller_exit",
        "controller_join",
        "owner_join",
        "caller_join",
    ]);
    if name == "report_unwind" {
        g.chain(&["abort", "abort_caller", "caller_wake", "received"]);
        g.chain(&["abort_owner", "controller_join"]);
        g.chain(&["abort_caller", "controller_join"]);
        g.chain(&["caller_join", "recovered"]);
    } else {
        g.chain(&["owner_join", "release_caller", "caller_open", "received"]);
    }
    g.chain(&["received", result, "caller_exit", "caller_join"]);
    let limits = if name == "before_ready" {
        [10, 15, 42, 45, 48]
    } else {
        [
            if matches!(name, "pending" | "refused") {
                6
            } else {
                10
            },
            15,
            15,
            20,
            25,
        ]
    };
    Spec {
        graph: g,
        grants,
        result,
        child,
        limits: limits.map(|n| n * S),
    }
}

pub(crate) fn validate(r: &Value, case: &str) -> Result<()> {
    let name = case
        .strip_prefix("worker::client::tests::worker_startup_")
        .context("startup case")?;
    let index = NAMES
        .iter()
        .position(|n| *n == name)
        .context("unknown startup")?;
    let keys = [
        "run",
        "case",
        "group",
        "config",
        "image",
        "inode",
        "origin",
        "nonce",
        "pid",
        "parent",
        "inherited",
        "grants",
        "challenge",
        "wait",
        "events",
        "expected",
        "result",
        "report",
        "unwind",
        "owner_thread",
        "launch_end",
        "evaluator",
        "handoff",
        "limits",
        "ns",
    ];
    ensure!(r.as_object().is_some_and(|obj|obj.len()==keys.len() && keys.iter().all(|k|obj.contains_key(*k))),"missing or unexpected startup field");
    let spec = spec(name);
    let [pre, launch, result, _, cleanup] = spec.limits;
    let elapsed = number(&r["ns"])?;
    let end = number(&r["launch_end"])?;
    let origin = number(&r["origin"])?;
    let nonce = number(&r["nonce"])?;
    let p = pid(&r["pid"])?;
    let parent = pid(&r["parent"])?;
    let group = number(&r["inherited"])?;
    ensure!(
        p != parent
            && group > 0
            && group <= i32::MAX as u64
            && p != group
            && nonce != 0
            && origin > 0,
        "launch identity"
    );
    ensure!(
        r["limits"] == json!(spec.limits) && elapsed <= cleanup && end <= launch && end <= elapsed,
        "startup limits"
    );
    ensure!(
        r["case"] == case
            && r["expected"] == spec.result
            && r["result"] == spec.result
            && r["handoff"] == false
            && r["evaluator"] == (name == "before_ready"),
        "outcome"
    );
    let thread = r["owner_thread"].as_str().context("owner thread")?;
    ensure!(
        thread
            .strip_prefix("ThreadId(")
            .and_then(|n| n.strip_suffix(')'))
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|id| id > 0),
        "thread identity"
    );
    let token = number(&r["report"][0])?;
    ensure!(
        token > 0
            && r["report"] == json!([token, token])
            && r["unwind"]
                == if name == "report_unwind" {
                    let payload = number(&r["unwind"][0])?;
                    ensure!(payload > 0 && payload != token, "observer identity");
                    json!([payload, payload, 0])
                } else {
                    Value::Null
                },
        "report correlation"
    );
    let image = &r["image"];
    let inode = &r["inode"];
    ensure!(
        inode
            .as_array()
            .is_some_and(|a| a.len() == 2 && a.iter().all(Value::is_u64))
            && number(&inode[1])? > 0
            && image.as_array().is_some_and(|a| a.len() == 3
                && a.iter().all(Value::is_u64)
                && a.iter().any(|n| n != 0)),
        "image"
    );
    #[cfg(target_os = "linux")]
    ensure!(*image == json!([inode[0], inode[1], 0]), "loaded image");
    #[cfg(target_os = "macos")]
    ensure!(
        image[0] != 0 && (image[1] != 0 || image[2] != 0),
        "Mach-O identity"
    );
    let mut events = BTreeMap::new();
    let mut last = 0;
    let list = r["events"].as_array().context("startup events")?;
    for (i, event) in list.iter().enumerate() {
        let key = event[1].as_str().context("startup event name")?;
        let at = number(&event[2])?;
        ensure!(
            event == &json!([i, key, at])
                && at >= last
                && at <= elapsed
                && events.insert(key, (i, at)).is_none(),
            "duplicate or disordered event {key}"
        );
        last = at;
    }
    for key in &spec.graph.nodes {
        ensure!(events.contains_key(key), "missing {key}");
    }
    ensure!(
        events.len() == spec.graph.nodes.len(),
        "unexpected startup event"
    );
    for (a, b) in spec.graph.edges {
        ensure!(events[a].0 < events[b].0, "expected {a} before {b}");
    }
    let t = |key: &str| events[key].1;
    ensure!(
        t("pending") < pre && end >= t("pending") && end <= t("compared") && t("result") <= result,
        "launch bounds"
    );
    if name == "late_child" {
        ensure!(
            t("controller_join") <= 10 * S && t("completion") < end && t("challenge") <= launch,
            "late return"
        );
    } else if spec.child {
        ensure!(t("challenge") <= 10 * S, "late challenge");
    }
    if name == "report_unwind" {
        ensure!(t("inject") <= 10 * S, "late observer");
    }
    if name == "before_ready" {
        ensure!(t("ready_park") <= 10 * S, "Ready park");
    }
    if events.contains_key("expired") {
        ensure!(t("expired") >= pre && t("expired") <= 10 * S, "expiry");
    }
    let until = origin.checked_add(pre).context("deadline overflow")?;
    let grants = r["grants"].as_array().context("grant evidence")?;
    ensure!(grants.len() == spec.grants.len(), "grant count");
    let mut last_child = t("pending");
    for (i, (&(bytes, eof), row)) in spec.grants.iter().zip(grants).enumerate() {
        let (park, issue, release, read, decision, action) = if i == 0 {
            (
                "park1",
                "issue1",
                "release1",
                "read1",
                "decision1",
                "leader",
            )
        } else {
            ("park2", "issue2", "release2", "read2", "decision2", "exec")
        };
        let start = number(&row["write"][0])?;
        let stop = number(&row["write"][1])?;
        let begin = number(&row["read"][0])?;
        let accepted = bytes == 64;
        let frame = json!([
            nonce,
            p,
            parent,
            if i == 0 { group } else { p },
            until,
            i + 1,
            9,
            0
        ]);
        last_child = begin;
        let effect = if accepted {
            let at = number(&row["action"])?;
            ensure!(at >= begin && at <= t(action), "action bounds");
            last_child = at;
            Some(at)
        } else {
            None
        };
        ensure!(
            row == &json!({"frame":frame,"decoded":accepted.then_some(&frame),"action":effect,
            "write":[start,stop,bytes,accepted],"read":[begin,bytes,accepted,eof]}),
            "grant {} mismatch",
            i + 1
        );
        ensure!(
            t(release) <= begin && begin <= t(read) && t(read) < pre,
            "grant read order"
        );
        if eof {
            ensure!(
                t(park) <= start && start <= stop && stop <= t(issue) && t(decision) < pre,
                "grant write order"
            );
            // The issue event follows the decision. Cancellation must already
            // hold when the controller starts a zero-byte denial.
            if bytes == 0 {
                ensure!(t("cancel") <= start, "denial before cancellation");
            }
            if accepted {
                ensure!(t(action) < pre, "grant action");
            }
        } else {
            ensure!(start == 0 && stop == 0, "withheld grant");
        }
    }
    ensure!(last_child <= end, "return before final child observation");
    let wait = &r["wait"];
    let at = number(&wait["at"])?;
    if spec.child {
        let challenge = number(&r["challenge"][0])?;
        ensure!(
            challenge != 0
                && r["challenge"]
                    == json!([
                        challenge,
                        [
                            challenge, image[0], image[1], image[2], inode[0], inode[1], index, p,
                            parent, p, 1, 556
                        ]
                    ]),
            "challenge identity"
        );
        let (cause, cached, after) = match name {
            "unpublished" => ("Drop", 0, t("panic")),
            "before_ready" => ("Deadline", 2, t("receive") + 30 * S),
            _ => ("Terminate", 1, t("denied")),
        };
        ensure!(
            at >= after && at <= t("disposed") && (name != "before_ready" || at <= t("empty")),
            "Process wait time"
        );
        ensure!(
            matches!(wait["direct"].as_str(), Some("ok" | "ESRCH"))
                && *wait
                    == json!({"owner":"Process","thread":thread,"pid":p,"result":p,"flags":0,"status":9,"at":at,"echild":true,"cause":cause,"cached":cached,"selector":-(p as i64),"group":0,"direct":wait["direct"]}),
            "guarded wait"
        );
    } else {
        ensure!(
            r["challenge"].is_null()
                && at <= end
                && at >= last_child
                && (!events.contains_key("expired") || at >= pre)
                && *wait
                    == json!({"owner":"std","thread":thread,"pid":p,"result":p,"flags":0,"status":256,"at":at,"echild":true}),
            "std wait"
        );
    }
    Ok(())
}
