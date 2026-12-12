use crate::{
    lifecycle::{actor, load},
    testing::{parent, Harness},
    types::{
        data::{FileToOpen, PaneId},
        internal_ids::TerminalId,
    },
    v1::{Operation, Port, Value},
    *,
};

struct Last {
    via: &'static str,
    panic: bool,
}
impl Plugin for Last {
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        if self.via == "ok" {
            assert_eq!(h.raw_json(json!("first")).unwrap(), json!(4))
        }
        if self.via == "err" {
            assert!(matches!(h.raw_json(json!("first")),Err(Error::Host(s)) if s=="denied"))
        }
        assert!(matches!(h.get_plugin_ids(), Err(Error::GrantExhausted)));
        assert!(matches!(
            h.raw_json(json!("second")),
            Err(Error::GrantExhausted)
        ));
        h.output().write_all(b"kept").unwrap();
        h.log("final");
        assert!(!self.panic, "after refusal");
        true
    }
}
#[test]
fn sdk_last_grant_terminal() {
    for via in ["direct", "ok", "err"] {
        for panic in [true, false] {
            let mut t = Harness::start(Last { via, panic }, parent()).unwrap();
            t.driver.wire.ceiling = 5;
            t.call(Some(actor(1)), load(false)).unwrap();
            if via == "direct" {
                t.call(Some(actor(1)), Operation::Tick).unwrap();
            } else {
                t.expect_raw(
                    json!("first"),
                    if via == "ok" {
                        Ok(json!(4))
                    } else {
                        Err("denied".into())
                    },
                );
            }
            let f = t.update(actor(1), Event::InputReceived).unwrap();
            assert_eq!(f.exchange_id, 5);
            assert_eq!(f.output, Port::Text("kept".into()));
            assert_eq!(f.diagnostics, Port::Text("final\n".into()));
            assert_eq!((f.loaded, f.render_requested), (!panic, !panic));
            if panic {
                assert!(f.value.unwrap_err().contains("after refusal"));
                t.verify_script().unwrap();
            } else {
                assert_eq!(f.value, Ok(Value::Unit));
                t.verify().unwrap();
            }
            assert_eq!(t.commands().len(), usize::from(via != "direct"));
            assert!(!t.driver.step().unwrap());
            assert!(t.update(actor(1), Event::InputReceived).is_err());
            assert_eq!(
                t.terminals().iter().filter(|f| f.exchange_id == 5).count(),
                1
            );
        }
    }
}

struct Bytes;
impl Plugin for Bytes {
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        let Event::PaneOutput {
            pane_id: 10, data, ..
        } = event
        else {
            panic!("expected pane output")
        };
        assert_eq!(data, [0, 128, 255]);
        assert_eq!(
            h.command(PluginCommand::Write(data)).unwrap(),
            TypedReply::Unit(())
        );
        assert_eq!(h.fs_read("/a", None, None).unwrap(), [0, 128, 255]);
        assert_eq!(h.fs_read("/a", None, None).unwrap(), [0, 128, 255]);
        assert!(h.fs_read("/a", None, None).unwrap().is_empty());
        assert_eq!(
            h.command(PluginCommand::GetDisconnectTargets).unwrap(),
            TypedReply::Clients(vec![])
        );
        let marker = json!({"$yinz-bytes":"not base64"});
        assert_eq!(h.call_raw(PluginCommand::GetPluginIds).unwrap(), marker);
        assert_eq!(h.raw_json(marker.clone()).unwrap(), marker);
        true
    }
}
#[test]
fn sdk_bytes_and_opaque_markers() {
    let mut t = Harness::start(Bytes, parent()).unwrap();
    let marker = json!({"$yinz-bytes":"AID/"});
    let read = json!({"FsRead":{"path":"/a","max_bytes":null,"offset":null}});
    let opaque = json!({"$yinz-bytes":"not base64"});
    for (c, r) in [
        (json!({"Write":marker}), Json::Null),
        (read.clone(), marker.clone()),
        (read.clone(), json!([0, 128, 255])),
        (read, json!([])),
        (json!("GetDisconnectTargets"), json!([])),
        (json!("GetPluginIds"), opaque.clone()),
        (opaque.clone(), opaque),
    ] {
        t.expect_raw(c, Ok(r));
    }
    let event = Event::PaneOutput {
        pane_id: 10,
        data: vec![0, 128, 255],
        context: Default::default(),
    };
    assert_eq!(
        protocol::encode_event(&event).unwrap()["PaneOutput"]["data"],
        marker
    );
    assert_eq!(t.update(actor(0), event).unwrap().value, Ok(Value::Unit));
    t.verify().unwrap();
    assert!(matches!(&t.commands()[0].decoded,Some(PluginCommand::Write(b)) if b==&[0,128,255]));
    for (i, c) in t.commands().iter().enumerate() {
        assert_eq!(c.call.exchange_id, i as u64 + 3);
        assert_eq!(c.call.actor, Some(Some(actor(0))));
        assert_eq!(c.call.permission_id, None);
        assert_eq!(c.generation, 1);
    }
}

fn pid() -> PluginCommand {
    PluginCommand::GetPanePid {
        pane_id: PaneId::Terminal(TerminalId::new(7)),
    }
}
fn restart() -> PluginCommand {
    PluginCommand::RestartAgentPane {
        pane_id: PaneId::Terminal(TerminalId::new(7)),
        prompt: None,
        session: types::agent::control::AgentRestartSession::Resume,
        context: Default::default(),
    }
}
struct Replies;
impl Plugin for Replies {
    fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
        for diagnostic in ["missing permission", "pending permission"] {
            assert!(matches!(h.get_plugin_ids(),Err(Error::Host(s)) if s==diagnostic));
        }
        assert!(matches!(h.get_plugin_ids(), Err(Error::Reply(_))));
        assert_eq!(h.get_plugin_ids().unwrap().max_session_name_bytes, None);
        assert_eq!(h.command(pid()).unwrap(), TypedReply::Signed(-1));
        assert!(matches!(
            h.call(pid(), |_| None::<()>),
            Err(Error::Reply(_))
        ));
        assert_eq!(
            h.command(PluginCommand::OpenTerminal(FileToOpen::new("/")))
                .unwrap(),
            TypedReply::Launch(protocol::LaunchReply::NullableTerminal(None))
        );
        assert!(matches!(h.command(restart()), Err(Error::Reply(_))));
        assert!(matches!(
            h.command(restart()),
            Ok(TypedReply::Launch(
                protocol::LaunchReply::RestartAgentPane {
                    session_id: None,
                    ..
                }
            ))
        ));
        assert!(matches!(h.raw_json(json!(null)),Err(Error::Host(s)) if s=="raw error"));
        false
    }
}
#[test]
fn sdk_typed_raw_and_host_errors() {
    let mut t = Harness::start(Replies, parent()).unwrap();
    for diagnostic in ["missing permission", "pending permission"] {
        t.expect_raw(json!("GetPluginIds"), Err(diagnostic.into()));
    }
    t.expect_raw(json!("GetPluginIds"), Ok(json!(false)));
    t.expect_raw(json!("GetPluginIds"),Ok(json!({"plugin_id":10,"yinz_pid":20,"initial_cwd":"/home","client_id":3,"hostname":"local","host_id":"host7"})));
    for _ in 0..2 {
        t.expect(pid(), TypedReply::Signed(-1)).unwrap()
    }
    t.expect_raw(
        protocol::encode_command(PluginCommand::OpenTerminal(FileToOpen::new("/"))).unwrap(),
        Ok(Json::Null),
    );
    let mut reply = json!({"pane_id":{"Terminal":7},"command":["agent"]});
    t.expect_raw(
        protocol::encode_command(restart()).unwrap(),
        Ok(reply.clone()),
    );
    reply["session_id"] = Json::Null;
    t.expect_raw(protocol::encode_command(restart()).unwrap(), Ok(reply));
    t.expect_raw(Json::Null, Err("raw error".into()));
    let client = Actor {
        id: u32::MAX,
        generation: None,
    };
    let f = t.update(client.clone(), Event::InputReceived).unwrap();
    assert_eq!(f.value, Ok(Value::Unit));
    assert_eq!(f.exchange_id, 13);
    assert!(t
        .commands()
        .iter()
        .all(|r| r.call.actor == Some(Some(client.clone()))));
    t.verify().unwrap();
}
