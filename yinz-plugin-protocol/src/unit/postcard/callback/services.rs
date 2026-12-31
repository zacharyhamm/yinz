use super::*;
use yinz_types::{
    agent::provider::AgentProvider,
    internal_ids::{DataRevision, DataRowId},
    plugin_data::{AttrDef, DataValue, EntityDef, FetchRequest, Mutation, Pred, SortDir},
};

// Independent v1 examples in frozen tag order. Compare the SDK's typed
// result and its raw view, including the compact representation of blobs.
pub(super) fn pairs() -> Vec<(Value, Value)> {
    let provider = AgentProvider {
        kind: "agent".into(),
        executable: "/bin/a".into(),
        aliases: vec!["alias".into()],
        input: Some(Default::default()),
        ..Default::default()
    };
    let project = json!({"id":"git","priority":-1,"plugin_id":7,"generation":987});
    let context = json!({"yinz.sdk.request":"token","k":"v"});
    let agent = json!({"kind":"agent","source":"Registered","state":"Busy","run_id":"run","session_id":"s"});
    let config = json!({"root":"/repo","source":"test","error":null,"config":{"default_branch":"topic",
        "sections":{"x":{"name":"x","arguments":[1],"properties":{"literal":{"$yinz-bytes":"!"}},"children":[]}}}});
    let meta = json!({"is_dir":false,"is_file":true,"is_symlink":false,"len":99});
    let def = EntityDef::new("test", 2)
        .attr(AttrDef::blob("a").default(vec![255u8]))
        .attr(AttrDef::blob("b").default(Vec::<u8>::new()));
    let filter = Pred::Not(Box::new(Pred::And(vec![
        Pred::Or(vec![Pred::eq("a", vec![255u8]), Pred::gt("rev", 3)]),
        Pred::In(
            "b".into(),
            vec![DataValue::Blob(vec![]), DataValue::Blob(vec![128, 1])],
        ),
    ])));
    let request = FetchRequest::entity("test")
        .in_namespace("shared:test")
        .filter(filter.clone())
        .search("needle")
        .select(["a", "rev"])
        .sort_by("rev", SortDir::Desc)
        .limit(10)
        .offset(1)
        .after_id(DataRowId::new(18));
    let rev = DataRevision::new(9);
    let mutations = vec![
        Mutation::put("test")
            .uid("id")
            .set("a", vec![255u8])
            .expect_rev(rev)
            .build(),
        Mutation::update("test", filter.clone())
            .set("b", Vec::<u8>::new())
            .expect_rev(rev)
            .build(),
        Mutation::delete("test", filter.clone()),
        Mutation::AssertRows {
            entity: "test".into(),
            filter,
            rows: vec![(DataRowId::new(7), rev)],
        },
    ];
    let rows = json!({"columns":["a","b","c"],"rows":[[{"Blob":[255,0]},{"Blob":[]},{"Real":-1.25}],
        [{"Bool":true},"Null",{"Int":-8}]],"truncated":true,"next_cursor":19});
    let pane = json!({"Terminal":9});
    let options =
        json!({"kind":"file","roots":["/a"],"extensions":["rs"],"timeoutMs":42,"hidden":true});
    let mut pairs = vec![
        (
            json!("GetHttpSections"),
            json!([{"id":"x","label":"X","module":"x.js","registration":"r"}]),
        ),
        (json!("WatchFilesystem"), Value::Null),
        (json!("GetAgentProviders"), json!([provider])),
        (json!("GetProjectProviders"), json!([project])),
        (json!({"SetTimeout":0.125}), Value::Null),
        (json!({"ExecCmd":["echo","hello"]}), Value::Null),
        (
            json!({"HttpAgentCard":{"id":"x","section":"a","key":"k","label":[{"prefix":"a","field":"b"}],"badge":true,
            "link":null,"timeline":{"run_link":true,"event_field":"m","action":{"id":"id","label":"label","assistant_reply":true}}}}),
            Value::Null,
        ),
        (
            json!({"RunCommand":[["cmd","arg"],{"A":"B"},"/cwd",context,4096,true]}),
            Value::Null,
        ),
        (
            json!({"WebRequest":["url","Post",{"a":"b"},[255,128,0],context,"stream","proxy"]}),
            Value::Null,
        ),
        (json!({"CancelWebRequest":"stream"}), Value::Null),
        (json!({"ScanHostFolder":"/host"}), Value::Null),
        (json!({"ChangeHostFolder":"/next"}), Value::Null),
        (
            json!({"Pick":"Request"}),
            json!({"options":options,"cwd":"/repo"}),
        ),
        (json!({"SetTabProjects":{"9":"proj"}}), Value::Null),
        (
            json!({"SetProjectContext":[["proj"],[[pane,"proj"]],{"proj":"root"}]}),
            Value::Null,
        ),
        (json!({"RegisterAgentProvider":provider}), json!([provider])),
        (json!({"RegisterProjectProvider":project}), json!([project])),
        (
            json!({"ValidateProjectMatch":{"$yinz-bytes":"opaque"}}),
            json!({"provider_identity":"id","display_name":"name","root":"/","branch":"dev"}),
        ),
        (
            json!({"PublishProjectLocations":[{"host":"remote","path":"/repo"}]}),
            Value::Null,
        ),
        (
            json!({"HttpRespond":{"request_id":8,"response":"{}"}}),
            Value::Null,
        ),
        (
            json!({"HttpAssets":{"prefix":"a","directory":"b"}}),
            Value::Null,
        ),
        (
            json!({"HttpPublish":{"path":"/x","content_type":"text","body":"hi"}}),
            Value::Null,
        ),
        (
            json!({"HttpSection":{"id":"a","label":"A","module":"a.js","directory":"d"}}),
            Value::Null,
        ),
        (
            json!({"FsRead":{"path":"a","max_bytes":4,"offset":6}}),
            json!([0, 255, 128]),
        ),
        (
            json!({"FsList":{"path":"d"}}),
            json!([{"path":"a","metadata":meta},{"path":"b","metadata":null}]),
        ),
        (
            json!({"FsMetadata":{"path":"a","follow_symlinks":true}}),
            meta,
        ),
        (
            json!({"FsWrite":{"path":"a","contents":[255,0],"append":true,"create_dirs":false}}),
            json!(true),
        ),
        (
            json!({"FsRemove":{"path":"a","recursive":true}}),
            json!(false),
        ),
        (json!({"FsCreateDir":{"path":"d","all":true}}), json!(true)),
        (json!({"FsRename":{"from":"a","to":"b"}}), json!(true)),
        (
            json!({"GetPaneGitProbe":{"pane_id":pane,"cwd":"/repo","refresh_token":"token"}}),
            json!({"host":"remote","cwd":"/repo","exit_code":0,"metadata":[255,0],"config":[]}),
        ),
        (
            json!({"AgentControl":{"id":"rq","request":"{\"remote_host\":\"h\"}"}}),
            Value::Null,
        ),
        (json!({"AgentView":{"id":"rq","request":"{}"}}), Value::Null),
        (
            json!({"RestartAgentPane":{"pane_id":pane,"prompt":"go","session":"resume","context":context}}),
            json!({"pane_id":pane,"session_id":"s","command":["agent","go"]}),
        ),
        (
            json!({"SetPaneAgent":{"pane_id":pane,"agent":agent}}),
            Value::Null,
        ),
        (
            json!({"SetPaneAgentActivity":{"pane_id":pane,"expected":agent,"state":"Idle"}}),
            Value::Null,
        ),
        (
            json!({"SetPaneAgentRun":{"pane_id":pane,"run_id":"run"}}),
            Value::Null,
        ),
        (
            json!({"ResolveProject":{"directory":"/repo"}}),
            json!({"identity":"id","name":"name","root":"/repo"}),
        ),
        (
            json!({"ProjectConfigRead":{"directory":"/repo"}}),
            config.clone(),
        ),
        (
            json!({"ProjectConfigWrite":{"directory":"/repo","source":"test","expected":"old"}}),
            config,
        ),
        (
            json!({"SpawnAgent":{"spec":{"kind":"agent","bubblewrap":true,"args":["a"],"env":{"K":"v"},"resume":"s"},
            "source_directory":"/repo","cwd":"/cwd","name":"a","context":context,"start_suppressed":true}}),
            json!({"pane_id":pane,"branch":null,"cwd":"/cwd"}),
        ),
        (
            json!({"DataDefineEntity":{"namespace":null,"def":def,"allow_destructive":false}}),
            json!({"namespace":"ns","entity":"test","version":2,"created":true,"attrs_added":["a"],"indexes_created":[],"full_text_rebuilt":false}),
        ),
        (
            json!({"DataApply":{"namespace":"shared:test","mutations":mutations}}),
            json!({"rows_written":2,"rows_deleted":1,"ids":[7],"per_mutation":[1,1,1,0]}),
        ),
        (json!({"DataFetch":{"request":request}}), rows.clone()),
        (json!({"DataCount":{"request":request}}), json!(u64::MAX)),
        (
            json!({"DataWatch":{"request":request,"mode":"Rows"}}),
            json!({"watch_id":42,"rows":rows}),
        ),
        (json!({"DataUnwatch":{"watch_id":42}}), json!(true)),
        (
            json!({"DataCatalog":{"namespace":null}}),
            json!([{"namespace":"ns","owner_plugin":"file:owner","def":def}]),
        ),
    ];
    assert_eq!(pairs.len(), 48);
    for picker in [
        json!({"Start":{"request_id":"id","options":options}}),
        json!({"Cancel":{"request_id":"id","timeout":false}}),
        json!({"Attach":{"pane_id":{"Plugin":9}}}),
        json!({"Complete":{"result":{"Ok":"/a"}}}),
    ] {
        pairs.push((json!({"Pick":picker}), Value::Null));
    }
    pairs
}

#[test]
fn every_service_pair_matches_v1_in_both_sdk_views() -> Result<()> {
    let session = session(false);
    let cases = pairs();
    for codec in [
        Codec::Json,
        peer(|_, r| r <= 1),
        peer(|_, r| r <= 2),
        peer(|_, r| r <= 3),
        peer(|id, r| !matches!(id, 2 | 3) || r <= 4),
        peer(|_, _| true),
    ] {
        let native = matches!(&codec, Codec::Postcard(n) if n.at_least(2, 4));
        let latest = matches!(&codec, Codec::Postcard(n) if n.has(2, 5));
        for (index, (input, output)) in cases.iter().enumerate() {
            let command =
                crate::decode_command(input.clone()).with_context(|| format!("case {index}"))?;
            let kind = CommandType::from(&command);
            let answer = || crate::decode_typed_reply(&kind, output.clone());
            let canonical = crate::encode_host_reply(&kind, answer()?)?;
            let tag = if index >= 48 { 12 } else { index as u8 };
            for raw in [false, true] {
                let call = callback_request(&command, raw)?;
                crate::encode::REJECT_PROJECTION.set(native);
                let result = codec.prepare_callback(&session, call, v::MAX_FRAME);
                crate::encode::REJECT_PROJECTION.set(false);
                let (sent, frame) = result.with_context(|| kind.to_string())?;
                if native {
                    let tags: &[u8] = match kind {
                        CommandType::RegisterAgentProvider if latest => &[1],
                        _ if latest => &[0, 1, tag],
                        _ => &[1, tag],
                    };
                    assert!(frame[BODY + 4..].starts_with(tags), "{kind}");
                    assert!(matches!(sent.command,ExpectedReply::Service(k) if k==kind));
                }
                let Response::HostCall(call) = codec.decode_response(&frame[4..])? else {
                    panic!()
                };
                assert_eq!(
                    codec.pending(&session, call.command).decode()?,
                    command,
                    "{kind}"
                );
                let reply = codec.encode_success(3, 4, Granted::new(kind, answer()?)?)?;
                if native {
                    let tags: &[u8] = match kind {
                        CommandType::RegisterAgentProvider if latest => &[1],
                        CommandType::GetAgentProviders if latest => &[2],
                        _ if latest => &[0, 1, tag],
                        _ => &[1, tag],
                    };
                    assert!(reply[BODY + 2..].starts_with(tags), "{kind}");
                }
                let response = codec
                    .decode_answer(&reply[4..], &sent.command)?
                    .reply
                    .unwrap();
                if raw {
                    assert_eq!(response.raw()?, canonical, "{kind}");
                } else {
                    assert_eq!(response.typed(kind)?, answer()?, "{kind}");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn deferred_services_require_matching_replies_and_the_callers_delivery_path() -> Result<()> {
    let worker = session(true);
    let parent = session(false);
    let latest = peer(|_, _| true);
    let cases = pairs();
    for revision in [1, 2, 3, 4, 5] {
        let limited = peer(|id, r| id != 20 && (!matches!(id, 2 | 3) || r == revision));
        for (input, _) in &cases {
            let command = crate::decode_command(input.clone())?;
            if !matches!(
                command,
                PluginCommand::RunCommand(..)
                    | PluginCommand::WebRequest(..)
                    | PluginCommand::SetTimeout(_)
                    | PluginCommand::Pick(_)
                    | PluginCommand::DataWatch { .. }
                    | PluginCommand::AgentControl { .. }
                    | PluginCommand::AgentView { .. }
                    | PluginCommand::ScanHostFolder(_)
                    | PluginCommand::WatchFilesystem
                    | PluginCommand::ChangeHostFolder(_)
                    | PluginCommand::SpawnAgent { .. }
                    | PluginCommand::RestartAgentPane { .. }
            ) {
                continue;
            }
            for raw in [false, true] {
                let call = || callback_request(&command, raw);
                assert!(limited
                    .prepare_callback(&worker, call()?, v::MAX_FRAME)
                    .is_err());
                // A hostile runner can still send the parent's bytes. Admission
                // must independently consult the host's actual session role.
                let (_, frame) = limited.prepare_callback(&parent, call()?, v::MAX_FRAME)?;
                let Response::HostCall(call) = limited.decode_response(&frame[4..])? else {
                    panic!()
                };
                assert!(limited.pending(&worker, call.command).decode().is_err());
            }
        }
    }
    let command = PluginCommand::CancelWebRequest("stream".into());
    let mixed = peer(|id, r| id != 3 || r == 3);
    for raw in [false, true] {
        assert!(mixed
            .prepare_callback(&parent, callback_request(&command, raw)?, v::MAX_FRAME)
            .is_err());
    }
    let (expected, frame) = latest.prepare_callback(&parent, request(command), v::MAX_FRAME)?;
    assert!(mixed.decode_response(&frame[4..]).is_err());
    let wrong = Granted::new(CommandType::WebRequest, TypedReply::Unit(()))?;
    let frame = latest.encode_success(3, 4, wrong)?;
    assert!(latest
        .decode_answer(&frame[4..], &expected.command)
        .is_err());
    Ok(())
}

#[test]
fn completion_ids_must_fit_the_receiving_roles_event_revision() -> Result<()> {
    let codec = peer(|id, rev| id != 20 || rev == 2);
    let parent = session(false);
    let worker = session(true);
    for command in [
        PluginCommand::WebRequest(
            "url".into(),
            yinz_types::data::HttpVerb::Get,
            Default::default(),
            vec![],
            Default::default(),
            Some("x".repeat(MAX_JSON)),
            None,
        ),
        // The inner JSON fits, but quoting it inside CustomMessage does not.
        PluginCommand::AgentView {
            id: "\0".repeat(MAX_JSON / 6 - 100),
            request: "{}".into(),
        },
    ] {
        for raw in [false, true] {
            let call = || callback_request(&command, raw);
            assert!(codec
                .prepare_callback(&worker, call()?, v::MAX_FRAME)
                .is_err());
            let (_, frame) = codec.prepare_callback(&parent, call()?, v::MAX_FRAME)?;
            let Response::HostCall(call) = codec.decode_response(&frame[4..])? else {
                panic!()
            };
            assert!(codec.pending(&worker, call.command).decode().is_err());
        }
    }
    Ok(())
}

#[test]
fn agent_failure_budget_includes_the_envelope_and_receiving_role() -> Result<()> {
    for (worker, completion) in [
        (false, AgentCompletion::Control),
        (true, AgentCompletion::View),
    ] {
        let codec = peer(|id, rev| id != if worker { 20 } else { 6 } || rev == 2);
        let limited = session(worker);
        let native = session(!worker);
        // Revision 2 charges the entire tagged body, including both levels of quoting.
        let event = crate::encode_event(&completion.failure("")?)?;
        let overhead = serde_json::to_vec(&event["CustomMessage"])?.len();
        for extra in [0, 1] {
            let id = "x".repeat(MAX_JSON - overhead + extra);
            let command = if worker {
                PluginCommand::AgentView {
                    id,
                    request: r#"{"op":"prompts"}"#.into(),
                }
            } else {
                PluginCommand::AgentControl {
                    id,
                    request: r#"{"Usage":{"provider":"cursor"}}"#.into(),
                }
            };
            for raw in [false, true] {
                let call = || callback_request(&command, raw);
                assert_eq!(
                    codec
                        .prepare_callback(&limited, call()?, v::MAX_FRAME)
                        .is_ok(),
                    extra == 0
                );
                // Bypass the SDK check with the native role's revision 4 request.
                let (_, frame) = codec.prepare_callback(&native, call()?, v::MAX_FRAME)?;
                let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
                    panic!()
                };
                assert_eq!(
                    codec.pending(&limited, call.command).decode().is_ok(),
                    extra == 0
                );
            }
        }
    }
    Ok(())
}

#[test]
fn malformed_service_counts_nonfinite_values_and_legacy_bypass_are_rejected() -> Result<()> {
    use yinz_types::units::FractionalSeconds;
    let session = session(false);
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    let prepare = |cmd| {
        codec
            .prepare_callback(&session, request(cmd), v::MAX_FRAME)
            .map(|(_, f)| f)
    };
    let legacy = n.callback(
        3,
        None,
        None,
        &Model::Legacy(()),
        r#"{"CancelWebRequest":"id"}"#,
    )?;
    let Response::HostCall(c) = codec.decode_response(&legacy[4..])? else {
        panic!()
    };
    assert!(codec.pending(&session, c.command).decode().is_err());
    assert!(codec.decode_runner(&legacy[4..]).is_err());

    let mut short = prepare(PluginCommand::ExecCmd(vec!["a".into()]))?;
    assert!(short.ends_with(&[1, 1, b'a']));
    short[BODY + 6] = 127;
    assert!(codec.decode_response(&short[4..]).is_err());
    let timeout = |n| PluginCommand::SetTimeout(FractionalSeconds::new(n));
    let mut frame = prepare(timeout(0.0))?;
    frame.pop();
    let mut buf = [0; 10];
    frame.extend_from_slice(::postcard::to_slice(&f64::NAN.to_bits(), &mut buf)?);
    assert!(codec.decode_response(&frame[4..]).is_err());
    assert!(prepare(timeout(f64::INFINITY)).is_err());
    let fetch = |filter| PluginCommand::DataFetch {
        request: FetchRequest::entity("x").filter(filter),
    };
    assert!(prepare(fetch(Pred::eq("a", f64::NAN))).is_err());
    let mut filter = Pred::eq("a", 1);
    for _ in 0..yinz_types::plugin_data::MAX_PRED_DEPTH {
        filter = Pred::Not(Box::new(filter));
    }
    assert!(prepare(fetch(filter)).is_err());
    let rows = yinz_types::plugin_data::DataRows {
        rows: vec![vec![DataValue::Real(f64::NEG_INFINITY)]],
        ..Default::default()
    };
    let grant = Granted::new(CommandType::DataFetch, TypedReply::DataFetch(rows))?;
    assert!(codec.encode_success(3, 4, grant).is_err());
    Ok(())
}

#[test]
fn unsafe_launch_fields_and_unrepresentable_paths_never_become_local_defaults() -> Result<()> {
    let session = session(false);
    for codec in [Codec::Json, peer(|_, r| r <= 3), peer(|_, _| true)] {
        for value in [
            json!({"SpawnAgent":{"spec":{"kind":"a"},"target":{"Ssh":{"host":"far"}}}}),
            json!({"RestartAgentPane":{"pane_id":{"Terminal":1},"session":"fresh","remote_host":"far"}}),
        ] {
            let call = v::HostCall {
                command: Request::Raw(value),
                ..request(PluginCommand::GetAgentProviders)
            };
            assert!(codec
                .prepare_callback(&session, call, v::MAX_FRAME)
                .is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let invalid = std::ffi::OsString::from_vec(vec![255]);
            let mut spawn =
                crate::decode_command(json!({"SpawnAgent":{"spec":{"bubblewrap":true}}}))?;
            let PluginCommand::SpawnAgent { cwd, .. } = &mut spawn else {
                panic!()
            };
            *cwd = Some(invalid.into());
            assert!(codec
                .prepare_callback(&session, request(spawn), v::MAX_FRAME)
                .is_err());
        }
    }
    Ok(())
}

#[test]
fn service_binary_budget_is_per_command_field_and_git_buffer_but_shared_across_rows() -> Result<()>
{
    use yinz_types::{compact_bytes::MAX_BYTES, data::PaneGitProbe, plugin_data::DataRows};
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    let command = PluginCommand::DataApply {
        namespace: None,
        mutations: vec![Mutation::put("x")
            .set("a", vec![255u8; MAX_BYTES])
            .set("b", vec![1u8])
            .build()],
    };
    let bytes = n.typed_call(3, None, None, &command)?;
    assert!(bytes.ends_with(&[1, b'b', 5, 1, 1, 0]));
    n.decode(RunnerToHost, &bytes)?;
    drop(bytes);
    drop(command);

    let probe = TypedReply::GitProbe(Some(PaneGitProbe {
        host: "far".into(),
        cwd: "/repo".into(),
        exit_code: None,
        metadata: vec![128; MAX_BYTES],
        config: vec![255],
    }));
    let bytes = codec.encode_success(3, 4, Granted::new(CommandType::GetPaneGitProbe, probe)?)?;
    n.decode(HostToRunner, &bytes)?;
    drop(bytes);

    let answer = |first| -> Result<Vec<u8>> {
        let rows = DataRows {
            columns: vec!["a".into()],
            rows: vec![
                vec![DataValue::Blob(vec![255; first])],
                vec![DataValue::Blob(vec![128])],
            ],
            ..Default::default()
        };
        codec.encode_success(
            3,
            4,
            Granted::new(CommandType::DataFetch, TypedReply::DataFetch(rows))?,
        )
    };
    assert!(answer(MAX_BYTES).is_err());
    let mut frame = answer(MAX_BYTES - 1)?;
    n.decode(HostToRunner, &frame)?;
    let end = frame.len();
    assert_eq!(&frame[end - 4..], &[1, 128, 0, 0]);
    frame[end - 4] = 2;
    frame.insert(end - 2, 0);
    let err = codec.decode_host(&frame[4..]).unwrap_err();
    assert!(format!("{err:#}").contains("aggregate blob limit"));
    Ok(())
}

#[test]
fn deferred_results_fit_the_callers_update_or_event_before_dispatch() -> Result<()> {
    let large = "x".repeat(MAX_JSON - 512);
    let exit = "x".repeat(MAX_JSON);
    // The context alone fits, but even an empty agent marker costs one byte too many.
    let body = json!([u32::MAX, i32::MIN, {"agent_pane":"","x":""}]);
    let no_marker_room = "x".repeat(MAX_JSON + 1 - serde_json::to_vec(&body)?.len());
    let web = |id: &str| json!({"WebRequest":["url","Get",{},[],{},id,null]});
    for (worker, input) in [
        (false, web(&large)),
        // A single read fits here, but a read just crossing the flush
        // threshold can produce almost three reads of pending data.
        (true, web(&"x".repeat(MAX_JSON - 30_000))),
        (
            false,
            json!({"RunCommand":[["cmd"],{},"/",{"x":large},0,true]}),
        ),
        (
            true,
            json!({"Pick":{"Start":{"request_id":large,"options":{"kind":"file"}}}}),
        ),
        (
            false,
            json!({"RestartAgentPane":{"pane_id":{"Terminal":7},"prompt":"go","session":"resume","context":{"x":exit}}}),
        ),
        (
            true,
            json!({"SpawnAgent":{"spec":{"kind":"agent"},"context":{"x":exit}}}),
        ),
        (
            false,
            json!({"SpawnAgent":{"spec":{"kind":"antigravity"},"context":{"x":no_marker_room}}}),
        ),
    ] {
        let codec = peer(|id, rev| id != if worker { 20 } else { 6 } || rev == 2);
        let command = crate::decode_command(input)?;
        let limited = session(worker);
        let native = session(!worker);
        for raw in [false, true] {
            let call = || callback_request(&command, raw);
            assert!(codec
                .prepare_callback(&limited, call()?, v::MAX_FRAME)
                .is_err());
            // Send a valid revision 4 frame from the opposite role to bypass
            // SDK admission. The host must independently reject it.
            let (_, frame) = codec.prepare_callback(&native, call()?, v::MAX_FRAME)?;
            let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
                panic!()
            };
            assert!(codec.pending(&limited, call.command).decode().is_err());
        }
    }
    // A non-streaming command only needs room for the terminal failure.
    let codec = peer(|id, rev| id != 6 || rev == 2);
    let parent = session(false);
    for input in [
        json!({"RunCommand":[["cmd"],{},"/",{"x":large},0,false]}),
        web(&"x".repeat(MAX_JSON - 33_000)),
    ] {
        let command = crate::decode_command(input)?;
        let (_, frame) = codec.prepare_callback(&parent, request(command.clone()), v::MAX_FRAME)?;
        let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
            panic!()
        };
        assert_eq!(codec.pending(&parent, call.command).decode()?, command);
    }
    Ok(())
}

#[test]
fn spawn_exit_reserves_the_agent_marker_unless_it_is_replaced() -> Result<()> {
    use yinz_types::data::{AgentSpawnSpec, AGENT_PANE_CONTEXT};
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    let parent = session(false);
    let mut command = PluginCommand::SpawnAgent {
        spec: AgentSpawnSpec {
            kind: Some("agent".into()),
            ..Default::default()
        },
        source_directory: None,
        cwd: None,
        name: None,
        start_suppressed: false,
        context: (0..MAX_ITEMS)
            .map(|i| (i.to_string(), String::new()))
            .collect(),
    };
    for raw in [false, true] {
        assert!(codec
            .prepare_callback(&parent, callback_request(&command, raw)?, v::MAX_FRAME)
            .is_err());
    }
    let frame = n.typed_call(3, None, None, &command)?;
    let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
        panic!()
    };
    assert!(codec.pending(&parent, call.command).decode().is_err());

    let PluginCommand::SpawnAgent { context, .. } = &mut command else {
        panic!()
    };
    context.remove("0");
    context.insert(AGENT_PANE_CONTEXT.into(), "old".into());
    let (_, frame) = codec.prepare_callback(&parent, request(command), v::MAX_FRAME)?;
    let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
        panic!()
    };
    codec.pending(&parent, call.command).decode()?;
    Ok(())
}
