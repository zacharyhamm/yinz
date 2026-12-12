//! Faults are one-shot shadows. The effect following the checked guest
//! answer and the owner-side receipt are independent conditions.
use super::{
    script_harness::{load, run_plugin, Harness},
    *,
};
use crate::{
    pinned_executor::tests::create_test_executor,
    reply_verifier::{self as v, Fault, Owner, BOTH},
    response::granted,
    yinz_exports::run_plugin_command,
    PluginId,
};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    thread,
    time::Duration,
};
use yinz_plugin_protocol::TypedReply;
use yinz_types::data::PluginCommand;

const CLIENT: ClientId = ClientId::new(1);
const ID: PluginId = PluginId::new(0);
const LOAD: &str = r#"
(yinz-declare-pane)
(define state "pending")
(define (load config)
 (define ids (yinz-command "GetPluginIds"))
 (when (and (= (hash-ref ids "plugin_id") 0) (= (hash-ref ids "client_id") 1))
   (yinz-command (hash "SetSelectable" #f))
   (set! state "checked-load")))
(define (render rows cols) state)"#;
const WORKER: &str = r#"
(yinz-declare-pane)
(define state "pending")
(define count 0)
(yinz-register-workers (hash
 "probe" (lambda (name payload)
  (define ids (yinz-command "GetPluginIds"))
  (when (and (= (hash-ref ids "plugin_id") 0) (= (hash-ref ids "client_id") 1))
   (yinz-post-plugin "checked" "job")))
 "sibling" (lambda (name payload) (yinz-post-plugin "checked" "sibling"))))
(define (load config)
 (yinz-command (hash "Subscribe" '("CustomMessage")))
 (yinz-post-worker "probe" "run" "")
 (yinz-post-worker "sibling" "run" ""))
(define (update event)
 (when (and (hash? event) (hash-contains? event "CustomMessage"))
   (set! count (+ count 1))
   (when (equal? (cadr (hash-ref event "CustomMessage")) "job") (yinz-command (hash "SetSelectable" #f)))
   (when (= count 2) (set! state "checked-workers"))) #t)
(define (render rows cols) state)"#;

fn fixture(source: &str, jobs: bool) -> (Harness, Watched<Vec<BackgroundJob>>) {
    let directory = tempdir().unwrap();
    let path = directory.path().join("reply.scm");
    std::fs::write(&path, source).unwrap();
    let log = Watched::new(vec![]);
    let server_log = Watched::new(vec![]);
    let work = Watched::new(vec![]);
    let cwd = Some(directory.path().to_owned());
    let (sender, screen, t) = if jobs {
        let (sender, rx, screen, mut t) = owned_jobs(cwd, None);
        t.jobs(&work, log_until_disconnect(&work, rx));
        (sender, screen, t)
    } else {
        let (sender, rx, screen, t) = owned_server(cwd, None);
        t.observe("server", log_until_disconnect(&server_log, rx));
        (sender, screen, t)
    };
    t.observe(
        "screen",
        permissions_and_log_until_disconnect(
            &log,
            screen,
            directory.path().join("permissions.kdl"),
            sender.clone(),
            CLIENT,
            PermissionStatus::Granted,
        ),
    );
    sender.send(PluginInstruction::AddClient(CLIENT)).unwrap();
    (
        Harness {
            sender,
            log,
            server_log,
            directory,
            path,
            teardown: Some(t),
        },
        work,
    )
}
fn failed(h: Harness, f: Fault, drop_only: bool) -> v::Report {
    let w = h.witness();
    let log = h.log.clone();
    let panic = catch_unwind(AssertUnwindSafe(|| {
        if drop_only {
            drop(h)
        } else {
            h.finish();
        }
    }))
    .unwrap_err();
    let r = w.snapshot();
    let o = r.fault(f, panic);
    r.completed();
    assert_eq!(o.site().actor, CLIENT);
    assert!(o.site().generation.is_some());
    assert!(r.has("plugin exit") && r.has("plugin cleanup"));
    r.id("screen");
    r.id("plugin");
    assert_eq!(
        log.lock()
            .iter()
            .filter(|e| matches!(e, ScreenInstruction::SetSelectable(_, false)))
            .count(),
        1
    );
    r
}
fn load_faults(grown: bool, custom: bool, drop_only: bool) {
    for f in BOTH {
        let h = if custom {
            fixture(LOAD, false).0
        } else {
            Harness::new("scm", LOAD, PermissionStatus::Granted)
        };
        let w = h.witness();
        let id = PluginId::new(u32::from(grown));
        w.inject(f, Cmd::GetPluginIds, move |o| {
            o.at("Load") && o.site().plugin == id
        });
        if grown {
            let first = h.directory.path().join("first.scm");
            std::fs::write(
                &first,
                r#"(yinz-declare-pane) (define (render r c) "slot-zero-ready")"#,
            )
            .unwrap();
            load(&h.sender, run_plugin(&first));
            h.rendered("slot-zero-ready");
            std::fs::write(
                &h.path,
                LOAD.replace("\"plugin_id\") 0", "\"plugin_id\") 1"),
            )
            .unwrap();
        }
        h.load();
        h.rendered("checked-load");
        let r = failed(h, f, drop_only);
        let o = r.one(Cmd::GetPluginIds, "Load");
        assert_eq!(o.site().plugin, id);
        assert_eq!(o.thread, r.id(if grown { "slot:1" } else { "slot:0" }));
        if grown {
            assert_ne!(o.thread, r.id("slot:0"))
        }
        r.id("server");
    }
}
#[test]
fn initial_both_faults() {
    load_faults(false, false, false)
}
#[test]
fn grown_both_faults() {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::plugin_bridge::TEST_EXECUTOR_THREADS.with(|v| v.set(self.0))
        }
    }
    let _restore = Restore(crate::plugin_bridge::TEST_EXECUTOR_THREADS.with(|v| v.replace(2)));
    load_faults(true, false, false)
}
#[test]
fn server_both_faults() {
    load_faults(false, true, false)
}
#[test]
fn finish_both_faults() {
    load_faults(false, false, false)
}
#[test]
fn drop_both_faults() {
    load_faults(false, false, true)
}
#[test]
fn worker_both_faults() {
    for f in BOTH {
        let h = Harness::new("scm", WORKER, PermissionStatus::Granted);
        h.witness().inject(f, Cmd::GetPluginIds, |o| {
            o.role == "worker:probe" && o.at("Job")
        });
        h.load();
        h.rendered("checked-workers");
        let r = failed(h, f, false);
        let o = r.one(Cmd::GetPluginIds, "Job");
        assert_eq!(o.thread, r.id("worker:probe"));
        assert_ne!(o.site().generation, o.site().parent);
    }
}
#[test]
fn proxy_both_faults() {
    for f in BOTH {
        let (tx, rx) = channels::unbounded();
        let tx = SenderWithContext::new(tx);
        let h = Harness::with_event_sender("scm", WORKER, None, Some(tx.clone()));
        let seen = Watched::new(vec![]);
        let messages = seen.clone();
        let life = h.owned().owner.life.clone();
        let sender = h.sender.clone();
        h.owned().proxy(
            &tx,
            thread::spawn(move || loop {
                let (msg, _) = rx.recv_timeout(FAKE_SCREEN_RECV_TIMEOUT).unwrap();
                if matches!(msg, PluginInstruction::Exit) {
                    life.mark("proxy exit");
                    break;
                }
                if let PluginInstruction::PluginReply(p, c, g, Event::CustomMessage(n, b), _) = &msg
                    && n == "checked"
                    && b == "job"
                {
                    messages.lock().push((*p, *c, *g))
                }
                let _ = sender.send(msg);
            }),
        );
        h.witness().inject(f, Cmd::GetPluginIds, |o| o.at("Job"));
        h.load();
        h.rendered("checked-workers");
        let r = failed(h, f, false);
        let o = r.one(Cmd::GetPluginIds, "Job");
        r.id("proxy");
        assert!(r.has("proxy exit"));
        assert_eq!(*seen.lock(), [(ID, CLIENT, o.site().parent.unwrap())]);
    }
}
#[test]
fn jobs_both_faults() {
    for f in BOTH {
        let (h, jobs) = fixture(
            r#"
(yinz-declare-pane)
(define state "pending")
(define (load cfg)
 (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
  (when (json-null? (yinz-command (hash "RunCommand" (list '("/usr/bin/true") (hash) "." (hash "probe" "owned") json-null json-null))))
    (yinz-command (hash "SetSelectable" #f)) (set! state "checked-command")))))
(define (render rows cols) state)"#,
            true,
        );
        h.witness()
            .inject(f, Cmd::RunCommand, |o| o.at("Permission"));
        h.load();
        h.rendered("checked-command");
        let r = failed(h, f, false);
        let o = r.one(Cmd::RunCommand, "Permission");
        assert!(r.has("terminal jobs Exit"));
        r.id("jobs");
        let log = jobs.lock();
        let work: Vec<_> = log
            .iter()
            .filter_map(|j| match j {
                BackgroundJob::RunCommand(p, c, exe, args, _, _, context, _, _, g) => Some((
                    *p,
                    *c,
                    exe.as_str(),
                    args.len(),
                    context.get("probe").map(String::as_str),
                    *g,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            work,
            [(
                ID,
                CLIENT,
                "/usr/bin/true",
                0,
                Some("owned"),
                o.site().generation
            )]
        );
        assert!(matches!(log.last(), Some(BackgroundJob::Exit)));
    }
}
#[test]
fn accepted_permission_both_faults() {
    for f in BOTH {
        let h = Harness::with_permission_reply(
            "scm",
            r#"
(yinz-declare-pane)
(define state "pending")
(define (load cfg)
 (when (json-null? (yinz-command (hash "RequestPluginPermissions" '("ReadFiles"))))
   (yinz-command (hash "SetSelectable" #f)) (set! state "checked-request")))
(define (render r c) state)"#,
            None,
        );
        h.witness()
            .inject(f, Cmd::RequestPluginPermissions, |o| o.at("Accepted"));
        h.load();
        h.rendered("checked-request");
        assert_eq!(h.permission_requests(1), [vec![PermissionType::ReadFiles]]);
        let r = failed(h, f, false);
        let head = r.one(Cmd::RequestPluginPermissions, "Head");
        let accepted = r.one(Cmd::RequestPluginPermissions, "Accepted");
        assert_eq!(head.request, accepted.request);
        assert_eq!(head.site(), accepted.site());
        assert_eq!(head.thread, accepted.thread);
        assert_eq!(r.first.as_ref().unwrap().origin, *accepted);
    }
}
#[test]
fn fs_read_both_faults() {
    for f in BOTH {
        let h = Harness::new(
            "scm",
            r#"
(yinz-declare-pane)
(define state "pending")
(define (load cfg)
 (yinz-then (yinz-wait-for-permissions '("ReadFiles")) (lambda (_)
 (define raw (yinz-command (hash "FsRead" (hash "path" "/host/raw" "max_bytes" json-null "offset" json-null))))
 (when (and (bytevector? raw) (equal? (bytes->list raw) '(255 0 128)))
 (yinz-command (hash "SetSelectable" #f)) (set! state "checked-bytes")))))
(define (render r c) state)"#,
            PermissionStatus::Granted,
        );
        std::fs::write(h.directory.path().join("raw"), [255, 0, 128]).unwrap();
        h.witness().inject(f, Cmd::FsRead, |o| o.at("Permission"));
        h.load();
        h.rendered("checked-bytes");
        let r = failed(h, f, false);
        r.one(Cmd::FsRead, "Permission");
    }
}

#[test]
fn granted_only_excludes_denials_and_errors() {
    use yinz_types::plugin_data::{DataRows, DataValue};
    let owner = Owner::new();
    let w = owner.witness.clone();
    w.watch(&[
        Cmd::GetPluginIds,
        Cmd::FsRead,
        Cmd::DataFetch,
        Cmd::RenameTabWithId,
        Cmd::GetSessionEnvironmentVariables,
    ]);
    let pool = {
        let _s = owner.scope();
        create_test_executor(1)
    };
    pool.register_plugin(ID);
    let accepted = pool.execute_for_plugin_tagged(ID, "exclusions", false, |_, _, _| {
        let mut env = crate::test_env::test_env();
        let dir = tempdir().unwrap();
        env.plugin_cwd = dir.path().to_owned();
        v::register(&env);
        let read = PluginCommand::FsRead {
            path: "/host/missing".into(),
            offset: None,
            max_bytes: None,
        };
        let before = run_plugin_command(&mut env, PluginCommand::GetPluginIds).unwrap();
        let denied = run_plugin_command(&mut env, read.clone()).unwrap_err();
        assert_eq!(denied.to_string(), "yinz answered with nothing");
        let rename = PluginCommand::RenameTabWithId(
            yinz_types::internal_ids::TabId::new(1), "denied".into(),
        );
        assert!(run_plugin_command(&mut env, rename).unwrap().expect_json().is_null());
        let vars = run_plugin_command(&mut env, PluginCommand::GetSessionEnvironmentVariables);
        assert_eq!(vars.unwrap().expect_json(), serde_json::json!({}));
        env.set_permissions([PermissionType::ReadFiles].into());
        let err = run_plugin_command(&mut env, read).unwrap_err();
        assert!(err.is::<crate::response::GuestError>() && err.to_string().contains("missing"), "{err:#}");
        let rows = DataRows {
            columns: vec!["blob".into()],
            rows: vec![vec![DataValue::Blob(vec![0; 67_108_865])]],
            truncated: false,
            next_cursor: None,
        };
        let err = granted(&Cmd::DataFetch, TypedReply::DataFetch(rows)).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "encoding DataFetch success reply: binary slot RowBlob: binary payload exceeds 67108864 decoded bytes"
        );
        assert_eq!(before, run_plugin_command(&mut env, PluginCommand::GetPluginIds).unwrap());
    });
    assert!(accepted);
    drop(pool);
    owner.finish();
    let r = w.snapshot();
    r.clean();
    assert_eq!(r.checked.len(), 2);
    for c in &r.checked {
        assert_eq!(r.verify(c).command, Cmd::GetPluginIds)
    }
}

#[test]
fn finish_waits_for_last_producer() {
    let h = Harness::new("scm", LOAD, PermissionStatus::Granted);
    h.load();
    h.rendered("checked-load");
    let w = h.witness();
    let t = h.owned();
    let producer = t.owner.producer();
    let life = t.owner.life.clone();
    let (signal, rx) = channels::bounded(1);
    t.owner.on_drain(signal);
    t.observe(
        "last",
        thread::spawn(move || {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            life.mark("last released");
            drop(producer);
        }),
    );
    h.finish();
    let r = w.snapshot();
    r.clean();
    r.id("last");
    assert!(r.has("last released") && r.has("draining"));
    assert_eq!(r.joined(r.id("last")), Some(true));
}
struct Marker(&'static str, Arc<()>);
fn marker(tag: &'static str) -> (Box<Marker>, usize, Arc<()>) {
    let nonce = Arc::new(());
    let p = Box::new(Marker(tag, nonce.clone()));
    let addr = (&*p as *const Marker) as usize;
    (p, addr, nonce)
}
fn resumed(p: Box<dyn std::any::Any + Send>, addr: usize, tag: &str, nonce: &Arc<()>) {
    let p = p.downcast::<Marker>().unwrap();
    assert_eq!((&*p as *const Marker) as usize, addr);
    assert_eq!(p.0, tag);
    assert!(Arc::ptr_eq(&p.1, nonce))
}
#[test]
fn named_worker_join_panic_after_mismatch() {
    let mut h = Harness::new("scm", WORKER, PermissionStatus::Granted);
    let w = h.witness();
    w.inject(Fault::Model, Cmd::GetPluginIds, |o| {
        o.at("Job") && o.role == "worker:probe"
    });
    h.load();
    h.rendered("checked-workers");
    let r = h.teardown.as_mut().unwrap().owner.wait(|r| {
        r.first.is_some()
            && r.events
                .iter()
                .filter(|e| matches!(e, v::Event::Mark(_, "idle")))
                .count()
                >= 2
    });
    let id = r.id("worker:probe");
    assert!(r.marked(id, "idle"));
    assert_eq!(r.one(Cmd::GetPluginIds, "Job").thread, id);
    let (p, addr, n) = marker("worker");
    w.panic_worker("probe", p);
    let panic = catch_unwind(AssertUnwindSafe(|| h.finish())).unwrap_err();
    let end = w.snapshot();
    assert_eq!(end.first, r.first);
    assert!(end.disconnected && end.has("plugin cleanup"));
    assert!(end.marked(id, "worker returned"));
    assert_eq!(end.joined(id), Some(false));
    for name in ["worker:sibling", "plugin", "slot:0", "screen", "server"] {
        assert_eq!(end.joined(end.id(name)), Some(true))
    }
    assert_eq!(end.errors.len(), 1);
    assert_eq!(end.finished, Some(thread::current().id()));
    resumed(panic, addr, "worker", &n)
}

struct Tail(Option<v::Gate>);
impl Drop for Tail {
    fn drop(&mut self) {
        if let Some(gate) = self.0.take() {
            gate.wait()
        }
    }
}
thread_local! {
    static TAIL: std::cell::RefCell<Tail> = const { std::cell::RefCell::new(Tail(None)) };
}

#[test]
fn pinned_executor_join_panic_after_mismatch() {
    for (panic_job, held) in [(true, false), (true, true), (false, true)] {
        let mut owner = Owner::new();
        let w = owner.witness.clone();
        let pool = {
            let _scope = owner.scope();
            create_test_executor(2)
        };
        let other = PluginId::new(1);
        assert_eq!(pool.register_plugin(ID), 0);
        assert_eq!(pool.register_plugin(other), 1);
        let actor = ClientId::for_attachment(
            3,
            yinz_types::render_negotiation::AttachmentGeneration([9; 16]),
        );
        w.inject(Fault::Model, Cmd::GetPluginIds, |o| o.at("probe"));
        let life = owner.life.clone();
        assert!(
            pool.execute_for_plugin_tagged(ID, "probe", false, move |_, _, _| {
                let mut env = crate::test_env::test_env();
                env.plugin_id = ID;
                env.client_id = actor;
                v::register(&env);
                let _call = v::callback("probe");
                let ids = run_plugin_command(&mut env, PluginCommand::GetPluginIds)
                    .unwrap()
                    .expect_json();
                assert_eq!(ids["client_id"], 3);
                life.mark("success");
            })
        );
        let prior = owner.wait(|r| r.first.is_some() && r.has("success"));
        let id = prior.id("slot:0");
        let sibling = prior.id("slot:1");
        let o = prior.one(Cmd::GetPluginIds, "probe");
        assert_eq!(o.thread, id);
        assert_eq!(o.site().actor, actor);
        let life = owner.life.clone();
        assert!(
            pool.execute_for_plugin_tagged(other, "healthy", false, move |_, _, _| life
                .mark("healthy"))
        );
        owner.wait(|r| r.marked(sibling, "healthy"));
        let (p, addr, n) = marker("executor");
        let gate = held.then(|| owner.hold(id, Some(sibling)));
        let life = owner.life.clone();
        assert!(
            pool.execute_for_plugin_tagged(ID, "tail", false, move |_, _, _| {
                if let Some(g) = gate {
                    TAIL.with_borrow_mut(|s| s.0 = Some(g));
                    life.mark("armed")
                }
                if panic_job {
                    std::panic::resume_unwind(p)
                }
            })
        );
        if panic_job {
            owner.wait(|r| {
                r.marked(id, "departed")
                    && r.marked(id, "receiver dropped")
                    && (!held || r.marked(id, "held"))
            });
        } else {
            owner.wait(|r| r.marked(id, "armed"));
        }
        owner.mark("pool drop");
        drop(pool);
        let panic = catch_unwind(AssertUnwindSafe(|| owner.finish())).unwrap_err();
        let end = w.snapshot();
        assert_eq!(end.first, prior.first);
        assert!(end.disconnected);
        assert_eq!(end.finished, Some(thread::current().id()));
        for (target, ok) in [(id, !panic_job), (sibling, true)] {
            assert_eq!(end.joined(target), Some(ok));
            assert!(end.marked(target, "receiver dropped"));
            assert!(end.marked(target, "departed"));
            assert_eq!(end.marked(target, "shutdown"), ok);
            assert_eq!(
                end.events
                    .iter()
                    .filter(
                        |e| matches!(e,v::Event::Send(t,"shutdown",sent) if *t==target && *sent==ok)
                    )
                    .count(),
                1
            );
        }
        assert_eq!(
            end.errors.len(),
            usize::from(held) + 2 * usize::from(panic_job),
            "{end:?}"
        );
        if held {
            end.held(id);
            // Replay the legal sweep where the ready join beats its queued
            // release message, retaining the real event timestamps.
            let mut reordered = end.clone();
            let release = reordered
                .events
                .iter()
                .position(|e| matches!(e, v::Event::Released(t, _) if *t == id))
                .unwrap();
            let event = reordered.events.remove(release);
            reordered.events.push(event);
            reordered.held(id)
        } else {
            assert!(!end.events.iter().any(|e| matches!(e, v::Event::Expired(_))))
        }
        if panic_job {
            resumed(panic, addr, "executor", &n)
        } else {
            end.fault(Fault::Model, panic);
        }
    }
}

#[test]
fn full_server_kill_session_timeout_after_mismatch() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("full.scm");
    std::fs::write(&path, LOAD).unwrap();
    let (sender, rx, screen, mut t) = owned_server(Some(directory.path().into()), None);
    let log = Watched::new(vec![]);
    t.observe("screen", log_until_disconnect(&log, screen));
    let server_log = Watched::new(vec![]);
    let received = server_log.clone();
    let (paused, ack) = channels::bounded(1);
    let (release, resume) = channels::bounded(1);
    let server = t.server();
    let reader = t.owner.life.clone();
    t.release = Some(release);
    t.server_limit = Duration::from_millis(100);
    t.observe(
        "server",
        thread::spawn(move || {
            while let Ok((msg, _)) = rx.recv_timeout(Duration::from_secs(15)) {
                if matches!(&msg,ServerInstruction::UnblockCliPipeInput(s) if s=="pause") {
                    paused.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(3)).unwrap();
                    reader.mark("reader released");
                } else {
                    received.lock().push(msg)
                }
            }
        }),
    );
    sender.send(PluginInstruction::AddClient(CLIENT)).unwrap();
    let mut h = Harness {
        sender,
        log,
        server_log: server_log.clone(),
        directory,
        path,
        teardown: Some(t),
    };
    let w = h.witness();
    w.inject(Fault::Model, Cmd::GetPluginIds, |o| o.at("Load"));
    h.load();
    h.rendered("checked-load");
    let before = h
        .teardown
        .as_mut()
        .unwrap()
        .owner
        .wait(|r| r.first.is_some() && !r.checked.is_empty());
    let msg = |s: String| {
        (
            ServerInstruction::UnblockCliPipeInput(s),
            yinz_runtime::errors::get_current_ctx(),
        )
    };
    server
        .send_timeout(msg("pause".into()), v::remaining(Duration::from_secs(2)))
        .unwrap();
    ack.recv_timeout(v::remaining(Duration::from_secs(2)))
        .unwrap();
    for i in 0..50 {
        server.try_send(msg(i.to_string())).unwrap()
    }
    assert!(server.try_send(msg("full".into())).unwrap_err().is_full());
    drop(server);
    let panic = catch_unwind(AssertUnwindSafe(|| h.finish())).unwrap_err();
    let r = w.snapshot();
    r.fault(Fault::Model, panic);
    assert_eq!(r.first, before.first);
    assert_eq!(r.errors, ["KillSession timeout"]);
    let timeout = r
        .events
        .iter()
        .position(|e| matches!(e, v::Event::Send(_, "server", false)))
        .unwrap();
    let exit = r
        .events
        .iter()
        .position(|e| matches!(e, v::Event::Send(_, "plugin", true)))
        .unwrap();
    let release = r
        .events
        .iter()
        .position(|e| matches!(e, v::Event::Mark(_, "reader released")))
        .unwrap();
    assert!(timeout < release && timeout < exit);
    assert!(r.disconnected && r.has("plugin exit") && r.has("plugin cleanup"));
    for role in ["plugin", "slot:0", "screen", "server"] {
        assert_eq!(r.joined(r.id(role)), Some(true))
    }
    let log = server_log.lock();
    assert!(!log
        .iter()
        .any(|m| matches!(m, ServerInstruction::KillSession)));
    assert_eq!(
        log.iter()
            .filter_map(|m| match m {
                ServerInstruction::UnblockCliPipeInput(s) => s.parse::<usize>().ok(),
                _ => None,
            })
            .collect::<Vec<_>>(),
        (0..50).collect::<Vec<_>>()
    );
}
