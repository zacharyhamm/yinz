use super::reference_trace::Trace;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use yinz_terminal::panes::{grid::Grid, terminal_character::TerminalCharacter};
use yinz_types::{
    data::{Event, InputMode, ModeInfo, PluginCommand},
    input::{actions::Action, layout::RunPluginOrAlias},
};

pub(super) const NOW: u64 = 1_757_078_399_750; // Just before a UTC minute, with a deterministic offset.

pub(super) struct Pair {
    deno_commands: Vec<(Value, u32)>,
    trace: Trace,
    pub(super) steel: yinz_steel::Runtime,
    steel_commands: Arc<Mutex<Vec<Value>>>,
    commands: Vec<Value>,
    pub(super) mode: ModeInfo,
    compact_bar: bool,
}

impl Pair {
    fn reference(&mut self, input: Value) -> (Value, Value) {
        let input = json!([input, NOW, 19800]);
        let (result, _) = self.trace.replay(input, |_| {
            panic!("bar reference uses its deterministic JSON host")
        });
        self.commands = serde_json::from_value(result["commands"].clone()).unwrap();
        self.deno_commands.extend(
            serde_json::from_value::<Vec<(Value, u32)>>(result["deno_commands"].clone()).unwrap(),
        );
        (result["wasm"].clone(), result["deno"].clone())
    }
    pub(super) fn builtin(
        name: &str,
        configuration: BTreeMap<String, String>,
        hostname: &str,
    ) -> Self {
        let cache = tempfile::tempdir().unwrap();
        let trace = Trace::new("bars", name, json!([configuration, hostname]), cache.path());
        let steel_commands = Arc::new(Mutex::new(Vec::new()));
        let recorded = steel_commands.clone();
        let ids = json!({"hostname":hostname,"plugin_id":0,"client_id":0});
        let mut steel = yinz_steel::Runtime::new(move |_, _, command: Value| {
            let typed = yinz_steel::binary::decode_command(command.clone()).unwrap();
            recorded.lock().unwrap().push(command);
            Ok(match typed {
                PluginCommand::GetPluginIds => ids.clone(),
                PluginCommand::GetYinzVersion => json!("test"),
                _ => Value::Null,
            })
        })
        .unwrap();
        steel.eval(&format!("(define parity-clock (vector {NOW})) (define (yinz-now-ms) (vector-ref parity-clock 0))
            (define (yinz-wall-clock-ms) (vector-ref parity-clock 0))")).unwrap();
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
        steel.load(json!(configuration)).unwrap();
        let mut pair = Self {
            deno_commands: vec![],
            trace,
            steel,
            steel_commands,
            commands: vec![],
            mode: ModeInfo::default(),
            compact_bar: name == "compact-bar",
        };
        pair.reference(json!(["load"]));
        pair.compare_commands();
        pair
    }

    pub(super) fn compare_commands(&mut self) {
        let expected = std::mem::take(&mut self.commands);
        let actual: Vec<_> = self.deno_commands.drain(..).map(|(c, _)| c).collect();
        // Subscription order is a set at the host boundary.
        let normalize = |commands: Vec<Value>| {
            commands
                .into_iter()
                .map(|mut c| {
                    if let Some(Value::Array(events)) = c.get_mut("Subscribe") {
                        events.sort_by_key(Value::to_string);
                    }
                    if let Some(timeout) = c.get_mut("SetTimeout") {
                        *timeout = json!(timeout.as_f64().unwrap());
                    }
                    c
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            normalize(actual),
            normalize(expected.clone()),
            "Deno/Wasm host commands differ"
        );
        let steel = self.steel_commands.lock().unwrap().drain(..).collect();
        assert_eq!(
            normalize(steel),
            normalize(expected),
            "Steel/Wasm host commands differ"
        );
    }

    pub(super) fn event(&mut self, event: Event) {
        if let Event::ModeUpdate(mode) = &event {
            self.mode = mode.clone();
        }
        let (expected, actual) = self.reference(json!(["update", event]));
        let expected = expected.as_bool().unwrap();
        assert_eq!(actual, json!(expected), "update decision for {event:?}");
        let steel = self.steel.update(current_bar_event(&event)).unwrap();
        assert_eq!(steel, expected, "Steel update decision for {event:?}");
        self.compare_commands();
    }

    pub(super) fn pipe(&mut self, message: yinz_types::data::PipeMessage) {
        let (expected, actual) = self.reference(json!(["pipe", message]));
        let expected = expected.as_bool().unwrap();
        assert_eq!(actual, json!(expected), "pipe decision for {message:?}");
        assert_eq!(
            self.steel.pipe(json!(message)).unwrap(),
            expected,
            "Steel pipe decision for {message:?}"
        );
        self.compare_commands();
    }

    pub(super) fn render(&mut self, rows: usize, cols: usize) -> String {
        self.render_cells(rows, cols)
            .iter()
            .flat_map(|row| row.iter().map(|c| c.character))
            .collect()
    }

    pub(super) fn render_cells(&mut self, rows: usize, cols: usize) -> Vec<Vec<TerminalCharacter>> {
        let (expected, actual) = self.reference(json!(["render", rows, cols]));
        let expected = expected.as_str().unwrap();
        let actual = actual.as_str().unwrap().replace('\n', "\n\r");
        let steel = self.steel.render(rows, cols).unwrap().replace('\n', "\n\r");
        self.compare_commands();
        let cells = |text: &str| -> Vec<Vec<TerminalCharacter>> {
            let mut grid = Grid::new(
                rows.max(1),
                cols.max(1),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                self.mode.style,
                false,
                !self.mode.capabilities.arrow_fonts,
                true,
                true,
                false,
            );
            vte::Parser::new().advance(&mut grid, text.as_bytes());
            grid.as_character_lines()
        };
        let left = cells(expected);
        let right = cells(&actual);
        let steel_cells = cells(&steel);
        // The Agents recording contains the removed Move panel hint and labels the
        // picker launch "Other action" in the compact tooltip. Builtin bar tests
        // cover the current hints. Keep command/geometry comparisons above, and
        // retain cell comparisons for custom generic LaunchPlugin payload fixtures.
        let legacy_picker_hint = self.compact_bar
            && self.mode.keybinds.iter().any(|(mode, keys)| {
                *mode == InputMode::Agent
                    && keys.iter().flat_map(|(_, actions)| actions).any(|action| {
                        matches!(action, Action::LaunchOrFocusPlugin {
                            plugin: RunPluginOrAlias::Alias(alias), ..
                        } if alias.name == "agents")
                    })
            });
        if (legacy_picker_hint) && self.mode.mode == InputMode::Agent {
            assert_eq!(left, right);
            return steel_cells;
        }
        for (runtime, left, right) in [("Deno", &left, &right), ("Steel", &left, &steel_cells)] {
            if left != right {
                let plain = |rows: &[Vec<TerminalCharacter>]| {
                    rows.iter()
                        .map(|row| row.iter().map(|c| c.character).collect::<String>())
                        .collect::<Vec<_>>()
                };
                let first = left
                    .iter()
                    .zip(right)
                    .enumerate()
                    .find_map(|(row, (a, b))| {
                        a.iter().zip(b).enumerate().find(|(_, (a, b))| a != b).map(
                            |(col, (a, b))| {
                                (row, col, a.character, &a.styles, b.character, &b.styles)
                            },
                        )
                    });
                panic!("{:?} {rows}x{cols}:\nWasm: {:?}\n{runtime}: {:?}\nfirst different cell (position, characters and styles): {first:?}", self.mode.mode, plain(left), plain(right));
            }
        }
        left
    }
}

pub(super) fn shipped(mode: InputMode) -> ModeInfo {
    let mut info = ModeInfo {
        mode,
        ..Default::default()
    };
    info.keybinds = super::reference_trace::legacy_keybinds();
    // Default keybindings originate in maps, whose iteration order changes
    // between test processes. Supply the same ordered input to every guest.
    info.keybinds
        .sort_by_key(|(mode, _)| serde_json::to_string(mode).unwrap());
    for (_, bindings) in &mut info.keybinds {
        // Replay the defaults captured before the latest-notification shortcut existed.
        bindings.retain(|(_, actions)| {
            !actions.contains(&yinz_types::input::actions::Action::ActivateLastNotification)
        });
        bindings.sort_by_key(|(key, _)| serde_json::to_string(key).unwrap());
    }
    info
}

pub(super) fn rgb_theme(info: &mut ModeInfo) {
    // Give every role a distinct RGB value so mismatched emphasis cannot hide.
    use yinz_types::{colors::PaletteColor, style::StyleDeclaration};
    for (index, declaration) in [
        &mut info.style.colors.text_unselected,
        &mut info.style.colors.ribbon_unselected,
        &mut info.style.colors.ribbon_selected,
        &mut info.style.colors.text_selected,
    ]
    .into_iter()
    .enumerate()
    {
        let n = (index * 40) as u8;
        *declaration = StyleDeclaration {
            base: PaletteColor::Rgb((n + 1, 2, 3)),
            background: PaletteColor::Rgb((n + 4, 5, 6)),
            emphasis_0: PaletteColor::Rgb((n + 7, 8, 9)),
            emphasis_1: PaletteColor::Rgb((n + 10, 11, 12)),
            emphasis_2: PaletteColor::Rgb((n + 13, 14, 15)),
            emphasis_3: PaletteColor::Rgb((n + 16, 17, 18)),
        };
    }
}

fn current_bar_event(event: &Event) -> Value {
    fn convert(value: &mut Value) {
        match value {
            Value::Array(values) => {
                for value in values {
                    convert(value);
                }
            },
            Value::Object(object) => {
                if ["LaunchPlugin", "LaunchOrFocusPlugin"].iter().any(|kind| {
                    object
                        .get(*kind)
                        .and_then(|value| value.pointer("/plugin/Alias/name"))
                        .is_some_and(|name| name == "agents")
                }) {
                    if object.contains_key("LaunchOrFocusPlugin") {
                        *value = json!("OpenAgents");
                    } else {
                        // The custom LaunchPlugin fixture checks generic payload grouping.
                        // Keep it on a retained modal; shipped LaunchOrFocusPlugin bindings
                        // must use OpenAgents so they do not merge into the New agent row.
                        for kind in ["LaunchPlugin", "LaunchOrFocusPlugin"] {
                            if let Some(name) = object
                                .get_mut(kind)
                                .and_then(|value| value.pointer_mut("/plugin/Alias/name"))
                            {
                                *name = json!("new-agent");
                            }
                        }
                    }
                } else {
                    for value in object.values_mut() {
                        convert(value);
                    }
                }
            },
            _ => {},
        }
    }
    let mut value = serde_json::to_value(event).unwrap();
    convert(&mut value);
    value
}
