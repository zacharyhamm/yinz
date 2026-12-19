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
        let replies = BTreeMap::from([
            (
                "GetPluginIds".into(),
                json!({"plugin_id":0,"client_id":1,"max_session_name_bytes":80}),
            ),
            ("GetPaneInfo".into(), Value::Null),
        ]);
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
        assert_eq!(
            normalize(actual, &mut self.tokens[1]),
            normalize(reference, &mut self.tokens[0]),
            "Steel/Deno host actions differ"
        );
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

#[test]
fn opencode_provider_deno_steel_runtime_parity() {
    let _scenario = Scenario::new("opencode_provider_deno_steel_runtime_parity");
    let mut pair = Pair::new("agent-opencode", json!({}));
    pair.render(1, 80);
}
