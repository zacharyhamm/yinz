use super::*;
use yinz_types::internal_ids::PluginId;
#[test]
fn guest_hash_last_query_value_and_header_secrecy() {
    let request = WebRequest {
        id: 1,
        method: yinz_types::web::WebMethod::Get,
        path: "/api/x".into(),
        segments: vec!["api".into(), "x".into()],
        query: vec![("x".into(), "a".into()), ("x".into(), "b".into())],
        headers: vec![
            ("accept".into(), "application/json".into()),
            ("authorization".into(), "secret".into()),
            ("cookie".into(), "secret".into()),
        ],
        body: None,
        auth: yinz_types::web::WebAuth {
            session: "public".into(),
            label: "phone".into(),
        },
        deadline_ms: 100,
    };
    let session = crate::ServerSession::Fixed("test-session".into());
    let guest = guest_request(&request, None, &session);
    assert_eq!(guest["query"]["x"], "b");
    assert_eq!(guest["query_pairs"].as_array().unwrap().len(), 2);
    assert_eq!(guest["headers"].as_object().unwrap().len(), 1);
    assert_eq!(guest["server"]["session"], "test-session");
    assert!(guest["client"].is_null());
    assert_eq!(guest["attached"], false);
    assert!(!guest.to_string().contains("secret"));
    assert_eq!(
        guest_request(&request, Some(ClientId::new(3)), &session)["client"],
        3
    );
}

#[test]
fn unavailable_target_is_throttled_then_actually_unloaded_before_restart() {
    restart(None)
}
use crate::reply_verifier as rv;
use yinz_types::data::CommandType as Cmd;
#[test]
fn reply_verification_web_both_faults() {
    for fault in rv::BOTH {
        restart(Some(fault))
    }
}
// Cleanup runs before the bridge releases the executor. The owner must
// outlive both, including when a load barrier or marker assertion unwinds.
struct Restart {
    bridge: PluginBridge,
    owner: rv::Owner,
}
impl Drop for Restart {
    fn drop(&mut self) {
        self.owner.start(Instant::now());
        self.bridge.cleanup(self.owner.by(5));
    }
}

fn restart(fault: Option<rv::Fault>) {
    use std::{path::PathBuf, sync::Arc, time::Duration};
    use yinz_types::input::layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias};
    let owner = rv::Owner::new();
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let source = data.path().join("fixture.scm");
    std::fs::write(
        &source,
        r#"
(define (load config)
 (define ids (yinz-command "GetPluginIds"))
 (when (= (hash-ref ids "client_id") 1)
   (yinz-post-plugin "restart" (number->string (hash-ref ids "plugin_id")))) #f)"#,
    )
    .unwrap();
    let (tx, events) = yinz_runtime::channels::unbounded();
    let w = owner.witness.clone();
    w.watch(&[Cmd::GetPluginIds]);
    let scope = owner.scope();
    let site = yinz_types::web::SiteHandle::default();
    let host = WebHost::new(Some(site.clone()));
    let bridge = PluginBridge::new(
        yinz_bus::thread_bus::ThreadSenders {
            context: Some(crate::test_env::test_context()),
            to_plugin: Some(yinz_runtime::channels::SenderWithContext::new(tx)),
            ..Default::default()
        }
        .or_sink(),
        data.path().to_owned(),
        Arc::new(yinz_storage::data_access::DataAccess::sqlite(data.path())),
        PathBuf::from("/bin/sh"),
        data.path().to_owned(),
        Default::default(),
        None,
        None,
        None,
        vec![],
        vec![],
        Default::default(),
        Default::default(),
        Default::default(),
        crate::ServerSession::Fixed("restart-test".into()),
    )
    .unwrap();
    drop(scope);
    let mut fixture = Restart { bridge, owner };
    let bridge = &mut fixture.bridge;
    bridge.web = host.clone();
    bridge.add_client(ClientId::new(1)).unwrap();
    let mut requests = WebRequests::new(
        Some(WebPluginParams {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
                location: RunPluginLocation::File(source),
                ..Default::default()
            }),
            site,
            application: Default::default(),
        }),
        &host,
    );
    fn settled(bridge: &mut PluginBridge, id: PluginId) {
        for apply in [true, false] {
            let (send, recv) = std::sync::mpsc::channel();
            assert!(bridge.plugin_executor.execute_for_plugin_tagged(
                id,
                "web fixture barrier",
                false,
                move |_, _, _| {
                    send.send(()).unwrap();
                }
            ));
            recv.recv_timeout(rv::default_timeout()).unwrap();
            if apply {
                let (shutdown, _) = tokio::sync::mpsc::channel(1);
                bridge
                    .apply_cached_events(vec![id], false, shutdown)
                    .unwrap();
            }
        }
    }
    requests.activate(bridge, ClientId::new(1));
    let old = host.target().unwrap();
    settled(bridge, old);
    let previous_generation = host.selected(old).unwrap();
    let instance = bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(old, None)
        .unwrap();
    let old_instance = instance.lock().unwrap().instance_id;
    instance.lock().unwrap().mark_failed();
    drop(instance);
    if let Some(f) = fault {
        w.inject(f, Cmd::GetPluginIds, move |o| {
            o.at("Load") && o.site().plugin != old
        })
    }
    requests.activate(bridge, ClientId::new(1));
    assert_eq!(host.target(), Some(old));
    host.failed(
        old,
        None,
        None,
        yinz_types::web::ApplicationFailure::Initialization,
    );
    requests.activate_at(
        bridge,
        ClientId::new(1),
        Instant::now() + Duration::from_secs(1),
    );
    let new = host.target().unwrap();
    assert_ne!(old, new);
    settled(bridge, new);
    assert_ne!(host.selected(new).unwrap(), previous_generation);
    assert!(bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(old, None)
        .is_none());
    let new_instance = bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(new, None)
        .unwrap()
        .lock()
        .unwrap()
        .instance_id;
    let generation = host.selected(new).unwrap();
    let markers: Vec<_> = events
        .try_iter()
        .filter_map(|(msg, _)| match msg {
            crate::PluginInstruction::PluginReply(
                id,
                c,
                g,
                yinz_types::data::Event::CustomMessage(n, b),
                _,
            ) if n == "restart" => Some((id, c, g, b)),
            _ => None,
        })
        .collect();
    let client = ClientId::new(1);
    assert_eq!(
        markers,
        [
            (old, client, previous_generation, old.get().to_string()),
            (new, client, generation, new.get().to_string())
        ]
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(fixture)));
    let r = w.snapshot();
    r.completed();
    assert_eq!(r.checked.len(), 2);
    for (check, (plugin, instance, g)) in r.checked.iter().zip([
        (old, old_instance, previous_generation),
        (new, new_instance, generation),
    ]) {
        let o = r.verify(check);
        assert!(o.at("Load"));
        assert_eq!(
            (
                o.site().plugin,
                o.site().instance,
                o.site().generation,
                o.site().actor
            ),
            (plugin, instance, Some(g), client)
        );
    }
    if let Some(f) = fault {
        assert_eq!(
            r.fault(f, result.unwrap_err()).site().instance,
            new_instance
        )
    } else {
        result.unwrap();
        r.clean()
    }
}
