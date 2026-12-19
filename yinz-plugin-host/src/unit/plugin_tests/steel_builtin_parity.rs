use crate::plugin_tests::reference_trace::{Scenario, Trace};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use yinz_types::data::PluginCommand;

struct Pair {
    reference: Reference,
    steel: yinz_steel::Runtime,
    commands: Arc<Mutex<Vec<(Value, u32)>>>,
    tokens: [BTreeMap<String, String>; 2],
    last: [Vec<Value>; 2],
}

pub(super) struct Reference {
    trace: Trace,
    replies: Arc<Mutex<BTreeMap<String, Value>>>,
    pub(super) commands: Vec<(Value, u32)>,
}

impl Reference {
    pub(super) fn new(
        name: &str,
        configuration: Value,
        replies: Arc<Mutex<BTreeMap<String, Value>>>,
    ) -> Self {
        let trace = Trace::new("deno", name, configuration, std::path::Path::new(""));
        Self {
            trace,
            replies,
            commands: vec![],
        }
    }

    pub(super) fn step(&mut self, operation: Value, now: u64) -> Value {
        // Recorded replies guard every assumption made by the original fixed-reply host.
        let input =
            json!({"operation":operation,"now":now,"replies":*self.replies.lock().unwrap()});
        let result = self
            .trace
            .replay(input, |_| panic!("fixed JSON reference has no host calls"))
            .0;
        self.commands.extend(
            serde_json::from_value::<Vec<(Value, u32)>>(result["commands"].clone()).unwrap(),
        );
        result["value"].clone()
    }
}

impl Pair {
    fn new(name: &str, configuration: Value) -> Self {
        Self::with_replies(name, configuration, BTreeMap::new())
    }

    fn with_replies(name: &str, configuration: Value, extra: BTreeMap<String, Value>) -> Self {
        let mut replies = BTreeMap::from([
            (
                "GetPluginIds".into(),
                json!({"plugin_id":0,"client_id":1,"max_session_name_bytes":80}),
            ),
            ("GetPaneInfo".into(), Value::Null),
        ]);
        replies.extend(extra);
        let replies = Arc::new(Mutex::new(replies));
        let mut reference = Reference::new(name, configuration.clone(), replies.clone());
        reference.step(json!({"load":configuration}), 0);
        let commands = Arc::new(Mutex::new(Vec::new()));
        let recorded = commands.clone();
        let answers = replies.clone();
        let mut steel = yinz_steel::Runtime::new_with_clock(
            move |actor, _, command: Value| {
                let client = actor.map_or(1, |a| a.id);
                recorded.lock().unwrap().push((command.clone(), client));
                let name = command
                    .as_str()
                    .or_else(|| command.as_object()?.keys().next().map(String::as_str))
                    .unwrap();
                Ok(answers
                    .lock()
                    .unwrap()
                    .get(name)
                    .cloned()
                    .unwrap_or(Value::Null))
            },
            || 0,
        )
        .unwrap();
        let mut root = yinz_steel::modules::SourceRoot::file(
            &yinz_steel_builtins::asset_dir().join(format!("{name}.scm")),
            None,
        )
        .unwrap();
        steel
            .eval_with_source_root(
                &yinz_steel_builtins::fixture_source(name).unwrap(),
                &mut root,
            )
            .unwrap();
        steel.invoke("yinz-async-enter", vec![json!(1)]).unwrap();
        steel.load(configuration).unwrap();
        let mut pair = Self {
            reference,
            steel,
            commands,
            tokens: Default::default(),
            last: Default::default(),
        };
        pair.compare_commands();
        pair
    }

    fn compare_commands(&mut self) {
        let normalize = |commands: Vec<(Value, u32)>, tokens: &mut BTreeMap<String, String>| {
            commands
                .into_iter()
                .map(|(command, client)| {
                    let typed: PluginCommand = yinz_steel::binary::decode_command(command.clone())
                        .unwrap_or_else(|error| panic!("invalid host command {command}: {error}"));
                    let mut command = json!(typed);
                    if let Some(Value::Array(events)) = command.get_mut("Subscribe") {
                        events.sort_by_key(Value::to_string);
                        events.dedup();
                    }
                    if let Some(palette) = command.get_mut("CommandPalette") {
                        normalize_palette_tokens(palette, tokens);
                    }
                    if let Some(run) = command.get_mut("RunCommand") {
                        let context = run[3].as_object_mut().unwrap();
                        if let Some(token) = context.remove("__yinz_async") {
                            let next = format!("request:{}", tokens.len());
                            let mapped = tokens.entry(format!("request:{token}")).or_insert(next);
                            context.insert("request".into(), json!(mapped));
                        }
                    }
                    (command, client)
                })
                .collect::<Vec<_>>()
        };
        let reference = std::mem::take(&mut self.reference.commands);
        let actual = std::mem::take(&mut *self.commands.lock().unwrap());
        self.last = [
            reference
                .iter()
                .map(|(command, _)| command.clone())
                .collect(),
            actual.iter().map(|(command, _)| command.clone()).collect(),
        ];
        assert_eq!(
            normalize(
                actual
                    .into_iter()
                    .map(|(mut command, client)| {
                        if let Some(palette) = command.get_mut("CommandPalette") {
                            // Historical guests sent literal display text; current providers send Markdown.
                            normalize_palette_display(palette);
                        }
                        (command, client)
                    })
                    .collect(),
                &mut self.tokens[1]
            ),
            normalize(reference, &mut self.tokens[0]),
            "Steel/Deno host actions differ"
        );
    }

    fn palette_dispatch(&mut self, messages: [Value; 2]) {
        self.reference.step(json!({"palette":messages[0]}), 0);
        self.steel.palette(messages[1].clone()).unwrap();
        self.compare_commands();
    }

    fn palette(&mut self, messages: [Value; 2]) -> [Value; 2] {
        self.palette_dispatch(messages);
        self.last.each_ref().map(|commands| {
            commands
                .iter()
                .rev()
                .find_map(|command| {
                    let palette = command.get("CommandPalette")?;
                    (palette["type"] == "reply").then(|| palette["result"].clone())
                })
                .expect("palette replies")
        })
    }

    fn render(&mut self, rows: usize, columns: usize) {
        let reference = self.reference.step(json!({"render":[rows,columns]}), 0);
        let actual = self.steel.render(rows, columns).unwrap();
        let cells = |text: &str| {
            let mut grid = yinz_terminal::panes::grid::Grid::new(
                rows.max(1),
                columns.max(1),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                false,
                false,
                true,
                true,
                false,
            );
            vte::Parser::new().advance(&mut grid, text.replace('\n', "\n\r").as_bytes());
            grid.as_character_lines()
        };
        assert_eq!(
            cells(&actual),
            cells(reference.as_str().unwrap()),
            "Steel/Deno terminal cells at {rows}x{columns}\nSteel: {actual:?}\nDeno: {reference}"
        );
        self.compare_commands();
    }
}

// Compare historical literal display text with rendered Markdown.
fn normalize_palette_display(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields.iter_mut() {
                if matches!(
                    key.as_str(),
                    "label" | "title" | "description" | "text" | "help" | "error" | "submitLabel"
                ) {
                    if let Some(text) = value.as_str() {
                        *value = json!(yinz_tile_markdown::render(
                            text,
                            10000,
                            yinz_tile_markdown::Options::compact()
                        )
                        .into_iter()
                        .map(|line| line.text)
                        .collect::<Vec<_>>()
                        .join("\n"));
                    }
                } else if key != "values" {
                    normalize_palette_display(value);
                }
            }
        },
        Value::Array(values) => {
            for value in values {
                normalize_palette_display(value);
            }
        },
        _ => {},
    }
}

fn normalize_palette_tokens(value: &mut Value, tokens: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if ["registration", "handle", "source"].contains(&key.as_str()) && value.is_string()
                {
                    let kind = if key == "registration" {
                        "provider"
                    } else {
                        "callback"
                    };
                    let next = format!("{kind}:{}", tokens.len());
                    let mapped = tokens.entry(format!("{kind}:{value}")).or_insert(next);
                    *value = json!(mapped);
                } else {
                    normalize_palette_tokens(value, tokens);
                }
            }
        },
        Value::Array(items) => {
            for item in items {
                normalize_palette_tokens(item, tokens);
            }
        },
        _ => (),
    }
}

#[test]
fn opencode_provider_deno_steel_runtime_parity() {
    let _scenario = Scenario::new("opencode_provider_deno_steel_runtime_parity");
    let mut pair = Pair::new("agent-opencode", json!({}));
    pair.render(1, 80);
}

fn palette_message(
    registrations: &[Value; 2],
    revision: u64,
    view: u64,
    messages: [Value; 2],
) -> [Value; 2] {
    std::array::from_fn(|index| {
        let mut message = messages[index].clone();
        message["scope"] = json!({"registration":registrations[index],"opening":1,"view":view,"revision":revision});
        message["context"] =
            json!({"clientId":1,"paneId":{"Terminal":4},"tabId":7,"currentProject":null});
        message
    })
}

#[test]
fn configuration_palette_discovers_full_default_configuration() {
    use yinz_config::{config::Config, editor};

    let config = Config::from_default_assets().unwrap();
    let snapshot = json!({
        "revision": "defaults", "catalog": editor::catalog(),
        "saved": editor::inspection_document(&config, None, false).unwrap(),
        "clients": {"1": editor::inspection_document(&config, None, true).unwrap()},
        "overrides": [], "notice": "", "actions": editor::action_templates(&config).unwrap(),
        "action_properties": editor::action_properties(), "action_children": editor::action_children(),
        "sections": editor::SECTIONS, "section_timing": {}, "templates": editor::templates(&config).unwrap(),
    });
    let mut runtime = yinz_steel::Runtime::new(|_, _, _| Ok(Value::Null)).unwrap();
    runtime
        .eval(&yinz_steel_builtins::fixture_source("configuration-palette").unwrap())
        .unwrap();
    runtime
        .eval(
            r#"(define (default-configuration-labels snapshot)
                (map (lambda (item) (hash-ref item "label"))
                     (root-actions snapshot 1)))"#,
        )
        .unwrap();
    // A tiny snapshot misses recursive map closures retaining the whole configuration tree.
    let interrupt = runtime.interruption_handle();
    let (done, finished) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        if finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .is_err()
        {
            interrupt.interrupt();
        }
    });
    let result = runtime.invoke("default-configuration-labels", vec![snapshot]);
    let _ = done.send(());
    watchdog.join().unwrap();
    let labels = result.unwrap();
    let labels = labels.as_array().unwrap();
    assert!(
        labels.len() > 100,
        "expected the full default keybinding tree"
    );
    assert!(labels.iter().any(|label| label == "simplified ui…"));
    assert!(labels
        .iter()
        .any(|label| label.as_str().unwrap().starts_with("keybinding ")));
}

#[test]
fn configuration_palette_deno_steel_runtime_parity() {
    let _scenario = Scenario::new("configuration_palette_deno_steel_runtime_parity");
    let setting = json!({"name":"mouse_mode","arguments":[true],"properties":{},"children":[]});
    let snapshot = json!({
        "action_properties":{},"action_children":{},"section_timing":{},"sections":[],"templates":{},
        "revision":"revision-one","notice":"Applied to this session","overrides":[],"actions":[],
        "catalog":[{"name":"mouse_mode","label":"mouse mode","kind":"boolean","choices":["Enabled","Disabled"],"minimum":null,"maximum":null,"help":"Mouse","timing":"Applies to this session"}],
        "saved":[setting],"clients":{"1":[setting]},
    });
    let mut pair = Pair::with_replies(
        "configuration-palette",
        json!({}),
        BTreeMap::from([
            ("InspectConfiguration".into(), snapshot.clone()),
            ("EditConfiguration".into(), snapshot),
        ]),
    );
    let registrations = pair.last.each_ref().map(|commands| {
        commands
            .iter()
            .find_map(|command| {
                let palette = command.get("CommandPalette")?;
                (palette["type"] == "register").then(|| palette["registration"].clone())
            })
            .unwrap()
    });
    // Main's configuration submenu and combined scalar form extend the original reference flow.
    let main = pair.palette(palette_message(
        &registrations,
        1,
        0,
        std::array::from_fn(|_| json!({"type":"discover","source":null,"query":""})),
    ));
    assert_eq!(main[0]["Ok"]["actions"][0]["label"], "Configuration…");
    let messages = main.each_ref().map(|reply| {
        json!({"type":"execute","handle":reply["Ok"]["actions"][0]["handle"],"values":null})
    });
    let submenu = pair.palette(palette_message(&registrations, 2, 0, messages));
    let messages = submenu.each_ref().map(|reply| {
        json!({"type":"discover","source":reply["Ok"]["view"]["source"],"query":"mouse_mode"})
    });
    let roots = pair.palette(palette_message(&registrations, 3, 1, messages));
    let messages = roots.each_ref().map(|reply| {
        let action = reply["Ok"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["id"] == "mouse_mode")
            .unwrap();
        json!({"type":"execute","handle":action["handle"],"values":null})
    });
    let forms = pair.palette(palette_message(&registrations, 4, 1, messages));
    let messages = forms.each_ref().map(|reply| json!({"type":"execute","handle":reply["Ok"]["view"]["handle"],"values":{"value":"Disabled","destination":"Apply to session"}}));
    let results = pair.palette(palette_message(&registrations, 5, 2, messages));
    assert_eq!(results[0]["Ok"]["type"], "complete");
}
