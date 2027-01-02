use super::*;
use crate::config::{merge_kdl_fragment, Config};
use crate::editor::{
    apply, document, effective_document, find_node, patches_to_kdl, stored_name, SECTIONS,
};
use kdl::KdlDocument;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use yinz_types::configuration::{Node, Patch, CATEGORIES};
use yinz_types::input::{
    native_terminal::{
        OptionAsAlt, StartupMode, TerminalConfig, DEFAULT_INITIAL_COLUMNS, DEFAULT_INITIAL_ROWS,
    },
    options::Options,
    web::{self, WebConfig},
};

/// The fields of a type. A new field does not compile until it is listed.
macro_rules! fields {
    ($type:ident { $($field:ident),* $(,)? }) => {{
        let $type { $($field: _),* } = $type::default();
        [$(stringify!($field)),*]
    }};
}

fn named(prefix: &str) -> BTreeSet<String> {
    catalog()
        .into_iter()
        .filter_map(|setting| setting.name.strip_prefix(prefix).map(str::to_owned))
        .collect()
}

fn owned(names: impl IntoIterator<Item = &'static str>) -> BTreeSet<String> {
    names.into_iter().map(str::to_owned).collect()
}

fn setting(name: &str) -> Setting {
    catalog()
        .into_iter()
        .find(|setting| setting.name == name)
        .unwrap_or_else(|| panic!("no setting {name}"))
}

fn edit(path: &[String], arguments: Vec<Value>) -> Patch {
    Patch {
        reset: false,
        path: path.to_vec(),
        node: Some(Node {
            name: path.last().unwrap().clone(),
            arguments,
            properties: Default::default(),
            children: vec![],
        }),
    }
}

/// Themes and key bindings are large and have no part in these tests.
fn base() -> Config {
    let mut config = Config::from_default_assets().unwrap();
    config.themes = Default::default();
    config.keybinds = Default::default();
    config
}

#[test]
fn editor_catalog_offers_every_option() {
    let options = serde_json::to_value(Options::default()).unwrap();
    let options: BTreeSet<_> = options.as_object().unwrap().keys().cloned().collect();
    let offered = catalog()
        .into_iter()
        .filter(|setting| setting.path.is_empty())
        .map(|setting| setting.name)
        .collect();
    assert_eq!(options, offered);
}

#[test]
fn editor_catalog_offers_every_native_terminal_field() {
    let fields = fields!(TerminalConfig {
        font_family,
        font_bold,
        font_italic,
        font_bold_italic,
        font_size,
        font_weight,
        font_ligatures,
        font_features,
        system_fonts,
        line_height,
        cell_width,
        baseline_offset,
        underline_offset,
        underline_thickness,
        padding,
        padding_top,
        padding_right,
        padding_bottom,
        padding_left,
        padding_balance,
        padding_color,
        notch_mode,
        notch_width,
        notch_height,
        tall_tabs,
        minimum_contrast,
        opacity,
        opacity_mode,
        blur,
        startup_mode,
        initial_columns,
        initial_rows,
        cursor_style,
        macos_option_as_alt,
        cursor_blink,
        cursor_trail,
        cursor_unfocused_hollow,
        smooth_scrolling,
        scroll_animation_duration,
        scroll_momentum,
        scroll_momentum_friction,
        bookmark_swipe,
        bookmark_swipe_duration,
        button_depth,
        open_links,
        middle_click_paste,
        remote_transport,
        quic_keep_alive_ms,
        predictive_echo,
        button_pressed_depth,
        button_edge,
        button_font,
        button_font_weight,
        button_font_italic,
        button_font_size,
        title_font,
        title_font_weight,
        title_font_italic,
        title_font_size,
        background_image,
        remote_background_images,
    });
    let stored = fields
        .into_iter()
        .map(|field| stored_name("terminal", field));
    assert_eq!(owned(stored), named("terminal."));
}

#[test]
fn editor_catalog_offers_every_web_field() {
    let fields = fields!(WebConfig {
        enabled,
        address,
        port,
        allow_non_loopback,
        plugin,
        allowed_hosts,
        allowed_origins,
        tailscale_users,
        session_days,
        https_port_hint,
    });
    assert_eq!(owned(fields), named("web."));
}

#[test]
fn editor_catalog_offers_the_other_blocks_by_path() {
    assert_eq!(
        named("ui."),
        owned(["rounded_corners", "hide_session_name"])
    );
    let path = |name: &str| setting(name).full_path();
    assert_eq!(path("pane_frames"), ["pane_frames"]);
    assert_eq!(path("terminal.font_size"), ["terminal", "font_size"]);
    assert_eq!(path("web.port"), ["web", "port"]);
    assert_eq!(
        path("ui.rounded_corners"),
        ["ui", "pane_frames", "rounded_corners"]
    );
    assert_eq!(
        path("plugins.status-bar.classic"),
        ["plugins", "status-bar", "classic"]
    );
    // An option of a plugin that is not in the default list could not be saved.
    let aliases = base().plugins.aliases;
    for setting in catalog().iter().filter(|s| s.name.starts_with("plugins.")) {
        assert!(aliases.contains_key(&setting.path[1]), "{}", setting.name);
    }
    assert!(!SECTIONS.contains(&"ui"));
    assert!(SECTIONS.contains(&"plugin_runners"));
}

#[test]
fn editor_catalog_texts_follow_the_rules() {
    let mut names = BTreeSet::new();
    let mut labels = BTreeSet::new();
    let mut problems = vec![];
    for setting in catalog() {
        let name = &setting.name;
        let label = setting.label.as_str();
        let help = setting.help;
        let mut check = |valid: bool, rule: &str| {
            if !valid {
                problems.push(format!("{name}: {rule}: {label:?} {help:?}"));
            }
        };
        check(names.insert(name.clone()), "unique name");
        check(
            labels.insert((setting.category, label.to_owned())),
            "unique label in its category",
        );
        check(!label.contains('_'), "label without underscores");
        check(
            (1..=4).contains(&label.split_whitespace().count()),
            "label of one to four words",
        );
        check(
            label.starts_with(|c: char| !c.is_lowercase()),
            "label in sentence case",
        );
        check(!label.ends_with(['.', '…']), "label without an ending");
        check(
            help.chars().count() <= 100,
            "help of at most 100 characters",
        );
        check(help.ends_with('.'), "help ends with a period");
        check(help != label, "help says more than the label");
        check(
            !help.contains('_') || help.contains('$'),
            "help without names of keys",
        );
        check(!setting.default.is_empty(), "a default");
        check(!setting.default.ends_with('.'), "default without a period");
        check(
            CATEGORIES.iter().any(|(name, _)| *name == setting.category),
            "known category",
        );
        check(
            [
                timing::SESSION,
                timing::NEW_PANES,
                timing::NEW_PLUGINS,
                timing::NEXT_SESSION,
                timing::NEXT_CLIENT,
                timing::OPEN_WINDOWS,
                timing::NEW_WINDOWS,
                timing::COMMANDS,
            ]
            .contains(&setting.timing),
            "known timing",
        );
        if name.starts_with("terminal.") || name.starts_with("web.") {
            check(
                timing::permanent_only(setting.timing),
                "a session cannot override it",
            );
        }
        check(
            setting.range.is_some() == ["integer", "decimal", "depth"].contains(&setting.kind),
            "limits of a signed or decimal number",
        );
        check(
            setting.choices.is_empty() != ["boolean", "choice"].contains(&setting.kind),
            "choices",
        );
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let listed: Vec<_> = catalog().iter().map(|s| s.category).collect();
    let mut order = listed.clone();
    order.dedup();
    assert_eq!(
        order,
        CATEGORIES.map(|(name, _)| name),
        "every category has settings, in display order"
    );
}

#[test]
fn editor_catalog_covers_every_input_mode() {
    use strum::IntoEnumIterator;
    let modes = setting("default_mode").choices;
    for mode in yinz_types::data::InputMode::iter() {
        assert!(modes.contains(&format!("{mode:?}").to_lowercase().as_str()));
    }
}

/// Values that a form can submit for `setting`.
fn samples(setting: &Setting) -> Vec<Patch> {
    let path = setting.full_path();
    if setting.kind == "mapping" {
        let empty = edit(&path, vec![]);
        let mut images = empty.clone();
        let children = &mut images.node.as_mut().unwrap().children;
        for (host, file) in [
            ("192.0.2.1", "~/a b.png"),
            ("mimir", "/night.jpg"),
            ("zeus", ""),
        ] {
            let entry = edit(&[host.into()], vec![json!(file)]);
            children.push(entry.node.unwrap());
        }
        return vec![empty, images];
    }
    let one = |values: Vec<Value>| values.into_iter().map(|value| vec![value]).collect();
    let texts = |values: &[&str]| one(values.iter().map(|value| json!(value)).collect());
    let range = setting.range.unwrap_or_default();
    match (setting.name.as_str(), setting.kind) {
        ("terminal.font_features", _) => {
            vec![
                vec![],
                vec![json!("ss01")],
                vec![json!("ss01"), json!("-calt")],
            ]
        },
        ("web.address", _) => texts(&["127.0.0.1", "::1"]),
        ("host_id" | "session_name", _) => texts(&["first", "second-one"]),
        (_, "boolean") => one(vec![json!(true), json!(false)]),
        (_, "choice") => texts(&setting.choices),
        (_, "theme") => texts(&["nord"]),
        (_, "number") => {
            let low = setting.minimum.unwrap();
            let high = setting.maximum.unwrap_or(1 << 53);
            one(vec![json!(low), json!(low + 1), json!(high)])
        },
        (_, "integer") => one(vec![
            json!(range[0] as i64),
            json!(-3),
            json!(0),
            json!(range[1] as i64),
        ]),
        (_, "decimal") => {
            let mut values = vec![
                json!(crate::editor::canonical_decimal(range[0])),
                json!(crate::editor::canonical_decimal(range[1])),
            ];
            values.extend(
                [0.1, 0.9, 1.25, 13.3]
                    .iter()
                    .filter(|value| (range[0]..=range[1]).contains(value))
                    .map(|value| json!(value)),
            );
            values.extend((range[1] >= 14.0).then(|| json!(14)));
            one(values)
        },
        (_, "depth") => one(vec![json!(true), json!(false), json!(-3), json!(14)]),
        (_, "list") => vec![vec![json!("one")], vec![json!("one"), json!("two words")]],
        (_, "text" | "file" | "directory") => texts(&["/some/name", "two  words ", "a \"b\" \\"]),
        (_, "multiline") => texts(&["one", "one\n\ttwo\n"]),
        (name, kind) => panic!("{name} has unknown kind {kind}"),
    }
    .into_iter()
    .map(|arguments| edit(&path, arguments))
    .collect()
}

/// A permanent save compares the saved node with the submitted one, so both must be equal after
/// the managed file was written and read.
#[test]
fn editor_catalog_edits_of_every_kind_round_trip_through_the_managed_file() {
    let base = base();
    for setting in catalog() {
        let path = setting.full_path();
        for patch in samples(&setting) {
            let name = format!("{} {:?}", setting.name, patch.node);
            let applied = apply(&base, std::slice::from_ref(&patch))
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let saved = document(&applied).unwrap();
            assert_eq!(find_node(&saved, &path), patch.node.as_ref(), "{name}");

            let fragment = patches_to_kdl(std::slice::from_ref(&patch))
                .unwrap()
                .to_string();
            let mut managed = KdlDocument::new();
            merge_kdl_fragment(&mut managed, &fragment.parse().unwrap());
            let reloaded = Config::from_kdl(&managed.to_string(), Some(base.clone()))
                .unwrap_or_else(|error| panic!("{name}: {error}\n{managed}"));
            assert_eq!(document(&reloaded).unwrap(), saved, "{name}");

            let unset = Patch {
                node: None,
                ..patch.clone()
            };
            let unset = apply(&applied, &[unset]).unwrap();
            assert_eq!(find_node(&document(&unset).unwrap(), &path), None, "{name}");
        }
    }
}

#[test]
fn editor_refuses_values_outside_the_catalog_limits() {
    let base = base();
    for setting in catalog() {
        let path = setting.full_path();
        let mut outside = vec![];
        if let Some([low, high]) = setting.range {
            outside.extend([json!(low - 1.0), json!(high + 1.0)]);
        }
        outside.extend(
            setting
                .minimum
                .and_then(|low| low.checked_sub(1))
                .map(|v| json!(v)),
        );
        outside.extend(setting.maximum.map(|high| json!(high + 1)));
        if setting.kind == "number" {
            outside.push(json!(-1));
        }
        // Row and line counts are checked by the message that carries them, not by the parser.
        if setting.maximum == Some(u32::MAX.into()) {
            outside.retain(|value| value.as_u64() != Some(u64::from(u32::MAX) + 1));
        }
        for value in outside {
            assert!(
                apply(&base, &[edit(&path, vec![value.clone()])]).is_err(),
                "{} accepted {value}",
                setting.name
            );
        }
    }
}

/// The text of a value as the palette shows it.
fn shown(node: &Node) -> String {
    match &node.arguments[0] {
        Value::Bool(true) => "Enabled".into(),
        Value::Bool(false) => "Disabled".into(),
        Value::String(text) => text.clone(),
        value => value.to_string(),
    }
}

#[test]
fn editor_catalog_defaults_match_the_effective_configuration() {
    let effective = effective_document(&Config::default()).unwrap();
    let mut unknown = BTreeSet::new();
    for setting in catalog().into_iter().filter(|s| s.path.is_empty()) {
        let Some(node) = find_node(&effective, &setting.full_path()) else {
            unknown.insert(setting.name);
            continue;
        };
        let expected = match setting.name.as_str() {
            "mouse_hover_pane_highlight"
            | "mouse_hover_tips"
            | "mouse_hover_bars"
            | "mouse_hover_plugins" => "Enabled",
            _ => setting.default,
        };
        assert_eq!(shown(node), expected, "{}", setting.name);
    }
    // The configuration alone does not say what these are without a value.
    assert_eq!(
        unknown,
        owned([
            "copy_command",
            "default_cwd",
            "default_shell",
            "explicit_theme_hue",
            "host_id",
            "layout_dir",
            "post_command_discovery_hook",
            "scrollback_editor",
            "scrollback_lines_to_serialize",
            "session_name",
            "support_kitty_graphics_protocol",
            "theme",
            "theme_dark",
            "theme_dir",
            "theme_light",
            "user_plugin_dir",
        ])
    );
    let unset = document(&Config::default()).unwrap();
    assert_eq!(find_node(&unset, &["screensaver".into()]), None);
}

#[test]
fn editor_catalog_defaults_match_the_terminal_and_web_models() {
    let terminal = TerminalConfig::default();
    let default = |name: &str| setting(name).default.to_owned();
    let flag = |on: bool| if on { "Enabled" } else { "Disabled" };
    assert_eq!(
        default("terminal.font_size"),
        format!("{} points", terminal.font_size_points())
    );
    assert_eq!(
        default("terminal.scroll_animation_duration"),
        terminal.scroll_animation_duration_ms().to_string()
    );
    assert_eq!(
        default("terminal.bookmark_swipe_duration"),
        terminal.bookmark_swipe_duration_ms().to_string()
    );
    for (name, value) in [
        ("terminal.initial_columns", DEFAULT_INITIAL_COLUMNS),
        ("terminal.initial_rows", DEFAULT_INITIAL_ROWS),
        ("terminal.font_weight", terminal.font_weight_or_default()),
    ] {
        assert_eq!(default(name), value.to_string());
    }
    for (name, value) in [
        ("terminal.line_height", terminal.line_height_or_default()),
        ("terminal.cell_width", terminal.cell_width_or_default()),
        ("terminal.opacity", terminal.opacity_value()),
        (
            "terminal.minimum_contrast",
            terminal.minimum_contrast_ratio(),
        ),
        ("terminal.padding", terminal.padding_sides().top),
        (
            "terminal.scroll_momentum_friction",
            terminal.scroll_momentum_friction_or_default(),
        ),
    ] {
        assert_eq!(default(name), value.to_string());
    }
    for (name, value) in [
        ("terminal.blur", terminal.blur_enabled()),
        ("terminal.notch_mode", terminal.notch_mode_enabled()),
        ("terminal.tall_tabs", terminal.tall_tabs_enabled()),
        (
            "terminal.padding_balance",
            terminal.padding_balance_enabled(),
        ),
        (
            "terminal.smooth_scrolling",
            terminal.smooth_scrolling_enabled(),
        ),
        (
            "terminal.scroll_momentum",
            terminal.scroll_momentum_enabled(),
        ),
        ("terminal.bookmark_swipe", terminal.bookmark_swipe_enabled()),
        (
            "terminal.predictive_echo",
            terminal.predictive_echo_enabled(),
        ),
        (
            "terminal.cursor_unfocused_hollow",
            terminal.cursor_unfocused_hollow_enabled(),
        ),
        ("terminal.ligatures", terminal.ligatures_enabled()),
        ("terminal.system_fonts", terminal.system_fonts_enabled()),
        ("terminal.cursor_trail", terminal.cursor_trail_enabled()),
        ("terminal.open_links", terminal.open_links_enabled()),
        (
            "terminal.middle_click_paste",
            terminal.middle_click_paste_enabled(),
        ),
        ("web.enabled", WebConfig::default().enabled()),
    ] {
        assert_eq!(default(name), flag(value), "{name}");
    }
    for (name, value) in [
        ("terminal.startup_mode", json!(StartupMode::default())),
        (
            "terminal.macos_option_as_alt",
            json!(OptionAsAlt::default()),
        ),
        (
            "terminal.padding_color",
            json!(terminal.padding_color_mode()),
        ),
        (
            "terminal.opacity_mode",
            json!(terminal.opacity_mode_or_default()),
        ),
        (
            "terminal.button_edge",
            json!(terminal.button_edge_or_default()),
        ),
        (
            "terminal.remote_transport",
            json!(terminal.remote_transport_or_default()),
        ),
    ] {
        assert_eq!(json!(default(name)), value, "{name}");
    }
    assert_eq!(
        default("terminal.quic_keep_alive_ms"),
        terminal
            .quic_keep_alive_ms
            .unwrap_or_default()
            .millis()
            .to_string()
    );
    assert_eq!(default("web.address"), web::DEFAULT_WEB_ADDRESS.to_string());
    assert_eq!(default("web.port"), web::DEFAULT_WEB_PORT.to_string());
    assert_eq!(default("web.plugin"), web::DEFAULT_WEB_PLUGIN);
    assert_eq!(
        default("web.session_days"),
        web::DEFAULT_WEB_SESSION_DAYS.to_string()
    );
    assert_eq!(
        default("web.https_port_hint"),
        web::DEFAULT_WEB_HTTPS_PORT_HINT.to_string()
    );
}

/// The command surface sends the shared model, so nothing may be lost on the way.
#[test]
fn editor_catalog_converts_to_the_shared_model() {
    for setting in catalog() {
        let expected = serde_json::to_value(&setting).unwrap();
        let path = setting.full_path();
        let shared = ConfigurationSetting::from(setting);
        assert_eq!(shared.full_path(), path);
        assert_eq!(serde_json::to_value(shared).unwrap(), expected);
    }
}
