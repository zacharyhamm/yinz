//! Every setting of the catalog through the draft and the real editor.

use super::*;
use yinz_builtins::configuration_drafts::{theme_names, Inspection, Origin};

/// Values at the limits of a setting and between them.
pub(super) fn inputs(setting: &ConfigurationSetting, state: &ConfigurationSnapshot) -> Vec<String> {
    let texts = |all: &[&str]| all.iter().map(|text| (*text).to_owned()).collect();
    match setting.kind.as_str() {
        "boolean" => texts(&["Enabled", "Disabled"]),
        "choice" => setting.choices.clone(),
        "theme" => theme_names(state, "1").into_iter().take(3).collect(),
        "number" => {
            let low = setting.minimum.unwrap_or(1);
            let high = setting.maximum.unwrap_or(1000).min(100_000);
            [low, high, (low + high) / 2]
                .map(|value| value.to_string())
                .into()
        },
        "integer" | "depth" => {
            let [low, high] = setting.range.unwrap();
            let mut all = vec![low.to_string(), high.to_string(), "0".into(), "3".into()];
            if setting.kind == "depth" {
                all.extend(["Enabled", "Disabled"].map(str::to_owned));
            }
            all
        },
        "decimal" => {
            let [low, high] = setting.range.unwrap();
            let within = |text: &&str| (low..=high).contains(&text.parse().unwrap());
            let samples = ["13.3", "14.0", "0.7", "1.15", "0.1", "16.123456789"];
            let samples = samples.into_iter().filter(within).map(str::to_owned);
            [low.to_string(), high.to_string()]
                .into_iter()
                .chain(samples)
                .collect()
        },
        "mapping" => texts(&["zeus=/b.jpg\nmimir=~/a b.png", "mimir=", ""]),
        "list" if setting.name == "terminal.font_features" => texts(&["calt\n-ss01", ""]),
        "list" if setting.name == "web.allowed_origins" => {
            texts(&["https://a:7443\nhttp://b", "http://b", ""])
        },
        "list" => texts(&["localhost\nexample.com", "localhost", ""]),
        _ if setting.name == "web.address" => texts(&["::1", "127.0.0.1"]),
        _ if setting.name == "default_layout" => texts(&["compact", "default"]),
        _ if ["host_id", "session_name"].contains(&setting.name.as_str()) => texts(&["first"]),
        // The host reads the themes in it.
        _ if setting.name == "theme_dir" => texts(&["/", "/usr"]),
        "directory" | "file" => texts(&["/tmp", "~"]),
        _ => match forms(&setting.name) {
            Some(forms) => texts(&forms),
            None => texts(&["text", "two  words ", "", "true", "12"]),
        },
    }
}

/// Values of a text setting that does not take every text.
pub(super) fn forms(name: &str) -> Option<[&'static str; 2]> {
    Some(match name.strip_prefix("plugins.")? {
        "file-finder.width" | "file-finder.height" => ["80", "100%"],
        "file-finder.x" | "file-finder.y" => ["0", "10%"],
        "file-finder.openers_json" => [r#"{"pdf": {"argv": ["zathura"]}}"#, r#"{"pdf": null}"#],
        "file-finder.listing_json" => [r#"{"kind": "file"}"#, r#"{"kind": "directory"}"#],
        "compact-bar.tooltip" => ["F1", "Ctrl h"],
        _ => return None,
    })
}

/// The default key bindings would take most of the time of an edit.
pub(super) const NO_BINDINGS: &str = "keybinds clear-defaults=true { }";
/// The shipped configuration file sets this one to its default.
pub(super) const SHIPPED: &str = "background_opacity";

/// The catalog describes what the plugins do without an option.
#[test]
fn configuration_plugin_defaults_are_those_of_the_plugins() {
    use agent_proto::llm;
    use yinz_builtins::{file_finder, web_render};

    let web = web_render::standard_context("", &json!({}), &[]);
    let none = BTreeMap::new();
    let enabled = |enabled| if enabled { "Enabled" } else { "Disabled" }.to_owned();
    let defaults = [
        ("file-finder.width", file_finder::DEFAULT_WIDTH.into()),
        ("file-finder.height", file_finder::DEFAULT_HEIGHT.into()),
        ("file-finder.y", file_finder::DEFAULT_TOP.into()),
        ("web.title", web["title"].as_str().unwrap().into()),
        (
            "agent-service.model",
            format!("$OPENAI_MODEL or {}", llm::DEFAULT_MODEL),
        ),
        ("agent-service.api_key_env", llm::DEFAULT_API_KEY_ENV.into()),
        (
            "agent-service.summaries",
            enabled(llm::summaries_enabled(&none)),
        ),
        (
            "agent-service.plugin_completions",
            enabled(llm::plugin_completions_enabled(&none)),
        ),
    ];
    let catalog: Vec<ConfigurationSetting> =
        editor::catalog().into_iter().map(Into::into).collect();
    for (option, default) in defaults {
        let name = format!("plugins.{option}");
        let setting = catalog.iter().find(|setting| setting.name == name);
        assert_eq!(setting.unwrap().default, default, "{name}");
    }
}

#[test]
fn configuration_without_changes_has_only_defaults() {
    let state = Host::new("", "").inspect();
    let states = Inspection::new(&state, "1").catalog();
    let settings = state.catalog.iter().zip(states);
    let set: Vec<_> = settings
        .filter(|(_, found)| found.origin != Origin::Default)
        .map(|(setting, found)| (setting.name.as_str(), found.text(setting)))
        .collect();
    let shipped = state.catalog.iter().find(|setting| setting.name == SHIPPED);
    assert_eq!(set, [(SHIPPED, shipped.unwrap().default.clone())]);
}

const VALUE_PARTS: usize = 12;

macro_rules! parts {
    ($($name:ident $index:literal)*) => {$(
        #[test]
        fn $name() {
            let mut host = Host::new(NO_BINDINGS, "");
            let state = host.inspect();
            for setting in state.catalog.iter().skip($index).step_by(VALUE_PARTS) {
                for input in inputs(setting, &state) {
                    for destination in BOTH {
                        arrives(&host, setting, &input, destination);
                    }
                }
                for destination in BOTH {
                    goes_away(&mut host, setting, destination);
                }
            }
        }
    )*};
}
// Each value takes several edits, so this is split to run in parallel.
parts!(
    configuration_values_round_trip_1 0
    configuration_values_round_trip_2 1
    configuration_values_round_trip_3 2
    configuration_values_round_trip_4 3
    configuration_values_round_trip_5 4
    configuration_values_round_trip_6 5
    configuration_values_round_trip_7 6
    configuration_values_round_trip_8 7
    configuration_values_round_trip_9 8
    configuration_values_round_trip_10 9
    configuration_values_round_trip_11 10
    configuration_values_round_trip_12 11
);

/// Whether the setting can be written there.
fn allowed(setting: &ConfigurationSetting, destination: &Destination) -> bool {
    *destination == Destination::Permanent || !setting.permanent_only()
}

/// The value reaches every layer and reads back as itself, and then there is nothing to write.
fn arrives(host: &Host, setting: &ConfigurationSetting, input: &str, destination: Destination) {
    if !allowed(setting, &destination) {
        return;
    }
    let case = format!("{} {input:?} {destination:?}", setting.name);
    let session = destination == Destination::Session;
    let mut draft = host.draft(&setting.name);
    draft.set_scalar(input).unwrap();
    let drafted = draft.root().map(|root| root.node());
    let commit = host.commit(&draft, destination.clone());
    assert_eq!(replaced(&commit), [], "{case}");
    let edit = commit.into_edit();
    // This session uses the default already.
    if session && edit.patches.is_empty() {
        let found = Inspection::new(draft.snapshot(), "1").setting(setting);
        assert_eq!(found.effective, drafted.as_ref(), "{case}");
        return;
    }
    let (_, after, _) = host.stage(&edit);
    let found = Inspection::new(&after, "1").setting(setting);
    assert_eq!(found.configured, drafted.as_ref(), "{case}");
    if drafted.is_none() {
        return;
    }
    let expected = if session {
        Origin::Session
    } else {
        Origin::Saved
    };
    assert_eq!(found.origin, expected, "{case}");
    assert_eq!(found.managed, !session, "{case}");
    let mut again = Draft::open(Rc::new(after.clone()), "1", &setting.name).unwrap();
    again.set_scalar(input).unwrap();
    assert_eq!(again.edit(destination).unwrap(), None, "{case}");
}

/// Two ways to take a written value back. The host ends as it was.
fn goes_away(host: &mut Host, setting: &ConfigurationSetting, destination: Destination) {
    if !allowed(setting, &destination) {
        return;
    }
    let case = format!("{} {destination:?}", setting.name);
    let before = host.inspect();
    let now = Inspection::new(&before, "1").setting(setting).text(setting);
    let mut inputs = inputs(setting, &before).into_iter();
    let input = inputs.find(|input| !input.is_empty() && *input != now);
    let mut draft = host.draft(&setting.name);
    draft.set_scalar(&input.unwrap()).unwrap();
    host.write(&host.commit(&draft, destination.clone()).into_edit());

    let draft = host.draft(&setting.name);
    let mut removal = draft.clone();
    removal.unset().unwrap();
    let removal = host.commit(&removal, destination.clone());
    assert_eq!(replaced(&removal), [], "{case}");
    let (_, after, _) = host.stage(&removal.into_edit());
    let found = Inspection::new(&after, "1").setting(setting);
    assert!(
        found.configured.is_none() || setting.name == SHIPPED,
        "{case}: {found:?}"
    );
    let reset = draft.reset_only(draft.root().unwrap().id()).unwrap();
    let reset = host.commit(&reset, destination);
    assert_eq!(replaced(&reset), [], "{case}");
    host.write(&reset.into_edit());
    let after = host.inspect();
    assert_eq!(after.saved, before.saved, "{case}");
    assert_eq!(after.clients, before.clients, "{case}");
    assert_eq!(after.managed, before.managed, "{case}");
}

#[test]
fn configuration_plugin_runners_round_trip() {
    let config = r#"
plugin_runners {
    deno "deno" "run" { env { A "1"; B "2"; }; }
    zed "zed"
}
"#;
    let mut host = Host::new(config, "");
    let mut draft = host.draft("plugin_runners");
    assert!(draft.permanent_only());
    let deno = draft.root().unwrap().children().iter();
    let mut deno = deno.filter(|runner| runner.node().name == "deno");
    let second = deno.next().unwrap().children()[0].children()[1].id();
    draft.set_argument(second, 0, Scalar::Text, "3").unwrap();
    let bun = node(
        "bun",
        json!(["bun", "run"]),
        vec![node(
            "env",
            json!([]),
            vec![node("C", json!(["x"]), vec![])],
        )],
    );
    let root = draft.root().unwrap().id();
    let change = draft.stage_insert(root, 0, serde_json::from_value(bun).unwrap());
    draft.apply(change.unwrap(), true).unwrap();
    let commit = host.commit(&draft, Destination::Permanent);
    assert_eq!(replaced(&commit), []);
    assert_eq!(commit.overridden(), [[""; 0]; 0]);
    host.write(&commit.into_edit());
    let saved = |host: &Host, path: &[&str]| {
        let path: Vec<_> = path.iter().map(|part| (*part).to_owned()).collect();
        let node = editor::find_node(&host.inspect().saved, &path).cloned();
        node.map(|node| node.arguments)
    };
    let text = |values: &[&str]| Some(values.iter().map(|value| json!(value)).collect::<Vec<_>>());
    assert_eq!(
        saved(&host, &["plugin_runners", "deno", "env", "A"]),
        text(&["1"])
    );
    assert_eq!(
        saved(&host, &["plugin_runners", "deno", "env", "B"]),
        text(&["3"])
    );
    assert_eq!(
        saved(&host, &["plugin_runners", "bun", "env", "C"]),
        text(&["x"])
    );
    assert_eq!(
        saved(&host, &["plugin_runners", "bun"]),
        text(&["bun", "run"])
    );

    let mut draft = host.draft("plugin_runners");
    let zed = draft.root().unwrap().children().iter();
    let zed = zed.last().unwrap().id();
    draft.remove(zed).unwrap();
    let commit = host.commit(&draft, Destination::Permanent);
    assert_eq!(replaced(&commit), []);
    host.write(&commit.into_edit());
    assert_eq!(saved(&host, &["plugin_runners", "zed"]), None);
    assert!(saved(&host, &["plugin_runners", "deno"]).is_some());
}
