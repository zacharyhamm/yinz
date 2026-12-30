use super::*;
use crate::{
    decode_typed_reply, encode_host_reply, encode_typed_reply, reply_tests as fixture,
    LaunchReplyModel, ReplyModel, TypedReply,
};
use yinz_types::data::CommandType;

fn validator(command: &CommandType) -> JSONSchema {
    definition(&format!("CommandReplies/properties/{command}"))
}

fn envelope(reply: Result<Value, String>) -> Value {
    json!(v1::HostMessage::HostReply(v1::HostReply {
        exchange_id: 4,
        next_id: 5,
        reply
    }))
}

fn binary(command: CommandType, first: Vec<u8>, second: Vec<u8>) -> TypedReply {
    match command {
        CommandType::FsRead => TypedReply::FsRead(first),
        CommandType::DataFetch => TypedReply::DataFetch(fixture::rows(first, second)),
        CommandType::DataWatch => {
            TypedReply::DataWatch(fixture::watch(fixture::rows(first, second)))
        },
        CommandType::DataCatalog => TypedReply::DataCatalog(fixture::catalog(first, second)),
        CommandType::GetPaneGitProbe => TypedReply::GitProbe(Some(fixture::probe(first, second))),
        _ => panic!("unexpected binary command {command}"),
    }
}

#[test]
fn plugin_schema_reply_byte_slots() {
    use CommandType::*;
    let slots = [
        (FsRead, "", 0),
        (DataFetch, "/rows/0/0/Blob", 0),
        (DataFetch, "/rows/1/1/Blob", 1),
        (DataWatch, "/rows/rows/0/0/Blob", 0),
        (DataWatch, "/rows/rows/1/1/Blob", 1),
        (DataCatalog, "/0/def/attrs/1/default/Blob", 0),
        (DataCatalog, "/1/def/attrs/0/default/Blob", 1),
        (GetPaneGitProbe, "/metadata", 0),
        (GetPaneGitProbe, "/config", 1),
    ];
    let expected = slots
        .iter()
        .map(|(cmd, path, _)| (cmd.to_string(), *path))
        .collect::<BTreeSet<_>>();
    assert_eq!(expected.len(), 9);
    let validators = [FsRead, DataFetch, DataWatch, DataCatalog, GetPaneGitProbe]
        .map(|cmd| (cmd, validator(&cmd)));
    let mut negatives = 0;
    for (writer, encode) in [
        (
            "sdk",
            encode_typed_reply as fn(&CommandType, TypedReply) -> anyhow::Result<Value>,
        ),
        ("host", encode_host_reply),
    ] {
        let pending = encode(&GetPaneGitProbe, TypedReply::GitProbe(None)).unwrap();
        assert!(pending.is_null());
        check(&validator(&GetPaneGitProbe), &pending, true, writer);
        for (buffers, markers) in [
            ([vec![0, 128, 255], vec![254, 2]], ["AID/", "/gI="]),
            ([vec![], vec![]], ["", ""]),
        ] {
            let mut visits = [BTreeSet::new(), BTreeSet::new()];
            for (cmd, lookup) in &validators {
                let value =
                    encode(cmd, binary(*cmd, buffers[0].clone(), buffers[1].clone())).unwrap();
                check(lookup, &value, true, &cmd.to_string());
                for (_, path, i) in slots.iter().copied().filter(|(c, _, _)| c == cmd) {
                    assert_eq!(
                        value.pointer(path),
                        Some(&json!({"$yinz-bytes":markers[i]})),
                        "{writer} {cmd} {path}"
                    );
                    for (k, (mutation, bad)) in [
                        ("legacy", json!(buffers[i])),
                        ("malformed", json!({"$yinz-bytes":"%%%"})),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let label = format!("{writer} {cmd} {path} {mutation}");
                        assert!(
                            visits[k].insert((cmd.to_string(), path)),
                            "duplicate {label}"
                        );
                        check(lookup, &replace(&value, path, bad), false, &label);
                        negatives += 1;
                    }
                }
            }
            for visited in visits {
                assert_eq!(visited, expected);
            }
        }
    }
    assert_eq!(negatives, 72);
}

fn layout() -> Value {
    json!({"creation_time":"now","update_time":"later","tabs":[{"name":"tab","panes":[{"name":null,"is_plugin":true,"is_builtin_plugin":false}]}]})
}

fn node() -> Value {
    json!({"name":"a","arguments":[null,17,{"$yinz-bytes":"%%%"}],"properties":{"literal":[false]},
        "children":[{"name":"b","arguments":[],"properties":{},"children":[]}]})
}

// Literal samples exercise the public decoder before either writer. Use
// native builders for the byte-bearing and more deeply nested records.
pub(crate) fn sample(command: CommandType) -> TypedReply {
    use ReplyModel::*;
    let wire = match crate::reply_model(&command) {
        Unit => Value::Null,
        Boolean => json!(true),
        String | NullableString => json!("result"),
        Strings => json!(["a", "b"]),
        StringMap => json!({"key":"value"}),
        Signed | NullableSigned => json!(-10),
        Unsigned | NullableUnsigned => json!(u64::MAX),
        Clients | Plugins | TabIds => json!([7, 8]),
        NullableTabId => json!(14),
        NewTabPane | NullableNewTabPane => json!({"tab_id":7,"pane_id":{"Terminal":3}}),
        PluginIds => samples(HOST)[22]["HostReply"]["reply"]["Ok"].take(),
        PluginInfo => json!({"pluginId":5,"background":false,"pane":null}),
        PluginCheck => json!({"diagnostics":["a"],"warnings":["b"],"permissions":["AuthorPlugins"],
            "formatted_source":"x","pane":"none","outline":[{"kind":"Define","line":1,"text":"x"}]}),
        CellPixelSize => json!({"width":1,"height":24}),
        FocusedPaneInfo => json!({"tab_id":2,"pane_id":{"Plugin":4}}),
        PaneInfo => return TypedReply::PaneInfo(Some(fixture::pane().1)),
        TabInfo => return TypedReply::TabInfo(Some(fixture::tab().1)),
        Scrollback => return TypedReply::Scrollback(Some(fixture::scrollback().1)),
        PaneTabs => return TypedReply::PaneTabs(Some(fixture::pane_tabs().1)),
        Multipane | NullableMultipane => {
            json!({"id":1,"children":[{"Terminal":1},{"Plugin":2}],"x":1,"y":2,"rows":3,"columns":4,"split":{"direction":"LeftRight","ratio":9999}})
        },
        LayoutMetadata => layout(),
        DumpSessionLayout => json!({"layout":"layout","metadata":layout()}),
        SessionList => return TypedReply::SessionList(fixture::sessions().1),
        Inventory => return TypedReply::Inventory(fixture::inventory(true).1),
        SessionSwitch => json!({"Inventory":fixture::inventory(false).0}),
        OrphanedPanes => {
            json!([{"host_id":"host","session_name":"session","command":"sh","cwd":"/","child_pid":2,"started_at_unix":4,"exit_status":null,"buffered_bytes":0}])
        },
        Notifications => json!([{"id":1,"message":"ready","received_at_unix_ms":4,"outcome":null}]),
        AgentProviders => json!([{"kind":"one","executable":"agent","input":{"newline":"\r\n"}}]),
        ProjectProviders => json!([{"id":"local","plugin_id":1,"priority":0,"generation":1}]),
        ResolvedProject => json!({"identity":"local","name":"src","root":"/src"}),
        ValidatedProjectMatch => {
            json!({"provider_identity":"local","display_name":"src","root":"/src","branch":"main"})
        },
        Configuration => {
            json!({"revision":"r","catalog":[{"name":"a","label":"A","kind":"text","choices":["x"],"minimum":null,"maximum":null,"help":"h","timing":"now"}],
            "saved":[node()],"clients":{"1":[node()]},"overrides":[{"reset":false,"path":["x"],"node":node()}],
            "notice":"n","actions":[node()],"action_properties":{"x":{"a":3}},"action_children":{"x":[node()]},
            "sections":["a"],"section_timing":{"a":"now"},"templates":{"a":[node()]}})
        },
        Rebind => json!({"AppliedNotSaved":{"file_path":"/a","reason":"full"}}),
        ProjectConfig => {
            json!({"root":"/","source":"a","error":null,"config":{"default_branch":"dev","sections":{"a":node()}}})
        },
        DataSchema => {
            json!({"namespace":"local","entity":"x","version":1,"created":true,"attrs_added":["x"],"indexes_created":["x"],"full_text_rebuilt":false})
        },
        DataApply => json!({"rows_written":1,"rows_deleted":0,"ids":[2],"per_mutation":[1]}),
        FsList => json!([{"path":"/a","metadata":null}]),
        FsMetadata => json!({"is_dir":false,"is_file":true,"is_symlink":false,"len":9}),
        WebSections => {
            json!([{"id":"lab","label":"Lab","module":"/static/plugins/lab/main.js"}])
        },
        Pick => {
            json!({"options":{"kind":"file","roots":["/"],"extensions":["rs","tar.gz"],"hidden":true,"timeoutMs":10},"cwd":"/"})
        },
        Launch(kind) => match kind {
            LaunchReplyModel::Terminal | LaunchReplyModel::NullableTerminal => {
                json!({"Terminal":7})
            },
            LaunchReplyModel::Plugin | LaunchReplyModel::NullablePlugin => json!({"Plugin":7}),
            LaunchReplyModel::SpawnAgent => {
                json!({"pane_id":{"Terminal":7},"branch":"dev","cwd":"/"})
            },
            LaunchReplyModel::RestartAgentPane => {
                json!({"pane_id":{"Terminal":7},"session_id":"session","command":["app","arg"]})
            },
        },
        FsRead | DataFetch | DataWatch | DataCatalog | GitProbe => {
            return binary(command, vec![255], vec![128])
        },
    };
    decode_typed_reply(&command, wire).unwrap_or_else(|e| panic!("{command}: {e:#}"))
}

fn without(mut value: Value, key: &str) -> Value {
    value.as_object_mut().unwrap().remove(key).unwrap();
    value
}

fn invalid(model: ReplyModel, valid: &Value) -> Value {
    use ReplyModel::*;
    let missing = |key| without(valid.clone(), key);
    let first_missing = |key| json!([without(valid[0].clone(), key)]);
    match model {
        Unit => json!({}),
        Boolean => json!(0),
        String | NullableString => json!(42),
        Strings => json!([1]),
        StringMap => json!({"a":1}),
        Signed | NullableSigned => json!(2147483648u64),
        Unsigned | NullableUnsigned | NullableTabId => json!(-1),
        Clients | Plugins => json!([4294967296u64]),
        TabIds => json!([-1]),
        NewTabPane | NullableNewTabPane => missing("tab_id"),
        PluginIds => missing("max_session_name_bytes"),
        PluginInfo => missing("pane"),
        PluginCheck => replace(valid, "/formatted_source", Value::Null),
        CellPixelSize => replace(valid, "/width", json!(0)),
        FocusedPaneInfo => missing("pane_id"),
        PaneInfo => missing("metadata"),
        TabInfo => replace(valid, "/position", json!(4294967296u64)),
        Scrollback => replace(valid, "/cursor", json!([1])),
        PaneTabs => replace(valid, "/tabs/0/descriptor/initial_cwd", Value::Null),
        Multipane | NullableMultipane => replace(valid, "/split/ratio", json!(0)),
        LayoutMetadata => missing("tabs"),
        DumpSessionLayout => missing("metadata"),
        SessionList => replace(valid, "/live_sessions/0/creation_time/nanos", json!(1)),
        Inventory => missing("current_server_only"),
        SessionSwitch => valid["Inventory"].clone(),
        OrphanedPanes => first_missing("exit_status"),
        Notifications => first_missing("outcome"),
        AgentProviders => replace(valid, "/0/input/newline", json!("invalid")),
        ProjectProviders => first_missing("generation"),
        ResolvedProject => replace(valid, "/root", Value::Null),
        ValidatedProjectMatch => replace(valid, "/branch", Value::Null),
        Configuration => missing("templates"),
        Rebind => json!({"AppliedNotSaved": without(valid["AppliedNotSaved"].clone(), "reason")}),
        ProjectConfig => replace(
            valid,
            "/config",
            without(valid["config"].clone(), "sections"),
        ),
        DataSchema => missing("attrs_added"),
        DataApply => missing("per_mutation"),
        FsList => first_missing("metadata"),
        FsMetadata => missing("len"),
        WebSections => first_missing("module"),
        Pick => replace(valid, "/options/roots", json!([])),
        Launch(kind) => match kind {
            LaunchReplyModel::Terminal | LaunchReplyModel::NullableTerminal => json!({"Plugin":7}),
            LaunchReplyModel::Plugin | LaunchReplyModel::NullablePlugin => json!({"Terminal":7}),
            LaunchReplyModel::SpawnAgent => missing("branch"),
            LaunchReplyModel::RestartAgentPane => replace(valid, "/command", json!([])),
        },
        FsRead => json!({MARKER:"%%%"}),
        DataFetch | DataWatch => missing("rows"),
        DataCatalog => first_missing("owner_plugin"),
        GitProbe => missing("config"),
    }
}

#[test]
fn every_command_validates_both_granted_writers() {
    let mut validators = BTreeMap::new();
    let mut visited = BTreeSet::new();
    let lookup = &DOCUMENT["definitions"]["CommandReplies"]["properties"];
    for command in CommandType::iter() {
        let name = command.to_string();
        assert!(visited.insert(name.clone()));
        let reference = lookup[&name]["$ref"].as_str().unwrap();
        let validator = validators
            .entry(reference)
            .or_insert_with(|| validator(&command));
        let native = sample(command);
        let model = native.model();
        assert_eq!(model, crate::reply_model(&command));
        let sdk = encode_typed_reply(&command, native).unwrap();
        let host = encode_host_reply(&command, sample(command)).unwrap();
        assert_eq!(sdk, host, "{name}");
        let granted = crate::postcard::Granted::new(command, sample(command)).unwrap();
        let frame = crate::postcard::Codec::Json
            .encode_success(4, 5, granted)
            .unwrap();
        let v1::HostMessage::HostReply(reply) = v1::CODEC.read_json(&mut frame.as_slice()).unwrap()
        else {
            panic!("expected a success for {name}")
        };
        assert_eq!(reply.reply.unwrap(), host, "{name}");
        for value in [sdk, host] {
            check(validator, &value, true, &name);
            check(validator, &invalid(model, &value), false, &name);
            message(&envelope(Ok(value)), true, true, &name);
        }
    }
    assert_eq!(visited.len(), 303);
    assert_eq!(validators.len(), 58);
    let selected = CommandType::iter()
        .map(|cmd| format!("#/definitions/Reply{}", inventory::model_name(&cmd)))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        validators.keys().copied().collect::<BTreeSet<_>>(),
        selected.iter().map(String::as_str).collect()
    );
}

fn canonical(cmd: CommandType) -> Value {
    encode_typed_reply(&cmd, sample(cmd)).unwrap()
}

#[test]
fn nullable_and_omitted_reply_fields() {
    use CommandType::*;
    for cmd in [
        GetClientTimezone,
        GetLocalUtcOffset,
        CurrentSessionLastSavedTime,
        NewTab,
        OpenCommandPaneInNewTab,
        GetPluginInfo,
        GetCellPixelSize,
        GetPaneInfo,
        GetTabInfo,
        GetPaneScrollback,
        PaneTabs,
        CreateMultipane,
        ResolveProject,
        FsMetadata,
        Pick,
        OpenFile,
        OpenPluginPaneFloating,
        GetPaneGitProbe,
    ] {
        let value =
            encode_typed_reply(&cmd, decode_typed_reply(&cmd, Value::Null).unwrap()).unwrap();
        check(&validator(&cmd), &value, true, &cmd.to_string());
    }
    for (cmd, value) in [
        (
            OpenEditorPaneInNewTab,
            json!({"tab_id":null,"pane_id":null}),
        ),
        (DumpSessionLayout, json!({"layout":"x","metadata":null})),
        (
            SpawnAgent,
            json!({"pane_id":{"Terminal":0},"cwd":null,"branch":null}),
        ),
        (
            RestartAgentPane,
            json!({"pane_id":{"Terminal":1},"session_id":null,"command":["x"]}),
        ),
        (
            GetPluginInfo,
            json!({"pluginId":2,"background":false,"pane":true}),
        ),
        (
            ValidateProjectMatch,
            without(canonical(ValidateProjectMatch), "branch"),
        ),
        (
            CheckPlugin,
            without(without(canonical(CheckPlugin), "pane"), "formatted_source"),
        ),
        (SwitchSessionDestination, json!("Pending")),
        (SwitchSessionDestination, json!("Ready")),
        (SwitchSessionDestination, json!("Complete")),
        (
            Pick,
            json!({"options":{"kind":"directory","roots":null,"hidden":null,"timeoutMs":null,"extensions":null},"cwd":"/"}),
        ),
    ] {
        let native = decode_typed_reply(&cmd, value.clone()).unwrap();
        assert_eq!(encode_typed_reply(&cmd, native).unwrap(), value);
        check(&validator(&cmd), &value, true, &cmd.to_string());
    }
    let configuration = canonical(InspectConfiguration);
    let schema = validator(&InspectConfiguration);
    check(
        &schema,
        &replace(&configuration, "/overrides/0/node", Value::Null),
        true,
        "nullable node",
    );
    for key in ["reset", "node"] {
        let invalid = without(configuration["overrides"][0].clone(), key);
        check(
            &schema,
            &replace(&configuration, "/overrides/0", invalid),
            false,
            key,
        );
    }
    for key in ["arguments", "properties", "children"] {
        let invalid = without(
            configuration["templates"]["a"][0]["children"][0].clone(),
            key,
        );
        check(
            &schema,
            &replace(&configuration, "/templates/a/0/children/0", invalid),
            false,
            key,
        );
    }
}

#[test]
fn pick_writer_and_historical_reader() {
    let cmd = CommandType::Pick;
    let lookup = validator(&cmd);
    let value = canonical(cmd);
    for (path, wrong) in [
        ("/options/roots", json!([""])),
        ("/options/roots", json!(["a\0b"])),
        ("/options/kind", json!("directory")),
        ("/options/kind", json!("File")),
        ("/options", without(value["options"].clone(), "timeoutMs")),
    ] {
        check(&lookup, &replace(&value, path, wrong), false, path);
    }
    for ext in ["", ".rs", "a\0b", "a/b", "a\\b", "?", "*", "[", "]"] {
        check(
            &lookup,
            &replace(&value, "/options/extensions", json!([ext])),
            false,
            ext,
        );
    }
    let historical = replace(&value, "/options/roots", json!(["/", "/src"]));
    check(&lookup, &historical, false, "multiple roots");
    let read = decode_typed_reply(&cmd, historical).unwrap();
    assert!(encode_typed_reply(&cmd, read).is_err());
    let mut old = value.clone();
    old["options"]["recursive"] = json!(true);
    check(&lookup, &old, false, "old recursive option");
    let read = decode_typed_reply(&cmd, old).unwrap();
    assert_eq!(encode_typed_reply(&cmd, read).unwrap(), value);
}

#[test]
fn reply_bounds_are_local_to_granted_results() {
    use CommandType::*;
    let large = json!(4294967296u64);
    let beyond_signed = json!(u64::MAX);
    for (cmd, path, bad) in [
        (GetCellPixelSize, "/height", large.clone()),
        (GetPaneInfo, "/pane_content_rows", large.clone()),
        (GetPaneInfo, "/index_in_pane_group", json!({"1":large})),
        (
            GetPaneInfo,
            "/cursor_coordinates_in_pane/1",
            beyond_signed.clone(),
        ),
        (
            GetPaneScrollback,
            "/selected_text/end/column",
            beyond_signed.clone(),
        ),
        (
            GetPaneScrollback,
            "/selected_text/start/line",
            beyond_signed,
        ),
        (GetTabInfo, "/tab_id", large.clone()),
        (UpdateMultipane, "/children", json!([{"Terminal":3}])),
        (CreateMultipane, "/split/ratio", json!(10000)),
        (
            GetSessionList,
            "/live_sessions/1/connected_clients",
            large.clone(),
        ),
        (
            GetSessionList,
            "/live_sessions/1/tab_history/9/0",
            large.clone(),
        ),
        (
            GetSessionList,
            "/live_sessions/1/tabs/1/viewport_columns",
            large.clone(),
        ),
        (
            GetSessionList,
            "/live_sessions/1/panes/panes/3/0/pane_x",
            large.clone(),
        ),
        (
            GetSessionList,
            "/live_sessions/1/panes/panes",
            json!({"4294967296":[]}),
        ),
        (
            GetSessionList,
            "/resurrectable_sessions/1/1/nanos",
            json!(1),
        ),
        (SpawnAgent, "/pane_id", json!({"Plugin":3})),
        (RestartAgentPane, "/pane_id/Terminal", large.clone()),
        (GetPluginInfo, "/pluginId", large.clone()),
        (CheckPlugin, "/pane", Value::Null),
    ] {
        let value = replace(&canonical(cmd), path, bad);
        check(&validator(&cmd), &value, false, path);
    }
    let mut pane = canonical(GetPaneInfo);
    let lookup = validator(&GetPaneInfo);
    pane["program_status"] = json!({"records":[],"current":null});
    check(&lookup, &pane, false, "empty status");
    let record = json!({"id":null,"state":"Blocked","kind":"Question","progress":100,
            "app":null,"title":"working","msg":"details","updated_ms":1});
    pane["program_status"] = json!({"records":[record],"current":record});
    pane["multipane"] = canonical(UpdateMultipane);
    check(&lookup, &pane, true, "blocked");
    for root in ["current", "records/0"] {
        for (field, bad) in [
            ("state", Value::Null),
            ("progress", json!(101)),
            ("state", json!("Working")),
        ] {
            let path = format!("/program_status/{root}/{field}");
            check(&lookup, &replace(&pane, &path, bad), false, &path);
        }
    }
    let mut idle = pane.clone();
    idle["program_status"]["current"]["state"] = json!("Idle");
    idle["program_status"]["current"]["kind"] = Value::Null;
    check(&lookup, &idle, false, "idle progress");
    idle["program_status"]["current"]["progress"] = Value::Null;
    check(&lookup, &idle, true, "idle");
    let invalid = replace(&pane, "/multipane/split/ratio", json!(0));
    check(&lookup, &invalid, false, "pane split");
    check(&definition("PaneInfo"), &invalid, true, "event pane");
    let mut project = canonical(GetSessionList);
    project["live_sessions"][1]["panes"]["panes"]["3"][0] = invalid;
    check(
        &validator(&GetSessionList),
        &project,
        false,
        "nested pane split",
    );
    check(
        &definition("TabInfo"),
        &replace(&canonical(GetTabInfo), "/position", large),
        true,
        "event tab",
    );
}

#[test]
fn reply_union_and_host_only_data_values() {
    use CommandType::*;
    for (cmd, path) in [
        (DataFetch, "/rows/0/0/Real"),
        (DataWatch, "/rows/rows/0/0/Real"),
        (DataCatalog, "/0/def/attrs/1/default/Real"),
    ] {
        let nonfinite = || {
            let mut reply = sample(cmd);
            let cell = match &mut reply {
                TypedReply::DataFetch(r) => &mut r.rows[0][0],
                TypedReply::DataWatch(w) => &mut w.rows.rows[0][0],
                TypedReply::DataCatalog(c) => c[0].def.attrs[1].default.as_mut().unwrap(),
                _ => unreachable!(),
            };
            *cell = DataValue::Real(f64::NAN);
            reply
        };
        assert!(encode_typed_reply(&cmd, nonfinite()).is_err());
        let host = encode_host_reply(&cmd, nonfinite()).unwrap();
        assert_eq!(host.pointer(path), Some(&Value::Null));
        check(&validator(&cmd), &host, true, path);
        message(&envelope(Ok(host)), true, true, path);
    }
    let marker = json!({MARKER:"%%%"});
    check(&validator(&FsRead), &marker, false, "FsRead");
    check(
        &validator(&GetSessionEnvironmentVariables),
        &marker,
        true,
        "string map",
    );
    message(&envelope(Ok(marker)), true, true, "overlapping model");
    let error = envelope(Err("denied".into()));
    message(&error, true, true, "host error");
    for bad in [
        json!({"Ok":{"impossible":false}}),
        json!({"Err":12}),
        json!({"Ok":null,"Err":"x"}),
        json!({"Unit":null}),
    ] {
        message(
            &replace(&error, "/HostReply/reply", bad),
            true,
            false,
            "bad result",
        );
    }
    let mut echoed = error;
    echoed["HostReply"]["command"] = json!("FsRead");
    message(&echoed, true, false, "unexpected command");
}
