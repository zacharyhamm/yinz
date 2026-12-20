use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use yinz_steel::Runtime;
use yinz_types::{internal_ids::PluginId, own_pane::own_pane_command};

#[test]
fn registered_builtins_are_disk_entrypoints() {
    let names = yinz_runtime::consts::BUILTIN_PLUGIN_NAMES;
    let registered: BTreeSet<_> = names.iter().copied().collect();
    assert_eq!(
        registered.len(),
        names.len(),
        "builtin names must be unique"
    );
    let registered: BTreeSet<_> = yinz_builtins::BUILTINS
        .iter()
        .filter(|builtin| builtin.destination != yinz_builtins::Destination::Sdk)
        .map(|builtin| builtin.tag)
        .collect();
    let entrypoints: BTreeSet<_> = std::fs::read_dir(crate::asset_dir())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .filter_map(|entry| {
            let filename = entry.file_name().into_string().unwrap();
            let tag = filename.strip_suffix(".scm")?;
            (!tag.contains('.')).then(|| tag.to_owned())
        })
        .collect();
    assert_eq!(registered, entrypoints.iter().map(String::as_str).collect());
}

#[derive(Default)]
pub(super) struct Host {
    pub(super) commands: Vec<Value>,
    pane: Value,
    pub(super) replies: BTreeMap<String, Value>,
    pub(super) failures: BTreeMap<String, String>,
}

pub(super) fn plugin_with_source(
    tag: &str,
    source: &str,
    configuration: Value,
    replies: BTreeMap<String, Value>,
    prelude: &str,
) -> (Runtime, Arc<Mutex<Host>>) {
    plugin_with_command_observer(tag, source, configuration, replies, prelude, |_| {})
}

fn plugin_with_command_observer(
    tag: &str,
    source: &str,
    configuration: Value,
    replies: BTreeMap<String, Value>,
    prelude: &str,
    observe: impl Fn(&Value) + Send + 'static,
) -> (Runtime, Arc<Mutex<Host>>) {
    // The host decides on the configuration it passes, which holds string values only.
    let settings = configuration
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect();
    let headless = !yinz_steel::manifest::pane_declaration(source)
        .unwrap()
        .applies(&settings);
    let host = Arc::new(Mutex::new(Host {
        replies,
        ..Host::default()
    }));
    let captured = host.clone();
    let name = tag.to_owned();
    let mut runtime = Runtime::new(move |_, _, command: Value| {
        observe(&command);
        let typed = yinz_steel::binary::decode_command(command.clone())
            .unwrap_or_else(|error| panic!("invalid host command {command}: {error}"));
        if headless {
            let me = captured
                .lock()
                .unwrap()
                .replies
                .get("GetPluginIds")
                .and_then(|ids| ids["plugin_id"].as_u64())
                .unwrap_or(42);
            let me = PluginId::new(u32::try_from(me).unwrap());
            if let Some(refused) = own_pane_command(&typed, me) {
                panic!("{name} declares no pane, so the host refuses its '{refused}': {command}");
            }
        }
        let command = if command.pointer("/FsWrite/contents/$yinz-bytes").is_some()
            || command.pointer("/WebRequest/3/$yinz-bytes").is_some()
        {
            serde_json::to_value(&typed).unwrap()
        } else {
            command
        };
        if let yinz_types::data::PluginCommand::CommandPalette(
            yinz_types::command_palette::Command::Reply {
                result: Ok(reply), ..
            },
        ) = typed
        {
            reply.validate().unwrap();
        }
        let mut host = captured.lock().unwrap();
        host.commands.push(command.clone());
        let name = command
            .as_str()
            .or_else(|| {
                command
                    .as_object()
                    .and_then(|object| object.keys().next().map(String::as_str))
            })
            .unwrap();
        if let Some(error) = host.failures.get(name) {
            return Err(std::io::Error::other(error.clone()).into());
        }
        Ok(if let Some(reply) = host.replies.get(name) {
            reply.clone()
        } else if command.get("GetPaneInfo").is_some() {
            host.pane.clone()
        } else if command == "GetPluginIds" {
            json!({"plugin_id": 42, "client_id": 1, "max_session_name_bytes": 80})
        } else {
            Value::Null
        })
    })
    .unwrap();
    runtime.eval(prelude).unwrap();
    let mut root = yinz_steel::modules::SourceRoot::file(
        &crate::fixture_dir().join(format!("{tag}.scm")),
        None,
    )
    .unwrap();
    runtime.eval_with_source_root(source, &mut root).unwrap();
    runtime.load(configuration).unwrap();
    (runtime, host)
}

#[test]
fn the_test_host_refuses_own_pane_commands_only_from_plugins_without_a_pane() {
    let load = |declaration: &str, configuration: Value| {
        let source = format!(
            "{declaration}\n(define (load configuration) (yinz-command (hash \"RenamePluginPane\" (list 42 \"x\"))) (yinz-command \"HideSelf\"))"
        );
        std::panic::catch_unwind(|| {
            plugin_with_source("fixture", &source, configuration, BTreeMap::new(), "")
        })
        .map(|(_, host)| host.lock().unwrap().commands.len())
    };
    assert_eq!(load("(yinz-declare-pane)", json!({})).unwrap(), 2);
    let unless = r#"(yinz-declare-pane-unless "duplicate_focused" "true")"#;
    assert_eq!(load(unless, json!({})).unwrap(), 2);
    assert!(load(unless, json!({"duplicate_focused": "true"})).is_err());
    assert!(load("", json!({})).is_err());
}

#[test]
fn builtin_harness_records_fs_write_and_web_request_bytevectors_as_legacy_bytes() {
    let raw = Arc::new(Mutex::new(Vec::new()));
    let observed = raw.clone();
    let (mut runtime, host) = plugin_with_command_observer(
        "fixture",
        "(define (load configuration) json-null)",
        json!({}),
        [
            ("FsWrite".into(), Value::Null),
            ("WebRequest".into(), Value::Null),
        ]
        .into(),
        "",
        move |command| observed.lock().unwrap().push(command.clone()),
    );
    runtime.eval(r#"
        (yinz-command (hash "FsWrite" (hash "path" "/tmp/out" "contents" (bytes 0 128 255)
            "append" #t "create_dirs" #f)))
        (yinz-command (hash "WebRequest" (list "https://example.invalid" "Post"
            (hash "Header" "value") (bytes 255 128 0) (hash "trace" "web") "stream" "socks5://proxy.invalid:1080")))
        (yinz-command (hash "Subscribe" (list "WebRequestResult" "Key" "Timer")))
    "#).unwrap();
    assert_eq!(
        *raw.lock().unwrap(),
        [
            json!({"FsWrite":{"path":"/tmp/out","contents":{"$yinz-bytes":"AID/"},"append":true,"create_dirs":false}}),
            json!({"WebRequest":["https://example.invalid","Post",{"Header":"value"},
            {"$yinz-bytes":"/4AA"},{"trace":"web"},"stream","socks5://proxy.invalid:1080"]}),
            json!({"Subscribe":["WebRequestResult","Key","Timer"]}),
        ]
    );
    assert_eq!(
        host.lock().unwrap().commands,
        [
            json!({"FsWrite":{"path":"/tmp/out","contents":[0,128,255],"append":true,"create_dirs":false}}),
            json!({"WebRequest":["https://example.invalid","Post",{"Header":"value"},
            [255,128,0],{"trace":"web"},"stream","socks5://proxy.invalid:1080"]}),
            json!({"Subscribe":["WebRequestResult","Key","Timer"]}),
        ]
    );
}

#[test]
fn shared_bar_defaults_match_mode_info() {
    let (mut runtime, _) = plugin_with_source(
        "fixture",
        r#"(require "./bar/default-mode.scm")"#,
        json!({}),
        BTreeMap::new(),
        "",
    );
    assert_eq!(
        runtime.invoke("bar-default-mode", vec![]).unwrap(),
        json!(yinz_types::data::ModeInfo::default())
    );
}
