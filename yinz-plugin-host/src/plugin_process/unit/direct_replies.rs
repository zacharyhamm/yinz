//! Direct callers must finish their work before the verifier reports a fault.
//! Assert the real return values and channel effects outside the finish catch.
use super::*;
use crate::reply_verifier::{self as v, Fault, Key, Report, Site, BOTH};
use crate::ClientId;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use yinz_types::data::CommandType::*;
use yinz_types::render_negotiation::AttachmentGeneration;

const CALLER: ClientId = ClientId::for_attachment(4, AttachmentGeneration([4; 16]));

fn owner() -> v::Direct {
    v::direct().expect("fresh direct owner")
}

type Call<'a> = (CommandType, ClientId, &'a [&'a str], Option<&'a Key>);

fn check_calls(report: &Report, site: &Site, failed: usize, calls: &[Call<'_>]) {
    assert_eq!(report.checked.len(), calls.len(), "{report:?}");
    assert_eq!(
        report.first.as_ref().expect("pending mismatch").origin,
        report.checked[failed].origin
    );
    let mut previous = None;
    for (check, &(command, actor, stack, key)) in report.checked.iter().zip(calls) {
        let origin = &check.origin;
        assert_eq!(origin.command, command);
        assert_eq!(
            origin.site(),
            &Site {
                actor,
                ..site.clone()
            }
        );
        assert_eq!(origin.callbacks, stack);
        assert_eq!(origin.request.as_ref(), key);
        assert!(previous.is_none_or(|seq| seq < origin.sequence));
        previous = Some(origin.sequence);
    }
}

fn ids(env: &mut PluginEnv) -> Value {
    let ids = run_plugin_command(env, PluginCommand::GetPluginIds)
        .unwrap()
        .expect_json();
    assert_eq!(ids["plugin_id"], json!(env.plugin_id));
    assert_eq!(ids["client_id"], env.client_id.get());
    ids
}

#[test]
fn rust_reply_both_faults() {
    for fault in BOTH {
        let direct = owner();
        let mut env = test_env();
        let site = Site::new(&env);
        let original = ids(&mut env);
        direct.witness().inject(fault, GetPluginIds, |_| true);
        let reply = run_plugin_command(&mut env, PluginCommand::GetPluginIds).unwrap();
        assert_eq!(reply, DecodedResponse::Json(original));
        assert_eq!(Site::new(&env), site);
        let report = direct.finish_fault(&[fault]);
        check_calls(&report, &site, 0, &[(GetPluginIds, site.actor, &[], None)]);
    }
}

#[test]
fn envelope_restores_attachment_both_faults() {
    for fault in BOTH {
        let direct = owner();
        let mut env = test_env();
        env.client_id = actor();
        let acting_ids = ids(&mut env);
        env.client_id = CALLER;
        let caller_ids = ids(&mut env);
        let site = Site::new(&env);
        direct.witness().inject(fault, GetPluginIds, |_| true);
        // The shared callback helper issues the attachment and dispatches its UUID.
        let reply = callback(&mut env, json!("GetPluginIds")).unwrap();
        assert_eq!(env.client_id, CALLER);
        assert_eq!(reply, acting_ids);
        assert_eq!(ids(&mut env), caller_ids);
        let report = direct.finish_fault(&[fault]);
        check_calls(
            &report,
            &site,
            0,
            &[
                (GetPluginIds, actor(), &[], None),
                (GetPluginIds, CALLER, &[], None),
            ],
        );
    }
}

#[test]
fn nested_first_failure_and_unwind() {
    let direct = owner();
    let w = direct.witness();
    let mut env = test_env();
    let site = Site::new(&env);
    let original = ids(&mut env);
    w.inject(Fault::Model, GetPluginIds, |_| true);
    let first = {
        let _outer = v::callback("outer");
        assert_eq!(ids(&mut env), original);
        let pending = w.snapshot();
        pending.injected(&[Fault::Model]);
        let first = pending.first.unwrap();
        {
            let _inner = v::callback("inner");
            let nested = v::direct();
            assert!(nested.is_none());
            w.inject(Fault::Wire, GetYinzVersion, |_| true);
            assert_eq!(
                run_plugin_command(&mut env, PluginCommand::GetYinzVersion)
                    .unwrap()
                    .expect_json(),
                yinz_runtime::consts::VERSION
            );
            let inner = w.snapshot();
            inner.injected(&BOTH);
            assert_eq!(inner.first.as_ref(), Some(&first));
        }
        assert_eq!(ids(&mut env), original);
        first
    };
    let report = direct.finish_fault(&BOTH);
    assert_eq!(report.first, Some(first));
    check_calls(
        &report,
        &site,
        0,
        &[
            (GetPluginIds, site.actor, &["outer"], None),
            (GetYinzVersion, site.actor, &["outer", "inner"], None),
            (GetPluginIds, site.actor, &["outer"], None),
        ],
    );
    // Unwind through both scopes with an unrelated, identifiable allocation.
    #[derive(Debug)]
    struct Sentinel(u32);
    let sentinel = Box::new(Sentinel(588));
    let address = std::ptr::from_ref(&*sentinel);
    let mut saved = None;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let direct = owner();
        let w = direct.witness();
        let _outer = v::callback("unwind");
        let _nested = v::direct();
        w.inject(Fault::Wire, GetPluginIds, |_| true);
        assert_eq!(ids(&mut env), original);
        saved = Some((w.clone(), w.snapshot().first.unwrap()));
        resume_unwind(sentinel)
    }))
    .unwrap_err();
    let caught = panic
        .downcast::<Sentinel>()
        .unwrap_or_else(|p| resume_unwind(p));
    assert_eq!(std::ptr::from_ref(&*caught), address);
    assert_eq!(caught.0, 588);
    let (w, first) = saved.unwrap();
    let report = w.snapshot();
    report.direct_completed();
    report.injected(&[Fault::Wire]);
    assert_eq!(first.stage, v::Stage::Decode);
    assert_eq!(report.first, Some(first));
    check_calls(
        &report,
        &site,
        0,
        &[(GetPluginIds, site.actor, &["unwind"], None)],
    );
    let fresh = owner();
    let w = fresh.witness();
    w.watch(&[GetPluginIds]);
    assert_eq!(ids(&mut env), original);
    drop(fresh);
    let clean = w.snapshot();
    clean.direct_completed();
    assert!(clean.first.is_none());
    assert_eq!(clean.checked.len(), 1);
    assert!(clean.checked[0].origin.callbacks.is_empty());
}

// All sends in these parent-only calls are synchronous. Consume the entire
// channel at each boundary so a later poll cannot satisfy an earlier assertion.
struct Bus {
    site: Site,
    generation: u64,
    rx: channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
}

impl Bus {
    fn plugin(source: &str) -> (PluginProcess, Self) {
        let mut env = env();
        env.client_id = CALLER;
        let (tx, rx) = channels::unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let plugin =
            PluginProcess::new(source, Path::new("test.scm"), env, Arc::default()).unwrap();
        let site = Site::new(plugin.env());
        let generation = plugin.generation();
        assert_eq!(site.generation, Some(generation));
        assert_eq!(site.parent, Some(generation));
        let bus = Self {
            site,
            generation,
            rx,
        };
        bus.empty();
        (plugin, bus)
    }

    fn next(&self) -> PluginInstruction {
        self.rx.try_recv().expect("missing plugin instruction").0
    }

    fn restored(&self, env: &PluginEnv) {
        assert_eq!(env.client_id, CALLER);
        assert_eq!(env.plugin_id, self.site.plugin);
        assert_eq!(env.instance_id, self.site.instance);
        assert_eq!(env.generation, Some(self.generation));
        assert_eq!(
            env.workers.as_ref().unwrap().parent_generation,
            self.generation
        );
    }

    fn empty(&self) {
        if let Ok((extra, _)) = self.rx.try_recv() {
            panic!("unexpected plugin instruction: {extra:?}");
        }
    }

    fn tick(&self, actor: ClientId) {
        let instruction = self.next();
        let PluginInstruction::PluginTick(id, client, generation) = instruction else {
            panic!("expected tick: {instruction:?}");
        };
        assert_eq!(
            (id, client, generation),
            (self.site.plugin, actor, self.generation)
        );
    }

    fn request(&self, actor: ClientId, expected: &[PermissionType]) -> Vec<PermissionType> {
        let instruction = self.next();
        let PluginInstruction::RequestPermissions {
            plugin_id,
            instance_id,
            client_id,
            permissions,
        } = instruction
        else {
            panic!("expected permission request: {instruction:?}");
        };
        assert_eq!(
            (plugin_id, instance_id, client_id),
            (self.site.plugin, self.site.instance, actor)
        );
        assert_eq!(permissions, expected);
        permissions
    }

    fn subscribed(&self, actor: ClientId, event: EventType) {
        let instruction = self.next();
        let PluginInstruction::PluginSubscribedToEvents(id, client, events, None, instance, ..) =
            instruction
        else {
            panic!("expected subscription: {instruction:?}");
        };
        assert_eq!(
            (id, instance, client),
            (self.site.plugin, self.site.instance, actor)
        );
        assert_eq!(events, HashSet::from([event]));
    }

    fn reply(&self, actor: ClientId, name: &str, payload: &str) {
        let instruction = self.next();
        let PluginInstruction::PluginReply(id, client, generation, event, token) = instruction
        else {
            panic!("expected plugin reply: {instruction:?}");
        };
        assert_eq!(
            (id, client, generation),
            (self.site.plugin, actor, self.generation)
        );
        assert_eq!(event, Event::CustomMessage(name.into(), payload.into()));
        assert_eq!(token.claim(), Some((actor, event)));
    }

    fn loaded(source: &str) -> (PluginProcess, Self) {
        let (mut plugin, bus) = Self::plugin(source);
        plugin.load(&BTreeMap::new(), false).unwrap();
        bus.tick(CALLER);
        assert!(!plugin.tick().unwrap());
        bus.empty();
        (plugin, bus)
    }
}

#[test]
fn load_initial_tick_both_faults() {
    for fault in BOTH {
        let direct = owner();
        let (mut plugin, bus) = Bus::plugin(
            r#"
            (yinz-declare-pane)
            (define frame "not loaded")
            (define (load config)
              (define ids (yinz-command "GetPluginIds"))
              (when (json-null? (yinz-command (hash "RequestPluginPermissions" '("PluginData"))))
                (set! frame (string-append "waiting/"
                  (number->string (hash-ref ids "plugin_id")) "/"
                  (number->string (hash-ref ids "client_id"))))))
            (define (render rows columns) frame)
        "#,
        );
        let config = BTreeMap::new();
        assert!(plugin.pane_declared(&config).unwrap());
        let w = direct.witness();
        w.watch(&[RequestPluginPermissions]);
        w.inject(fault, GetPluginIds, |o| o.at("Load"));
        plugin.load(&config, true).unwrap();
        bus.restored(plugin.env());
        assert!(permission_answer_pending(plugin.env()));
        bus.request(CALLER, &[PermissionType::PluginData]);
        bus.tick(CALLER);
        bus.empty();
        let pending = w.snapshot().first.unwrap();
        assert!(plugin.tick().unwrap());
        assert!(!plugin.tick().unwrap());
        assert_eq!(plugin.render(2, 40).unwrap(), b"waiting/1/4");
        assert!(permission_answer_pending(plugin.env()));
        bus.restored(plugin.env());
        bus.empty();
        drop(plugin);
        let report = direct.finish_fault(&[fault]);
        assert_eq!(report.first, Some(pending));
        let key = Key {
            generation: bus.generation,
            actor: CALLER,
            id: String::new(),
        };
        check_calls(
            &report,
            &bus.site,
            0,
            &[
                (GetPluginIds, CALLER, &["Load"], None),
                (
                    RequestPluginPermissions,
                    CALLER,
                    &["Load", "Head"],
                    Some(&key),
                ),
                (
                    RequestPluginPermissions,
                    CALLER,
                    &["Load", "Accepted"],
                    Some(&key),
                ),
            ],
        );
    }
}

#[test]
fn cli_repl_both_faults() {
    const STREAM: &str = "direct-repl";
    for fault in BOTH {
        let direct = owner();
        let mut env = repl_env();
        env.client_id = CALLER;
        let (tx, rx) = channels::unbounded();
        env.senders.to_server = Some(SenderWithContext::new(tx));
        let mut plugin = PluginProcess::new(
            "",
            &yinz_steel_builtins::asset_dir().join("repl.scm"),
            env,
            Arc::default(),
        )
        .unwrap();
        let site = Site::new(plugin.env());
        assert_eq!(site.generation, Some(plugin.generation()));
        assert_eq!(site.parent, site.generation);
        assert!(plugin
            .env()
            .input_pipes_to_unblock
            .lock()
            .unwrap()
            .is_empty());
        let w = direct.witness();
        w.watch(&[CliPipeOutput, UnblockCliPipeInput]);
        w.inject(fault, GetPluginIds, |_| true);
        let expression = r#"(let ((ids (yinz-command "GetPluginIds")))
            (if (and (= (hash-ref ids "plugin_id") 1) (= (hash-ref ids "client_id") 4))
                (begin (display "direct-ok") 73591) 0))"#;
        assert!(!plugin
            .pipe(&PipeMessage::new(
                PipeSource::Cli(STREAM.into()),
                "__yinz_repl_eval",
                &Some(expression.into()),
                &None,
                true,
            ))
            .unwrap());
        assert_eq!(Site::new(plugin.env()), site);
        let yinz_bus::ServerInstruction::CliPipeOutput(stream, output) = rx.try_recv().unwrap().0
        else {
            panic!("missing CLI output");
        };
        assert_eq!(stream, STREAM);
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            json!({"values":["73591"],"output":"direct-ok"})
        );
        assert!(rx.try_recv().is_err());
        assert_eq!(
            *plugin.env().input_pipes_to_unblock.lock().unwrap(),
            HashSet::from([STREAM.to_owned()])
        );
        drop(plugin);
        let report = direct.finish_fault(&[fault]);
        let stack = &["Pipe", "Repl(direct-repl)"];
        check_calls(
            &report,
            &site,
            0,
            &[
                (GetPluginIds, CALLER, stack, None),
                (CliPipeOutput, CALLER, stack, None),
                (UnblockCliPipeInput, CALLER, stack, None),
            ],
        );
    }
}

const A: ClientId = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
const B: ClientId = ClientId::for_attachment(3, AttachmentGeneration([3; 16]));
const CUSTOM: &str = "Update(CustomMessage)";
const RESULT: &str = "Update(PermissionRequestResult)";
const PERMISSIONS: &str = r#"
    (define a #f)
    (define b #f)
    (define a-count 0)
    (define b-count 0)
    (define (post name count)
      (define ids (yinz-command "GetPluginIds"))
      (yinz-post-plugin name (string-append
        (number->string (hash-ref ids "plugin_id")) "/"
        (number->string (hash-ref ids "client_id")) "/" (number->string count))))
    (define (update event)
      (cond
        ((hash-contains? event "PermissionRequestResult") (post "observer" 0))
        ((equal? (car (hash-ref event "CustomMessage")) "A")
         (set! a (yinz-wait-for-permissions '("ReadFiles")))
         (yinz-then a (lambda (value)
           (unless (json-null? value) (error "wrong grant"))
           (set! a-count (+ a-count 1))
           (post "A" a-count)
           (yinz-request-render))))
        ((equal? (car (hash-ref event "CustomMessage")) "B")
         (set! b (yinz-wait-for-permissions '("PluginData")))
         (yinz-then b (lambda (_)
           (set! b-count (+ b-count 1))
           (post "B" b-count)))
         (unless (and (yinz-pending? a) (yinz-pending? b)) (error "early completion")))
        (else
         (unless (and (not (yinz-pending? a)) (yinz-pending? b) (= b-count 0))
           (error "wrong completion"))
         (post "follow-up" a-count)))
      #f)
"#;

fn message(name: &str) -> Event {
    Event::CustomMessage(name.into(), String::new())
}

fn queue_requests(plugin: &mut PluginProcess, bus: &Bus, w: &v::Witness) -> (Key, Key) {
    assert!(plugin.worker_names().unwrap().is_empty());
    w.watch(&[RequestPluginPermissions, GetPluginIds, PostMessageToPlugin]);
    plugin.env_mut().client_id = A;
    assert!(!plugin.update(&message("A")).unwrap());
    bus.subscribed(A, EventType::PermissionRequestResult);
    let first = bus.request(A, &[PermissionType::ReadFiles]);
    bus.empty();
    plugin.env_mut().client_id = B;
    assert!(!plugin.update(&message("B")).unwrap());
    bus.subscribed(B, EventType::PermissionRequestResult);
    bus.empty();
    assert!(permission_answer_pending(plugin.env()));

    let setup = w.snapshot();
    assert!(setup.first.is_none());
    let keys: Vec<_> = setup
        .checked
        .iter()
        .filter(|check| check.origin.at("Accepted"))
        .map(|check| check.origin.request.clone().unwrap())
        .collect();
    let [a, b] = keys.try_into().expect("two accepted requests");
    assert!(!a.id.is_empty() && !b.id.is_empty());
    assert_ne!(a.id, b.id);
    assert_eq!((a.actor, a.generation), (A, bus.generation));
    assert_eq!((b.actor, b.generation), (B, bus.generation));

    // Record the host answer separately from its public notification. Leave
    // both dispatch of B and delivery of A to the entry point under test.
    plugin
        .env_mut()
        .set_permissions(first.iter().copied().collect());
    let env = plugin.env();
    env.workers.as_ref().unwrap().permission_answer(
        &env.senders,
        env.plugin_id,
        env.owner_client_id,
        &first,
        PermissionStatus::Granted,
    );
    bus.tick(env.owner_client_id);
    bus.empty();
    plugin.env_mut().client_id = CALLER;
    (a, b)
}

fn queued_head(fault: Fault, entry: &'static str) {
    let direct = owner();
    let w = direct.witness();
    let (mut plugin, bus) = Bus::loaded(PERMISSIONS);
    let (a, b) = queue_requests(&mut plugin, &bus, &w);
    let target = b.clone();
    w.inject(fault, RequestPluginPermissions, move |o| {
        o.callbacks == [entry, "Head"] && o.request.as_ref() == Some(&target)
    });

    let granted = Event::PermissionRequestResult(PermissionStatus::Granted);
    let changed = match entry {
        "Tick" => plugin.tick().unwrap(),
        RESULT => plugin.update(&granted).unwrap(),
        _ => unreachable!(),
    };
    bus.restored(plugin.env());
    assert!(changed, "only A's continuation requests a render");
    // Completing A also wakes its map owner. Check every effect before any
    // further call can drain a missed private completion.
    bus.tick(plugin.env().owner_client_id);
    let grants = bus.request(B, &[PermissionType::ReadFiles, PermissionType::PluginData]);
    if entry == RESULT {
        bus.reply(CALLER, "observer", "1/4/0");
    }
    bus.reply(A, "A", "1/2/1");
    bus.empty();
    let pending = w.snapshot().first.unwrap();

    assert!(!plugin.update(&granted).unwrap());
    bus.restored(plugin.env());
    bus.reply(CALLER, "observer", "1/4/0");
    bus.empty();
    assert!(!plugin.tick().unwrap());
    bus.empty();
    assert!(!plugin.update(&message("probe")).unwrap());
    bus.restored(plugin.env());
    bus.reply(CALLER, "follow-up", "1/4/1");
    bus.empty();
    assert_eq!(
        plugin
            .env()
            .workers
            .as_ref()
            .unwrap()
            .permissions
            .lock()
            .unwrap()
            .requested(),
        Some(grants)
    );
    assert_eq!(w.snapshot().first.as_ref(), Some(&pending));
    drop(plugin);
    bus.empty();

    let report = direct.finish_fault(&[fault]);
    assert_eq!(report.first, Some(pending));
    let enqueued: Vec<_> = report
        .events
        .iter()
        .filter_map(|event| match event {
            v::Event::Enqueue(key, permissions) => Some((key, permissions.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(enqueued, [(&a, "[ReadFiles]"), (&b, "[PluginData]")]);
    let head = [entry, "Head"];
    let mut calls: Vec<Call<'_>> = vec![
        (RequestPluginPermissions, A, &[CUSTOM, "Head"], Some(&a)),
        (RequestPluginPermissions, A, &[CUSTOM, "Accepted"], Some(&a)),
        (RequestPluginPermissions, B, &[CUSTOM, "Accepted"], Some(&b)),
        (RequestPluginPermissions, B, &head, Some(&b)),
    ];
    let observer: [Call<'_>; 2] = [
        (GetPluginIds, CALLER, &[RESULT], None),
        (PostMessageToPlugin, CALLER, &[RESULT], None),
    ];
    if entry == RESULT {
        calls.extend(observer);
    }
    let permission = [entry, "Permission"];
    calls.push((GetPluginIds, A, &permission, Some(&a)));
    calls.push((PostMessageToPlugin, A, &permission, Some(&a)));
    calls.extend(observer);
    calls.push((GetPluginIds, CALLER, &[CUSTOM], None));
    calls.push((PostMessageToPlugin, CALLER, &[CUSTOM], None));
    check_calls(&report, &bus.site, 3, &calls);
}

#[test]
fn tick_queued_head_both_faults() {
    for fault in BOTH {
        queued_head(fault, "Tick");
    }
}

#[test]
fn update_queued_head_both_faults() {
    for fault in BOTH {
        queued_head(fault, RESULT);
    }
}

enum Retirement {
    Wrapped,
    Explicit,
    DropFirst,
}

fn retire(fault: Fault, how: Retirement) {
    let direct = owner();
    let (mut plugin, bus) = Bus::loaded(
        r#"
        (define (unload)
          (define ids (yinz-command "GetPluginIds"))
          (when (and (= (hash-ref ids "plugin_id") 1) (= (hash-ref ids "client_id") 4))
            (yinz-command (hash "Subscribe" '("CustomMessage")))))
    "#,
    );
    let subscriptions = plugin.env().subscriptions.clone();
    let senders = plugin.env().senders.clone();
    assert!(subscriptions.lock().unwrap().is_empty());
    assert!(!plugin.env().unavailable.load(Ordering::Acquire));
    assert!(RUNTIMES.with_borrow(|r| r.contains_key(&bus.generation)));
    let w = direct.witness();
    w.watch(&[Subscribe]);
    w.inject(fault, GetPluginIds, |o| o.at("Unload"));

    let (wrapper, bare) = match how {
        Retirement::Wrapped => {
            let mut running = RunningPlugin::new(plugin, 10, 80);
            assert_eq!(running.generation(), Some(bus.generation));
            running.dispose();
            assert_eq!(running.generation(), None);
            assert!(running.env().unavailable.load(Ordering::Acquire));
            bus.restored(running.env());
            (Some(running), None)
        },
        Retirement::Explicit => {
            plugin.dispose_with_cleanup(true);
            assert!(plugin.is_disposed());
            bus.restored(plugin.env());
            (None, Some(plugin))
        },
        Retirement::DropFirst => {
            drop(plugin);
            (None, None)
        },
    };
    assert_eq!(
        *subscriptions.lock().unwrap(),
        HashSet::from([EventType::CustomMessage])
    );
    bus.subscribed(CALLER, EventType::CustomMessage);
    if wrapper.is_some() {
        let instruction = bus.next();
        let PluginInstruction::ReleasePluginInstancePipes(id, instance) = instruction else {
            panic!("expected pipe release: {instruction:?}");
        };
        assert_eq!((id, instance), (bus.site.plugin, bus.site.instance));
    }
    bus.empty();
    assert!(RUNTIMES.with_borrow(|r| !r.contains_key(&bus.generation)));
    // A retired mailbox routes the old generation as a plain event, never
    // as a claimable reply or an event swallowed by the cleanup receiver.
    senders
        .send_plugin_event(
            bus.site.plugin,
            CALLER,
            Some(bus.generation),
            message("late"),
        )
        .unwrap();
    let instruction = bus.next();
    let PluginInstruction::PluginEvent(id, client, generation, event) = instruction else {
        panic!("expected retired generation event: {instruction:?}");
    };
    assert_eq!(
        (id, client, generation, event),
        (bus.site.plugin, CALLER, bus.generation, message("late"))
    );
    bus.empty();

    // Keep the wrapper alive across the catch. Its Drop must not be able
    // to supply a release missing from the first dispose.
    let report = direct.finish_fault(&[fault]);
    check_calls(
        &report,
        &bus.site,
        0,
        &[
            (GetPluginIds, CALLER, &["Unload"], None),
            (Subscribe, CALLER, &["Unload"], None),
        ],
    );
    if let Some(mut running) = wrapper {
        running.dispose();
        bus.empty();
        drop(running);
        bus.empty();
    }
    if let Some(mut plugin) = bare {
        plugin.dispose_with_cleanup(true);
        bus.empty();
        drop(plugin);
        bus.empty();
    }
}

#[test]
fn wrapped_dispose_both_faults() {
    for fault in BOTH {
        retire(fault, Retirement::Wrapped);
    }
}

#[test]
fn bare_dispose_both_faults() {
    for fault in BOTH {
        retire(fault, Retirement::Explicit);
    }
}

#[test]
fn bare_drop_first_both_faults() {
    for fault in BOTH {
        retire(fault, Retirement::DropFirst);
    }
}
