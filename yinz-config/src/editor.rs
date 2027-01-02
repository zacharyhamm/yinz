//! Configuration palette catalog and targeted overlays. The normal KDL parser validates edits.
use crate::config::{Config, ConfigError, ConfigRead, WriteFailure};
use crate::kdl::OverlayResolution;
use kdl::{KdlDocument, KdlEntry, KdlIdentifier, KdlNode, KdlValue};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use strum::IntoEnumIterator;
use yinz_types::configuration::{ActionPropertyValue, Node, Patch};
use yinz_types::data::InputMode;
use yinz_types::input::options::{
    DEFAULT_DETACHABLE_PANES, DEFAULT_LOCKED_ESCAPE_TIMEOUT, DEFAULT_SCREENSAVER,
    DEFAULT_SCREENSAVER_IDLE_TIMEOUT_SECS, DEFAULT_SERIALIZATION_INTERVAL,
};
use yinz_types::keys::KeyWithModifier;

mod catalog;
mod parked;
pub use catalog::{catalog, Setting};
pub(crate) use parked::Lookup;
use parked::Parked;

pub const EDITS_BLOCK: &str = "configuration_edits";
pub(crate) const KEYBIND_BLOCK_SOURCE: &str = "configuration-editor-source";

pub(crate) fn keybind_block_source(node: &KdlNode) -> Result<Option<KdlNode>, String> {
    let Some(entry) = node.get(KEYBIND_BLOCK_SOURCE) else {
        return Ok(None);
    };
    let invalid = || "Invalid configuration-editor-source on keybind block".to_owned();
    let (name, arguments): (String, Vec<String>) =
        serde_json::from_str(entry.value().as_string().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    let valid = if name == "unbind" {
        node.name().value().parse::<InputMode>().is_ok()
            && node.entries().iter().all(|entry| {
                entry
                    .name()
                    .is_some_and(|name| name.value() == KEYBIND_BLOCK_SOURCE)
            })
            && arguments
                .iter()
                .all(|key| key.parse::<KeyWithModifier>().is_ok())
            && node.children().is_some_and(|children| {
                children
                    .nodes()
                    .iter()
                    .all(|child| child.name().value() == "unbind")
            })
    } else {
        matches!(
            node.name().value(),
            "shared" | "shared_except" | "shared_among"
        ) && matches!(name.as_str(), "shared" | "shared_except" | "shared_among")
            && arguments
                .iter()
                .all(|mode| mode.parse::<InputMode>().is_ok())
    };
    if !valid {
        return Err(invalid());
    }
    let mut source = KdlNode::new(name);
    for argument in arguments {
        source.push(argument);
    }
    Ok(Some(source))
}

/// Materialize the nodes needed to read back an edit. Serializing every
/// palette dominates the cost of an edit, so keep only names unless this
/// batch reads or resets a theme.
pub fn nodes_at(config: &Config, paths: &[Vec<String>]) -> Result<Vec<Node>, String> {
    let mut roots = paths.iter().filter_map(|path| path.first());
    if roots.any(|root| root == "themes") {
        document(config)
    } else {
        inspection_document(config, None, false)
    }
}

pub fn document(config: &Config) -> Result<Vec<Node>, String> {
    let mut config = config.clone();
    config.overlay_tab_plugins = Some(config.overlay_tab_plugin_declarations());
    config.themes = crate::theme::Themes::from_data(
        config
            .themes
            .inner()
            .iter()
            .map(|(name, theme)| {
                let mut theme = theme.clone();
                theme.sourced_from_external_file = false;
                (name.clone(), theme)
            })
            .collect(),
    );
    let keybinds = std::mem::take(&mut config.keybinds);
    let mut document = config.to_kdl(false).map_err(validation_error)?;
    let expanded = crate::kdl::keybinds::to_editor_kdl(&keybinds).map_err(|e| e.to_string())?;
    if let Some(node) = document.get_mut("keybinds") {
        *node = expanded;
    } else {
        document.nodes_mut().push(expanded);
    }
    Ok(document.nodes().iter().map(from_kdl).collect())
}

/// Discovery carries names only; loading one theme keeps inspection bounded for large libraries.
pub fn inspection_document(
    config: &Config,
    theme: Option<&str>,
    effective: bool,
) -> Result<Vec<Node>, String> {
    let mut selected = config.clone();
    selected.themes = crate::theme::Themes::from_data(
        config
            .themes
            .inner()
            .iter()
            .filter(|(name, _)| theme == Some(name.as_str()))
            .map(|(name, theme)| (name.clone(), theme.clone()))
            .collect(),
    );
    let mut nodes = if effective {
        effective_document(&selected)?
    } else {
        document(&selected)?
    };
    let index = nodes
        .iter()
        .position(|node| node.name == "themes")
        .unwrap_or_else(|| {
            nodes.push(Node {
                name: "themes".into(),
                arguments: vec![],
                properties: Default::default(),
                children: vec![],
            });
            nodes.len() - 1
        });
    for name in config
        .themes
        .inner()
        .keys()
        .filter(|name| theme != Some(name.as_str()))
    {
        nodes[index].children.push(Node {
            name: name.clone(),
            arguments: vec![],
            properties: Default::default(),
            children: vec![],
        });
    }
    nodes[index].children.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(nodes)
}

/// Show resolved screen defaults without storing them in the session override layer.
pub fn effective_document(config: &Config) -> Result<Vec<Node>, String> {
    let screen = crate::screen_config::ScreenConfig::from_config(config);
    let mut resolved = config.clone();
    let options = &mut resolved.options;
    options.tab_groups.get_or_insert(screen.tab_groups);
    options.simplified_ui.get_or_insert(screen.simplified_ui);
    options
        .pane_animations
        .get_or_insert(screen.pane_animations);
    options
        .background_opacity
        .get_or_insert(screen.background_opacity);
    options
        .styled_underlines
        .get_or_insert(screen.styled_underlines);
    options
        .osc8_hyperlinks
        .get_or_insert(screen.osc8_hyperlinks);
    options.auto_layout.get_or_insert(screen.auto_layout);
    options.stacked_resize.get_or_insert(screen.stacked_resize);
    options
        .stacked_pane_list
        .get_or_insert(screen.stacked_pane_list);
    options
        .agent_double_escape
        .get_or_insert(screen.agent_double_escape);
    options
        .advanced_mouse_actions
        .get_or_insert(screen.advanced_mouse_actions);
    options
        .mouse_scroll_resize
        .get_or_insert(screen.mouse_scroll_resize);
    options.mouse_hover_effects.get_or_insert(true);
    options
        .mouse_hover_pane_highlight
        .get_or_insert(screen.mouse_hover_effects.pane_highlight);
    options
        .mouse_hover_tips
        .get_or_insert(screen.mouse_hover_effects.tips);
    options
        .mouse_hover_bars
        .get_or_insert(screen.mouse_hover_effects.bars);
    options
        .mouse_hover_plugins
        .get_or_insert(screen.mouse_hover_effects.plugins);
    options
        .focus_follows_mouse
        .get_or_insert(screen.focus_follows_mouse);
    options
        .mouse_click_through
        .get_or_insert(screen.mouse_click_through);
    options
        .context_menu_on_right_click
        .get_or_insert(screen.context_menu_on_right_click);
    options
        .context_menu_override_agent_mouse
        .get_or_insert(screen.context_menu_override_agent_mouse);
    options
        .osc133_command_selection
        .get_or_insert(screen.osc133_command_selection);
    options.copy_on_select.get_or_insert(screen.copy_on_select);
    options
        .support_kitty_keyboard_protocol
        .get_or_insert(screen.support_kitty_keyboard_protocol);
    options
        .dangerously_enable_paste_buffer_read
        .get_or_insert(screen.dangerously_enable_paste_buffer_read);
    options.visual_bell.get_or_insert(screen.visual_bell);
    options
        .session_serialization
        .get_or_insert(screen.session_serialization);
    options
        .serialize_pane_viewport
        .get_or_insert(screen.serialize_pane_viewport);
    options
        .notification_position
        .get_or_insert(screen.notification_position);
    options
        .host_notification_protocol
        .get_or_insert(screen.host_notification_protocol);
    options
        .nested_session_handling
        .get_or_insert(screen.nested_session_handling);
    options
        .max_agent_width
        .get_or_insert(screen.max_agent_width);
    options
        .agent_theme_mapping
        .get_or_insert(screen.agent_theme_mapping);
    options
        .pane_frames
        .get_or_insert(screen.pane_frame_style != yinz_types::input::options::PaneFrameStyle::None);
    options
        .pane_frame_style
        .get_or_insert(screen.pane_frame_style);
    options
        .notification_timeout
        .get_or_insert(screen.notification_timeout_secs);
    options
        .agent_pane_min_columns
        .get_or_insert(yinz_types::input::options::DEFAULT_AGENT_PANE_MIN_COLUMNS);
    options
        .agent_pane_min_rows
        .get_or_insert(yinz_types::input::options::DEFAULT_AGENT_PANE_MIN_ROWS);
    options
        .word_separators
        .get_or_insert(screen.word_separators);
    options
        .mirror_session
        .get_or_insert(screen.session_is_mirrored);
    options.mouse_mode.get_or_insert(true);
    options.default_mode.get_or_insert_with(Default::default);
    options.report_modifier_keys.get_or_insert(false);
    options
        .scroll_buffer_size
        .get_or_insert(yinz_runtime::consts::DEFAULT_SCROLL_BUFFER_SIZE);
    // These have no reader in the screen. The client and the server use the same constants, and
    // take a flag without one as off.
    options.screensaver.get_or_insert(DEFAULT_SCREENSAVER);
    options
        .screensaver_idle_timeout
        .get_or_insert(DEFAULT_SCREENSAVER_IDLE_TIMEOUT_SECS);
    options.disable_splash_screen.get_or_insert(false);
    options
        .detachable_panes
        .get_or_insert(DEFAULT_DETACHABLE_PANES);
    options.disable_session_metadata.get_or_insert(false);
    options.attach_to_session.get_or_insert(false);
    options
        .locked_escape_timeout_ms
        .get_or_insert(DEFAULT_LOCKED_ESCAPE_TIMEOUT);
    options
        .serialization_interval
        .get_or_insert(DEFAULT_SERIALIZATION_INTERVAL);
    options.on_force_close.get_or_insert_with(Default::default);
    options.copy_clipboard.get_or_insert_with(Default::default);
    options
        .default_layout
        .get_or_insert_with(|| crate::layout::DEFAULT_LAYOUT_NAME.into());
    document(&resolved)
}

/// Decimal settings are stored as `f32`. This is the one spelling of such a value: the shortest
/// text that gives the same `f32`, and an integer when nothing follows the point.
pub(crate) fn canonical_decimal(value: f64) -> Option<serde_json::Number> {
    let value: f64 = (value as f32).to_string().parse().ok()?;
    if value.fract() == 0.0 && value.abs() < i64::MAX as f64 {
        Some((value as i64).into())
    } else {
        serde_json::Number::from_f64(value)
    }
}

/// `value` as KDL, or `None` when it has no spelling that reads back.
pub(crate) fn number_to_kdl(value: &serde_json::Number) -> Option<KdlValue> {
    if let Some(value) = value.as_i64() {
        return Some(value.into());
    }
    // An integer past i64 would lose digits as a decimal.
    let value = canonical_decimal(value.as_f64().filter(|_| value.is_f64())?)?;
    value
        .as_i64()
        .map(KdlValue::from)
        .or_else(|| value.as_f64().map(KdlValue::from))
}

pub(crate) fn from_kdl(node: &KdlNode) -> Node {
    fn value(v: &KdlValue) -> Value {
        if let Some(v) = v.as_string() {
            Value::from(v)
        } else if let Some(v) = v.as_bool() {
            Value::from(v)
        } else if let Some(v) = v.as_i64() {
            Value::from(v)
        } else {
            v.as_f64()
                .and_then(canonical_decimal)
                .map_or(Value::Null, Value::Number)
        }
    }
    Node {
        name: node.name().value().into(),
        arguments: node
            .entries()
            .iter()
            .filter(|e| e.name().is_none())
            .map(|e| value(e.value()))
            .collect(),
        properties: node
            .entries()
            .iter()
            .filter_map(|e| e.name().map(|n| (n.value().into(), value(e.value()))))
            .collect(),
        children: node
            .children()
            .map(|c| c.nodes().iter().map(from_kdl).collect())
            .unwrap_or_default(),
    }
}

/// Blocks that the parser wants braces on even when they are empty. A runner's variables and a
/// plugin's options may use the same names, so the position counts.
fn takes_children(ancestors: &[&str], name: &str) -> bool {
    match ancestors {
        [] => matches!(
            name,
            "env"
                | "ui"
                | "web"
                | "terminal"
                | "themes"
                | "plugins"
                | "plugin_runners"
                | "load_plugins"
                | "overlay_tab_plugins"
                | "plugin_text_sizes"
                | "hooks"
                | "keybinds"
                | "context_menu"
                | "macros"
        ),
        ["keybinds"] => name != "unbind",
        ["keybinds", _] => name == "bind",
        ["plugin_runners", _] => name == "env",
        ["terminal"] => name == "remote_background_images",
        _ => false,
    }
}

/// `ancestors` are the names of the nodes that `node` is written below.
pub(crate) fn to_kdl(node: &Node, ancestors: &[&str]) -> Result<KdlNode, String> {
    if ancestors.len() > 32 || node.name.is_empty() {
        return Err("Configuration nesting is too deep or a name is empty".into());
    }
    fn value(v: &Value) -> Result<KdlValue, String> {
        match v {
            Value::String(v) => Ok(v.clone().into()),
            Value::Bool(v) => Ok((*v).into()),
            Value::Number(v) => number_to_kdl(v).ok_or_else(|| "Expected a number in range".into()),
            _ => Err("Expected text, boolean or number".into()),
        }
    }
    let mut result = KdlNode::new(node.name.clone());
    for v in &node.arguments {
        result.push(value(v)?);
    }
    for (k, v) in &node.properties {
        result.insert(k.as_str(), value(v)?);
    }
    quote_node_names(&mut result);
    if !node.children.is_empty() || takes_children(ancestors, &node.name) {
        let mut below = ancestors.to_vec();
        below.push(&node.name);
        let mut children = KdlDocument::new();
        for child in &node.children {
            children.nodes_mut().push(to_kdl(child, &below)?);
        }
        result.set_children(children);
    }
    Ok(result)
}

/// `name` in quotes if the kdl crate writes it in a way that does not read back: without the quotes
/// that it needs, or with `\0`, which is no escape of KDL.
fn quoted_name(name: &KdlIdentifier) -> Option<KdlIdentifier> {
    let value = name.value();
    let number = value
        .strip_prefix(['-', '+'])
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    if !number && !value.contains('\0') && !matches!(value, "true" | "false" | "null") {
        return None;
    }
    let mut quoted = name.clone();
    quoted.set_repr(KdlValue::String(value.to_owned()).to_string());
    Some(quoted)
}

/// Write the names of a node, its properties and its children so that they read back. For a node
/// without formatting of its own: a property that changes loses it.
pub(crate) fn quote_node_names(node: &mut KdlNode) {
    if let Some(name) = quoted_name(node.name()) {
        node.set_name(name);
    }
    for entry in node.entries_mut() {
        if let Some(name) = entry.name().and_then(quoted_name) {
            let ty = entry.ty().cloned();
            *entry = KdlEntry::new_prop(name, entry.value().clone());
            if let Some(ty) = ty {
                entry.set_ty(ty);
            }
        }
    }
    if let Some(children) = node.children_mut() {
        quote_names(children);
    }
}

/// Restore the quotes that formatting a document drops from its names.
pub(crate) fn quote_names(document: &mut KdlDocument) {
    document.nodes_mut().iter_mut().for_each(quote_node_names);
}

/// `child` of the top-level block `root` under the name it is stored by.
pub(crate) fn stored_name<'a>(root: &str, child: &'a str) -> &'a str {
    match (root, child) {
        ("terminal", "font_family") => "font",
        ("terminal", "font_ligatures") => "ligatures",
        _ => child,
    }
}

pub fn node_key(node: &Node) -> String {
    if node.name == "bind" || node.name == "unbind" {
        format!(
            "{}:{}",
            node.name,
            serde_json::to_string(&node.arguments).unwrap_or_default()
        )
    } else {
        node.name.clone()
    }
}

fn normalize_chords(arguments: &mut [Value]) -> Result<(), String> {
    for argument in arguments {
        let chord = argument.as_str().ok_or("Binding keys must be strings")?;
        let key: yinz_types::keys::KeyWithModifier = chord
            .parse()
            .map_err(|e| format!("Invalid key {chord:?}: {e}"))?;
        *argument = Value::String(key.to_keybind_string());
    }
    Ok(())
}

pub fn normalize_path(path: &mut [String]) -> Result<(), String> {
    if let [root, child, ..] = path {
        *child = stored_name(root, child).to_owned();
    }
    if path.first().is_some_and(|root| root == "keybinds") {
        for part in path.iter_mut().skip(2) {
            if let Some((name @ ("bind" | "unbind"), arguments)) = part.split_once(':') {
                let mut arguments: Vec<Value> =
                    serde_json::from_str(arguments).map_err(|e| e.to_string())?;
                normalize_chords(&mut arguments)?;
                *part = format!(
                    "{name}:{}",
                    serde_json::to_string(&arguments).map_err(|e| e.to_string())?
                );
            }
        }
    }
    Ok(())
}

pub fn normalize_patch(patch: &mut Patch) -> Result<(), String> {
    fn normalize_node(node: &mut Node) -> Result<(), String> {
        if matches!(node.name.as_str(), "bind" | "unbind") {
            normalize_chords(&mut node.arguments)?;
        }
        for child in &mut node.children {
            normalize_node(child)?;
        }
        Ok(())
    }
    normalize_path(&mut patch.path)?;
    if let Some(node) = &mut patch.node {
        match patch.path.as_slice() {
            [root] => {
                for child in &mut node.children {
                    child.name = stored_name(root, &child.name).to_owned();
                }
            },
            [root, _] => node.name = stored_name(root, &node.name).to_owned(),
            _ => {},
        }
    }
    if patch.path.first().is_some_and(|root| root == "keybinds")
        && let Some(node) = &mut patch.node
    {
        normalize_node(node)?;
    }
    Ok(())
}

pub fn expand_binding_paths(path: &[String]) -> Result<Vec<Vec<String>>, String> {
    let mut path = path.to_vec();
    normalize_path(&mut path)?;
    if path.len() >= 3
        && path[0] == "keybinds"
        && let Some((name @ ("bind" | "unbind"), arguments)) = path[2].split_once(':')
    {
        let arguments: Vec<Value> = serde_json::from_str(arguments).map_err(|e| e.to_string())?;
        if arguments.len() <= 1 {
            return Ok(vec![path]);
        }
        return arguments
            .into_iter()
            .map(|argument| {
                let mut single = path.clone();
                single[2] = format!("{name}:{}", serde_json::json!([argument]));
                Ok(single)
            })
            .collect();
    }
    Ok(vec![path])
}

pub fn normalize_patches(patches: &[Patch]) -> Result<Vec<Patch>, String> {
    let mut expanded = vec![];
    for patch in patches {
        let mut patch = patch.clone();
        normalize_patch(&mut patch)?;
        if patch.path.len() == 3
            && patch.path[0] == "keybinds"
            && let Some(node) = &patch.node
            && node_key(node) != patch.path[2]
        {
            return Err("Replacement name must match its target".into());
        }
        for path in expand_binding_paths(&patch.path)? {
            let mut single = patch.clone();
            if path.len() == 3
                && path != patch.path
                && let Some(node) = &mut single.node
            {
                let (_, arguments) = path[2].split_once(':').ok_or("Invalid binding path")?;
                node.arguments = serde_json::from_str(arguments).map_err(|e| e.to_string())?;
            }
            single.path = path;
            expanded.push(single);
        }
    }
    Ok(expanded)
}

pub fn patch_document(nodes: &mut Vec<Node>, patch: &Patch) -> Result<(), String> {
    if patch.path.is_empty() || patch.path.len() > 32 {
        return Err("An edit must name a configuration entry".into());
    }
    let mut siblings = nodes;
    for part in &patch.path[..patch.path.len() - 1] {
        if siblings.iter().filter(|n| &node_key(n) == part).count() > 1 {
            return Err("Edit the ordered parent collection instead".into());
        }
        let index = match siblings.iter().position(|n| &node_key(n) == part) {
            Some(index) => index,
            None => {
                siblings.push(Node {
                    name: part.clone(),
                    arguments: vec![],
                    properties: Default::default(),
                    children: vec![],
                });
                siblings.len() - 1
            },
        };
        siblings = &mut siblings[index].children;
    }
    let name = &patch.path[patch.path.len() - 1];
    if siblings.iter().filter(|n| &node_key(n) == name).count() > 1 {
        return Err("Edit the ordered parent collection instead".into());
    }
    if patch.node.as_ref().is_some_and(|n| &node_key(n) != name) {
        return Err("Replacement name must match its target".into());
    }
    let position = siblings
        .iter()
        .position(|n| &node_key(n) == name)
        .unwrap_or(siblings.len());
    siblings.retain(|n| &node_key(n) != name);
    if let Some(node) = &patch.node {
        siblings.insert(position.min(siblings.len()), node.clone());
    }
    Ok(())
}

/// What to tell the user about `error`. A mistake in a file is not in the edit they just made,
/// so the text says where it is.
pub fn validation_error(error: ConfigError) -> String {
    match error {
        ConfigError::KdlError(error) => match error.location() {
            Some((file, Some(line))) => format!("{file}, line {line}: {}", error.error_message),
            Some((file, None)) => format!("{file}: {}", error.error_message),
            None => error.error_message,
        },
        other => other.to_string(),
    }
}

/// Apply `patches` with no layout dir but a configured one. For a session, use [`apply_in`].
pub fn apply(config: &Config, patches: &[Patch]) -> Result<Config, String> {
    apply_in(config, patches, None)
}

/// Apply `patches`, whose actions find layouts in `layout_dir` when the options configure no
/// other one. Entries that no patch changes keep the layouts they have.
pub fn apply_in(
    config: &Config,
    patches: &[Patch],
    layout_dir: Option<&std::path::Path>,
) -> Result<Config, String> {
    apply_looking_up(
        config,
        patches,
        Lookup {
            layout_dir,
            source: None,
        },
    )
}

/// Like [`apply_in`], for patches that were already read into `source`: a binding or menu item
/// that a patch sets as a whole takes its actions from there, so that its layouts are read once.
pub fn apply_from(
    config: &Config,
    patches: &[Patch],
    layout_dir: Option<&std::path::Path>,
    source: &Config,
) -> Result<Config, String> {
    apply_looking_up(
        config,
        patches,
        Lookup {
            layout_dir,
            source: Some(source),
        },
    )
}

fn apply_looking_up(
    config: &Config,
    patches: &[Patch],
    lookup: Lookup<'_>,
) -> Result<Config, String> {
    apply_with(
        config,
        patches,
        ConfigRead::Ordinary,
        OverlayResolution::Immediate,
        lookup,
        |message| ConfigError::new_kdl_error(message, 0, 0),
    )
    .map_err(validation_error)
}

/// The part of a configuration that an edit path starts in.
#[derive(Clone, Copy, PartialEq)]
enum Root {
    Themes,
    Keybinds,
    Plugins,
    PluginRunners,
    LoadPlugins,
    OverlayTabPlugins,
    PluginTextSizes,
    Hooks,
    ContextMenu,
    Macros,
    Env,
    Ui,
    Web,
    Terminal,
    Options,
}

impl Root {
    const BLOCKS: &[(&str, Self)] = &[
        ("themes", Self::Themes),
        ("keybinds", Self::Keybinds),
        ("plugins", Self::Plugins),
        ("plugin_runners", Self::PluginRunners),
        ("load_plugins", Self::LoadPlugins),
        ("overlay_tab_plugins", Self::OverlayTabPlugins),
        ("plugin_text_sizes", Self::PluginTextSizes),
        ("hooks", Self::Hooks),
        ("context_menu", Self::ContextMenu),
        (crate::macros::SECTION, Self::Macros),
        ("env", Self::Env),
        ("ui", Self::Ui),
        ("web", Self::Web),
        ("terminal", Self::Terminal),
    ];

    fn names() -> impl Iterator<Item = (&'static str, Self)> {
        Self::BLOCKS
            .iter()
            .copied()
            .chain(catalog::option_names().map(|name| (name, Self::Options)))
    }

    fn named(name: &str) -> Option<Self> {
        Self::names().find_map(|(key, root)| (key == name).then_some(root))
    }
}

pub(crate) fn unknown_settings(document: &KdlDocument) -> Vec<String> {
    let mut seen = HashSet::new();
    document
        .nodes()
        .iter()
        .map(|node| node.name().value())
        .filter(|&name| name != EDITS_BLOCK && Root::named(name).is_none() && seen.insert(name))
        .map(|name| {
            let length = name.chars().count();
            let limit = if length < 6 { 1 } else { 2 };
            let suggestion = Root::names()
                .map(|(key, _)| key)
                .chain([EDITS_BLOCK])
                .filter(|key| key.len().abs_diff(length) <= limit)
                .map(|key| (strsim::osa_distance(name, key), key))
                .min()
                .filter(|&(distance, _)| distance <= limit);
            match suggestion {
                Some((_, key)) => format!("{name:?} (did you mean {key:?}?)"),
                None => format!("{name:?}"),
            }
        })
        .collect()
}

/// The normalized `patches` split into those that can apply and those inside a theme that is not
/// there while the theme directory has files that did not load. One of them probably defines the
/// theme, so the edit has to wait for its repair: a theme made from the edited value alone would
/// be incomplete, or would hide that the real one is missing.
fn split_held_edits(config: &Config, patches: Vec<Patch>) -> (Vec<Patch>, Vec<Patch>) {
    if config.skipped_themes.is_empty() {
        return (patches, vec![]);
    }
    let builtins = crate::assets::get_default_themes();
    let mut defined = HashSet::new();
    let (mut ready, mut held) = (vec![], vec![]);
    for patch in patches {
        if patch.path.first().is_none_or(|root| root != "themes") {
            ready.push(patch);
            continue;
        }
        match (patch.path.as_slice(), &patch.node) {
            ([_], Some(node)) => defined.extend(node.children.iter().map(node_key)),
            ([_, name], Some(_)) => {
                defined.insert(name.clone());
            },
            ([_, name, _, ..], _)
                if !defined.contains(name)
                    && config.themes.get_theme(name).is_none()
                    && builtins.get_theme(name).is_none() =>
            {
                held.push(patch);
                continue;
            },
            _ => {},
        }
        ready.push(patch);
    }
    (ready, held)
}

/// The themes in `held`, each with the broken file that probably defines it.
fn describe_held(config: &Config, held: &[Patch]) -> Vec<String> {
    let names: std::collections::BTreeSet<_> = held.iter().map(|patch| &patch.path[1]).collect();
    names
        .into_iter()
        .filter_map(|name| {
            let file = config.skipped_theme(name)?;
            Some(format!("theme `{name}`: {}", file.message))
        })
        .collect()
}

/// The themes whose edits in the drop-in `source` have no effect in `config` for now.
pub(crate) fn held_themes_in(config: &Config, source: &str) -> Vec<String> {
    describe_held(config, &split_held_edits(config, patches_in(source)).1)
}

/// The edits block of `source`. Text that does not parse has none; its own reader reports it.
fn patches_in(source: &str) -> Vec<Patch> {
    source
        .parse::<KdlDocument>()
        .ok()
        .and_then(|document| patches_from_kdl(document.get(EDITS_BLOCK)?).ok())
        .unwrap_or_default()
}

/// [`refuse_held_edits`] for the edits block of a submitted fragment.
pub fn refuse_held_fragment(config: &Config, fragment: &str) -> Result<(), String> {
    refuse_held_edits(config, &patches_in(fragment))
}

/// Only edits that are already saved wait for a broken theme file. Refuse a new one, unless it
/// takes a saved edit back.
pub fn refuse_held_edits(config: &Config, patches: &[Patch]) -> Result<(), String> {
    let patches = normalize_patches(patches)?;
    let (_, mut held) = split_held_edits(config, patches);
    held.retain(|patch| !patch.reset);
    if held.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Cannot edit a theme that did not load. Repair its file, then retry. {}",
        describe_held(config, &held).join("; ")
    ))
}

pub(crate) fn apply_with(
    config: &Config,
    patches: &[Patch],
    mode: ConfigRead,
    overlays: OverlayResolution,
    lookup: Lookup<'_>,
    invalid: impl Fn(String) -> ConfigError,
) -> Result<Config, ConfigError> {
    let patches = normalize_patches(patches).map_err(&invalid)?;
    let (patches, _) = split_held_edits(config, patches);
    let mut result = config.clone();
    let roots: std::collections::BTreeSet<_> = patches
        .iter()
        .map(|p| {
            p.path
                .first()
                .cloned()
                .ok_or_else(|| invalid("Missing edit target".into()))
        })
        .collect::<Result<_, _>>()?;
    let mut roots: Vec<_> = roots.into_iter().collect();
    // Actions name plugins, and find their layouts with the options.
    roots.sort_by_key(|root| match root.as_str() {
        "plugins" => 0,
        "keybinds" | "context_menu" | crate::macros::SECTION => 2,
        _ => 1,
    });
    for root in roots {
        let mut section = Config {
            options: result.options.clone(),
            plugins: result.plugins.clone(),
            ..Default::default()
        };
        let kind = Root::named(&root)
            .ok_or_else(|| invalid(format!("Unknown configuration section: {root}")))?;
        match kind {
            Root::Themes => section.themes = config.themes.clone(),
            Root::Keybinds => section.keybinds = config.keybinds.clone(),
            Root::Plugins => section.plugins = config.plugins.clone(),
            Root::PluginRunners => section.plugin_runners = config.plugin_runners.clone(),
            Root::LoadPlugins => {
                section.background_plugins = config.background_plugins.clone();
                section.background_plugins_cleared = config.background_plugins_cleared;
            },
            Root::OverlayTabPlugins => {
                section.overlay_tab_plugins = config.overlay_tab_plugins.clone()
            },
            Root::PluginTextSizes => section.plugin_text_sizes = config.plugin_text_sizes.clone(),
            Root::Hooks => section.hooks = config.hooks.clone(),
            Root::ContextMenu => section.context_menu = config.context_menu.clone(),
            Root::Macros => section.macros = config.macros.clone(),
            Root::Env => section.env = config.env.clone(),
            Root::Ui => section.ui = config.ui,
            Root::Web => section.web = config.web.clone(),
            Root::Terminal => section.terminal = config.terminal.clone(),
            Root::Options => {},
        }
        if root == "themes" {
            let all = patches.iter().any(|p| p.path == [root.clone()]);
            if !all {
                let names: std::collections::BTreeSet<_> = patches
                    .iter()
                    .filter(|p| p.path.first() == Some(&root))
                    .filter_map(|p| p.path.get(1))
                    .collect();
                let builtins = crate::assets::get_default_themes();
                section.themes = crate::theme::Themes::from_data(
                    names
                        .into_iter()
                        .filter_map(|name| {
                            config
                                .themes
                                .get_theme(name)
                                .or_else(|| builtins.get_theme(name))
                                .map(|theme| (name.clone(), theme.clone()))
                        })
                        .collect(),
                );
            }
        }
        let parked = Parked::park(&mut section, &patches);
        let original = document(&section).map_err(&invalid)?;
        let mut nodes = original.clone();
        for patch in patches.iter().filter(|p| p.path.first() == Some(&root)) {
            if patch.reset {
                let restored = Patch {
                    path: patch.path.clone(),
                    node: find_node(&original, &patch.path).cloned(),
                    reset: false,
                };
                patch_document(&mut nodes, &restored).map_err(&invalid)?;
            } else {
                patch_document(&mut nodes, patch).map_err(&invalid)?;
            }
        }
        let mut document = KdlDocument::new();
        for node in &nodes {
            if root != "overlay_tab_plugins" && node.name == "overlay_tab_plugins" {
                continue;
            }
            document
                .nodes_mut()
                .push(to_kdl(node, &[]).map_err(&invalid)?);
        }
        // Validate overlay aliases against the completed batch, after all sections have applied.
        let base = (root != "overlay_tab_plugins").then(|| Config {
            overlay_tab_plugins: Some(vec![]),
            ..Default::default()
        });
        let mut parsed = Config::parse_config_layer(
            &document.to_string(),
            base,
            mode,
            lookup.layout_dir,
            overlays,
        )
        .map_err(|error| {
            if mode != ConfigRead::Ordinary && matches!(error, ConfigError::IoPath(..)) {
                error
            } else {
                invalid(validation_error(error))
            }
        })?
        .config;
        parked.restore(&mut parsed, lookup.source);
        match kind {
            Root::Themes => {
                if patches.iter().any(|p| p.path == [root.clone()]) {
                    result.themes = parsed.themes;
                } else {
                    let touched: std::collections::BTreeSet<_> = patches
                        .iter()
                        .filter(|p| p.path.first() == Some(&root))
                        .filter_map(|p| p.path.get(1))
                        .collect();
                    let mut themes = result.themes.inner().clone();
                    for name in touched {
                        themes.remove(name);
                    }
                    result.themes = crate::theme::Themes::from_data(themes).merge(parsed.themes);
                }
            },
            Root::Keybinds => result.keybinds = parsed.keybinds,
            Root::Plugins => result.plugins = parsed.plugins,
            Root::PluginRunners => result.plugin_runners = parsed.plugin_runners,
            Root::LoadPlugins => {
                result.background_plugins = parsed.background_plugins;
                result.background_plugins_cleared = parsed.background_plugins_cleared;
            },
            Root::OverlayTabPlugins => result.overlay_tab_plugins = parsed.overlay_tab_plugins,
            Root::PluginTextSizes => result.plugin_text_sizes = parsed.plugin_text_sizes,
            Root::Hooks => result.hooks = parsed.hooks,
            Root::ContextMenu => result.context_menu = parsed.context_menu,
            Root::Macros => result.macros = parsed.macros,
            Root::Env => result.env = parsed.env,
            Root::Ui => result.ui = parsed.ui,
            Root::Web => result.web = parsed.web,
            Root::Terminal => result.terminal = parsed.terminal,
            Root::Options => result.options = parsed.options,
        }
    }
    if matches!(overlays, OverlayResolution::Immediate) {
        result.resolved_overlay_tab_plugins().map_err(invalid)?;
    }
    Ok(result)
}

pub fn edits_themes(source: &str) -> bool {
    source
        .parse::<KdlDocument>()
        .ok()
        .and_then(|document| {
            document.get(EDITS_BLOCK).map(|block| {
                block.children().is_some_and(|children| {
                    children.nodes().iter().any(|node| {
                        node.get(0).and_then(|entry| entry.value().as_string()) == Some("themes")
                    })
                })
            })
        })
        .unwrap_or(false)
}

pub fn patches_from_kdl(node: &KdlNode) -> Result<Vec<Patch>, ConfigError> {
    let parse = || -> Result<Vec<Patch>, String> {
        node.children()
            .into_iter()
            .flat_map(|d| d.nodes())
            .map(|edit| {
                let path = edit
                    .entries()
                    .iter()
                    .map(|e| {
                        e.value()
                            .as_string()
                            .map(str::to_owned)
                            .ok_or_else(|| "Edit paths must be strings".to_owned())
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let children = edit.children().map(|c| c.nodes()).unwrap_or_default();
                let node = match (edit.name().value(), children) {
                    ("set", [node]) => Some(from_kdl(node)),
                    ("remove" | "reset", []) => None,
                    _ => {
                        return Err("Expected set with one child, or remove without children".into())
                    },
                };
                Ok(Patch {
                    path,
                    node,
                    reset: edit.name().value() == "reset",
                })
            })
            .collect()
    };
    parse()
        .and_then(|patches| normalize_patches(&patches))
        .map_err(|e| ConfigError::new_kdl_error(e, node.span().offset(), node.span().len()))
}

pub fn patches_to_kdl(patches: &[Patch]) -> Result<KdlNode, String> {
    let mut block = KdlNode::new(EDITS_BLOCK);
    let mut children = KdlDocument::new();
    for patch in normalize_patches(patches)? {
        let mut edit = KdlNode::new(if patch.reset {
            "reset"
        } else if patch.node.is_some() {
            "set"
        } else {
            "remove"
        });
        for part in &patch.path {
            edit.push(part.clone());
        }
        if let Some(node) = &patch.node {
            let ancestors: Vec<&str> = patch
                .path
                .iter()
                .take(patch.path.len().saturating_sub(1))
                .map(String::as_str)
                .collect();
            edit.ensure_children()
                .nodes_mut()
                .push(to_kdl(node, &ancestors)?);
        }
        children.nodes_mut().push(edit);
    }
    block.set_children(children);
    Ok(block)
}

pub(crate) fn reconcile_legacy_keybinds(
    edits: &KdlNode,
    incoming: &KdlNode,
) -> Result<KdlNode, String> {
    let mut edits = patches_from_kdl(edits).map_err(validation_error)?;
    let root = from_kdl(incoming);
    let mut updates = vec![];
    if root.properties.get("clear-defaults") == Some(&Value::Bool(true)) {
        updates.push(Patch {
            path: vec!["keybinds".into()],
            node: Some(root),
            reset: false,
        });
    } else {
        for block in expanded_keybind_blocks(&root)? {
            let path = vec!["keybinds".into(), block.name.clone()];
            if block.properties.get("clear-defaults") == Some(&Value::Bool(true)) {
                updates.push(Patch {
                    path: path.clone(),
                    node: Some(Node {
                        children: vec![],
                        ..block.clone()
                    }),
                    reset: false,
                });
            }
            for binding in &block.children {
                legacy_binding_updates(&mut updates, &path, binding)?;
            }
        }
    }

    for update in updates {
        edits.retain(|old| !old.path.starts_with(&update.path));
        // A parent edit would mask the legacy fragment, so override only its touched entry.
        if edits.iter().any(|old| update.path.starts_with(&old.path)) {
            edits.push(update);
        }
    }
    patches_to_kdl(&edits)
}

/// The keys that the lines of a mode or shared block bind or unbind. `None` if the loader rejects
/// one of the lines that name keys.
pub(crate) fn keybind_block_keys(block: &KdlNode) -> Option<HashSet<KeyWithModifier>> {
    block
        .children()
        .into_iter()
        .flat_map(|children| children.nodes())
        .flat_map(|line| {
            let is_binding = matches!(line.name().value(), "bind" | "unbind");
            let keys = line.entries().iter().map(binding_key);
            keys.map(move |key| key.filter(|_| is_binding))
        })
        .collect()
}

/// Take `keys` out of the lines of a mode or shared block. A line keeps its other keys, and one
/// without any left goes. A block that the loader rejects stays as it is. Returns whether the block
/// still does anything.
pub(crate) fn keep_other_keys(block: &mut KdlNode, keys: &HashSet<KeyWithModifier>) -> bool {
    if keybind_block_keys(block).is_some_and(|named| !named.is_disjoint(keys))
        && let Some(lines) = block.children_mut()
    {
        lines.nodes_mut().retain_mut(|line| {
            let named_keys = !line.entries().is_empty();
            line.entries_mut()
                .retain(|entry| binding_key(entry).is_none_or(|key| !keys.contains(&key)));
            !named_keys || !line.entries().is_empty()
        });
    }
    let clears_defaults = block.get("clear-defaults").map(KdlEntry::value);
    clears_defaults == Some(&KdlValue::Bool(true))
        || block.children().is_some_and(|c| !c.nodes().is_empty())
}

fn binding_key(entry: &KdlEntry) -> Option<KeyWithModifier> {
    entry.value().as_string()?.parse().ok()
}

/// Whether a mode or shared block applies to `mode`. A global unbind is neither.
fn keybind_block_covers(block: &KdlNode, mode: InputMode) -> bool {
    let is_mode = |name: &str| name.parse::<InputMode>().ok() == Some(mode);
    let is_listed = || {
        block
            .entries()
            .iter()
            .filter(|entry| entry.name().is_none())
            .any(|entry| entry.value().as_string().is_some_and(is_mode))
    };
    match block.name().value() {
        "shared_among" => is_listed(),
        "shared" | "shared_except" => !is_listed(),
        name => is_mode(name),
    }
}

/// A global unbind as one block for each mode, so that a change can reach some of the modes. The
/// blocks also apply after all others. They keep the identity of the line, so that saving it again
/// replaces them.
fn split_global_unbind(unbind: &KdlNode) -> Result<Vec<(InputMode, KdlNode)>, String> {
    let arguments: Vec<_> = unbind
        .entries()
        .iter()
        .filter(|entry| entry.name().is_none())
        .filter_map(|entry| entry.value().as_string())
        .collect();
    let source = serde_json::to_string(&("unbind", arguments)).map_err(|e| e.to_string())?;
    Ok(InputMode::iter()
        .map(|mode| {
            let mut block = KdlNode::new(format!("{mode:?}").to_lowercase());
            block.insert(KEYBIND_BLOCK_SOURCE, source.clone());
            block.ensure_children().nodes_mut().push(unbind.clone());
            (mode, block)
        })
        .collect())
}

/// Take the keys that `block` binds out of the `saved` global unbinds, in the modes it applies to.
/// The loader applies global unbinds last, so `block` could not bind these keys otherwise. The
/// older bindings that such an unbind ended go as well, because they would return without it.
pub(crate) fn lift_global_unbinds(saved: &mut Vec<KdlNode>, block: &KdlNode) {
    // The loader rejects an invalid block before writing.
    if keybind_block_keys(block).is_none() {
        return;
    }
    let bound: HashSet<_> = block
        .children()
        .into_iter()
        .flat_map(|lines| lines.nodes())
        .filter(|line| line.name().value() == "bind")
        .flat_map(|line| line.entries())
        .filter_map(binding_key)
        .collect();
    let names_a_bound_key = |line: &KdlNode| {
        let mut keys = line.entries().iter().filter_map(binding_key);
        keys.any(|key| bound.contains(&key))
    };
    *saved = std::mem::take(saved)
        .into_iter()
        .flat_map(|old| {
            let is_split = old.name().value() == "unbind" && names_a_bound_key(&old);
            match is_split.then(|| split_global_unbind(&old)) {
                Some(Ok(blocks)) => blocks.into_iter().map(|(_, block)| block).collect(),
                _ => vec![old],
            }
        })
        .collect();
    for mode in InputMode::iter().filter(|mode| keybind_block_covers(block, *mode)) {
        let is_of_mode = |old: &KdlNode| old.name().value().parse::<InputMode>().ok() == Some(mode);
        let lifted: HashSet<_> = saved
            .iter()
            .filter(|old| is_of_mode(old) && is_split_global_unbind(old))
            .filter_map(keybind_block_keys)
            .flatten()
            .filter(|key| bound.contains(key))
            .collect();
        if !lifted.is_empty() {
            saved.retain_mut(|old| !is_of_mode(old) || keep_other_keys(old, &lifted));
        }
    }
}

fn is_split_global_unbind(block: &KdlNode) -> bool {
    matches!(keybind_block_source(block), Ok(Some(source)) if source.name().value() == "unbind")
}

fn expanded_keybind_blocks(root: &Node) -> Result<Vec<Node>, String> {
    let mut blocks = vec![];
    // Generated global unbinds retain their precedence over ordinary mode blocks.
    for phase in 0..3 {
        for block in &root.children {
            let is_shared = matches!(
                block.name.as_str(),
                "shared" | "shared_among" | "shared_except"
            );
            let generated_global = keybind_block_source(&to_kdl(block, &["keybinds"])?)?
                .is_some_and(|source| source.name().value() == "unbind");
            let block_phase = if generated_global {
                2
            } else if is_shared {
                0
            } else {
                1
            };
            if block_phase != phase || block.name == "unbind" {
                continue;
            }
            for mode in InputMode::iter() {
                let listed = block.arguments.iter().any(|value| {
                    value
                        .as_str()
                        .and_then(|name| name.parse::<InputMode>().ok())
                        == Some(mode)
                });
                let applies = match block.name.as_str() {
                    "shared_among" => listed,
                    "shared" | "shared_except" => !listed,
                    _ => block.name.parse::<InputMode>().ok() == Some(mode),
                };
                if !applies {
                    continue;
                }
                let mut expanded = block.clone();
                expanded.name = format!("{mode:?}").to_lowercase();
                expanded.arguments.clear();
                expanded.properties.remove(KEYBIND_BLOCK_SOURCE);
                if is_shared {
                    // The parser ignores clear-defaults on shared blocks.
                    expanded.properties.remove("clear-defaults");
                }
                expanded.children.clear();
                for kind in ["bind", "unbind"] {
                    for binding in block.children.iter().filter(|child| child.name == kind) {
                        expanded.children.extend(single_key_bindings(binding)?);
                    }
                }
                blocks.push(expanded);
            }
        }
    }
    for unbind in root.children.iter().filter(|child| child.name == "unbind") {
        for mode in InputMode::iter() {
            blocks.push(Node {
                name: format!("{mode:?}").to_lowercase(),
                arguments: vec![],
                properties: Default::default(),
                children: single_key_bindings(unbind)?,
            });
        }
    }
    Ok(blocks)
}

fn single_key_bindings(binding: &Node) -> Result<Vec<Node>, String> {
    let mut arguments = binding.arguments.clone();
    normalize_chords(&mut arguments)?;
    Ok(arguments
        .into_iter()
        .map(|argument| Node {
            arguments: vec![argument],
            ..binding.clone()
        })
        .collect())
}

fn legacy_binding_updates(
    updates: &mut Vec<Patch>,
    parent: &[String],
    binding: &Node,
) -> Result<(), String> {
    for mut node in single_key_bindings(binding)? {
        node.name = "bind".into();
        let mut path = parent.to_vec();
        path.push(node_key(&node));
        updates.push(Patch {
            path,
            node: (binding.name == "bind").then_some(node),
            reset: false,
        });
    }
    Ok(())
}

/// One binding that differs between two keymaps: `actions` is what the key now does, or
/// `None` when it is unbound.
#[derive(Clone, Debug, PartialEq)]
pub struct KeybindingChange {
    pub mode: yinz_types::data::InputMode,
    pub key: yinz_types::keys::KeyWithModifier,
    pub actions: Option<Vec<yinz_types::input::actions::Action>>,
}

/// The bindings that turn `saved` into `target`, sorted by mode and key. A mode missing from
/// either keymap has no bindings.
pub fn keybinding_changes(
    saved: &yinz_types::input::keybinds::Keybinds,
    target: &yinz_types::input::keybinds::Keybinds,
) -> Vec<KeybindingChange> {
    use std::collections::{BTreeMap, BTreeSet};
    let modes: BTreeSet<_> = saved.0.keys().chain(target.0.keys()).copied().collect();
    let mut changes = vec![];
    for mode in modes {
        let empty = Default::default();
        let before = saved.0.get(&mode).unwrap_or(&empty);
        let after = target.0.get(&mode).unwrap_or(&empty);
        let keys: BTreeMap<_, _> = before
            .keys()
            .chain(after.keys())
            .map(|key| (key.clone(), (before.get(key), after.get(key))))
            .collect();
        for (key, (before, after)) in keys {
            if before != after {
                changes.push(KeybindingChange {
                    mode,
                    key,
                    actions: after.cloned(),
                });
            }
        }
    }
    changes
}

/// Per-binding patches for `changes`: setting `keybinds <mode> bind:["<key>"]` replaces only
/// that binding, so a later save in the same mode keeps the earlier ones, and removing it
/// unbinds a default. An action without a config spelling is an error naming its binding.
pub fn keybinding_patches(changes: &[KeybindingChange]) -> Result<Vec<Patch>, String> {
    changes
        .iter()
        .map(|change| {
            let mode = format!("{:?}", change.mode).to_lowercase();
            let key = change.key.to_keybind_string();
            let node = match &change.actions {
                Some(actions) => {
                    let bindings = crate::kdl::keybinds::serialize_mode_keybinds(
                        &std::collections::BTreeSet::from([change.mode]),
                        [(&change.key, actions.as_slice())],
                        crate::kdl::action_layout::LayoutNotes::None,
                    )
                    .map_err(|e| e.to_string())?;
                    let node = bindings
                        .nodes()
                        .first()
                        .ok_or_else(|| format!("keybinding `{key}` in {mode} mode is empty"))?;
                    Some(from_kdl(node))
                },
                None => None,
            };
            let path = vec![
                "keybinds".to_owned(),
                mode,
                format!(
                    "bind:{}",
                    serde_json::to_string(&[&key]).map_err(|e| e.to_string())?
                ),
            ];
            Ok(Patch {
                path,
                node,
                reset: false,
            })
        })
        .collect()
}

/// The `configuration_edits` fragment that records `changes`. See [`keybinding_patches`].
pub fn keybinding_edits(changes: &[KeybindingChange]) -> Result<String, String> {
    Ok(patches_to_kdl(&keybinding_patches(changes)?)?.to_string())
}

#[cfg(test)]
#[path = "unit/editor.rs"]
mod tests;

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Disk {
    pub overlay: std::path::PathBuf,
    pub files: std::collections::BTreeMap<std::path::PathBuf, Option<String>>,
    primary: Option<std::path::PathBuf>,
    /// The default layout, which can set options too. `None` if it cannot be read, which
    /// [`Self::preview`] reports.
    layout: Option<crate::layout::StringifiedLayout>,
    theme_files: BTreeMap<std::path::PathBuf, String>,
    layout_actions: Vec<String>,
    plugin_locations: Vec<String>,
}

/// NewTab can inherit its name and focus, and SwitchSession can resolve a
/// builtin name to a file. Keep their editor spellings in binding and menu order.
fn layout_actions(config: &Config) -> Vec<String> {
    use yinz_types::input::actions::Action;
    let bindings = config
        .keybinds
        .0
        .iter()
        .flat_map(|(mode, keys)| {
            keys.iter()
                .map(move |(key, actions)| ((mode, key), actions))
        })
        .collect::<BTreeMap<_, _>>();
    let menus = config.context_menu.items().iter().map(|item| &item.actions);
    bindings
        .into_values()
        .chain(menus)
        .flatten()
        .filter(|action| {
            matches!(
                action,
                Action::NewTab { .. }
                    | Action::SwitchSession {
                        layout: Some(_),
                        ..
                    }
            )
        })
        .map(|action| match crate::kdl::action::to_kdl(action) {
            Ok(node) => node.to_string(),
            Err(_) => format!("{action:?}"),
        })
        .collect()
}

/// Relative file selectors switch between plugin-directory fallback and an
/// absolute URL as files appear and disappear, even on an unchanged live Config.
pub fn relative_plugin_locations(config: &Config) -> Vec<String> {
    use yinz_types::input::{actions::Action, layout::RunPluginOrAlias};

    let bindings = config.keybinds.0.values().flat_map(|keys| keys.values());
    let menus = config.context_menu.items().iter().map(|item| &item.actions);
    let launches = bindings
        .chain(menus)
        .flatten()
        .filter_map(|action| match action {
            Action::LaunchPlugin { plugin, .. } | Action::LaunchOrFocusPlugin { plugin, .. } => {
                Some(plugin)
            },
            _ => None,
        });
    let direct = config
        .background_plugins
        .iter()
        .chain(config.hooks.inner().values())
        .chain(launches)
        .filter_map(|entry| match entry {
            RunPluginOrAlias::RunPlugin(plugin) => Some(plugin),
            RunPluginOrAlias::Alias(_) => None,
        });
    let mut locations: Vec<_> = config
        .plugins
        .aliases
        .values()
        .chain(direct)
        .filter(|plugin| plugin.relative_path.is_some())
        .map(|plugin| plugin.location_for_serialization())
        .collect();
    // Key bindings live in hash maps.
    locations.sort_unstable();
    locations
}

fn disk_failure(
    mode: ConfigRead,
    phase: &'static str,
    path: &std::path::Path,
    error: ConfigError,
) -> WriteFailure {
    match mode {
        ConfigRead::Ordinary => WriteFailure::validation(phase, path, validation_error(error)),
        _ => WriteFailure::config(phase, path, error),
    }
}

impl Disk {
    /// Read the configuration files of `config_dir`, else of the first existing conventional
    /// config dir `search` finds.
    pub fn read(
        config_path: Option<&std::path::Path>,
        config_dir: Option<&std::path::Path>,
        search: &yinz_runtime::ConfigSearch,
    ) -> Result<Self, String> {
        let dir = crate::config::resolve_config_dir(config_dir, search);
        Self::read_with(config_path, dir.as_deref(), ConfigRead::Ordinary)
            .map_err(|e| e.to_string())
    }

    /// `config_dir` is already resolved; `None` means there is no config dir.
    pub(crate) fn read_with(
        config_path: Option<&std::path::Path>,
        config_dir: Option<&std::path::Path>,
        mode: ConfigRead,
    ) -> Result<Self, WriteFailure> {
        let read = mode.reader();
        let unavailable =
            |why| WriteFailure::validation("directory", std::path::Path::new(""), why);
        let dir = config_dir
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| unavailable("No configuration directory is available"))?;
        let overlay = yinz_runtime::home::get_config_overlay_dir(Some(dir.clone()))
            .ok_or_else(|| unavailable("No overlay directory"))?;
        let primary = Some(
            config_path
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| dir.join(crate::config::DEFAULT_CONFIG_FILE_NAME)),
        );
        let mut paths = vec![overlay.join(crate::config::MANAGED_CONFIG_FILE_NAME)];
        if let Some(path) = &primary {
            paths.push(path.clone());
        }
        match std::fs::read_dir(&overlay) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry
                        .map_err(|e| WriteFailure::input("read", &overlay, e))?
                        .path();
                    if path.extension().and_then(|v| v.to_str()) == Some("kdl") {
                        paths.push(path);
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(e) => return Err(WriteFailure::input("read", &overlay, e)),
        }
        let mut files = std::collections::BTreeMap::new();
        for path in paths {
            let text = match read(&path) {
                Ok(text) => Some(text),
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && config_path != Some(path.as_path()) =>
                {
                    None
                },
                Err(e) => return Err(WriteFailure::input("read", &path, e)),
            };
            files.insert(path, text);
        }
        let mut disk = Self {
            overlay,
            files,
            primary,
            layout: None,
            theme_files: BTreeMap::new(),
            layout_actions: Vec::new(),
            plugin_locations: Vec::new(),
        };
        // A drop-in can depend on a theme from the primary directory even after a
        // previous drop-in switched directories. Replay the same captured layers as
        // preview before choosing the layout or collecting layout-backed actions.
        let primary = disk.primary_config(mode)?;
        let primary_themes = primary.options.theme_dir.clone();
        let configured = match disk.overlays(primary, &[], &[], mode) {
            Ok((_, config, _)) => config,
            // Keep malformed files available for diagnostics and reset previews.
            // No successful inspection can have this disk's absent layout.
            Err(error) if error.kind == crate::config::WriteFailureKind::Validation => {
                return Ok(disk);
            },
            Err(error) => return Err(error),
        };
        let layout_dir = crate::config::configured_layout_dir(None, &configured, Some(dir.clone()));
        let layout = crate::layout::stringified_from_path_or_default_with(
            configured.options.default_layout.as_ref(),
            layout_dir.clone(),
            mode,
        )
        .ok();
        let configured = match &layout {
            Some((path, source, _)) => {
                Config::from_kdl_with(source, Some(configured), mode, layout_dir.as_deref())
                    .map_err(|error| {
                        disk_failure(mode, "layout", std::path::Path::new(path), error)
                    })?
            },
            None => configured,
        };
        disk.layout = layout;
        disk.layout_actions = layout_actions(&configured);
        disk.plugin_locations = relative_plugin_locations(&configured);
        // Preview merges external themes before the overlays and again after the layout.
        let default_dir = dir.join("themes");
        let directories = [
            primary_themes.as_ref(),
            configured.options.theme_dir.as_ref(),
        ];
        for theme_dir in directories
            .into_iter()
            .map(|path| path.unwrap_or(&default_dir))
            .collect::<std::collections::BTreeSet<_>>()
        {
            match std::fs::read_dir(theme_dir) {
                Ok(entries) => {
                    for entry in entries {
                        let path = entry
                            .map_err(|e| WriteFailure::input("read", theme_dir, e))?
                            .path();
                        if path.extension().and_then(|v| v.to_str()) == Some("kdl") {
                            let source = match ConfigRead::Checked.reader()(&path) {
                                Ok(source) => source,
                                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                                    "// not UTF-8 text".to_owned()
                                },
                                Err(e) => return Err(WriteFailure::input("read", &path, e)),
                            };
                            disk.theme_files.insert(path, source);
                        }
                    }
                },
                // An explicit directory is required even if its path
                // coincides with the optional default directory.
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && !directories.contains(&Some(theme_dir)) => {},
                Err(e) => {
                    return Err(WriteFailure::config(
                        "themes",
                        theme_dir,
                        ConfigError::ThemeDirectory(e, theme_dir.clone()),
                    ))
                },
            }
        }
        Ok(disk)
    }

    /// [`managed_paths`] of the file that permanent edits are written to.
    pub fn managed(&self) -> Result<Vec<Vec<String>>, String> {
        let path = self.overlay.join(crate::config::MANAGED_CONFIG_FILE_NAME);
        match self.files.get(&path) {
            Some(Some(source)) => {
                managed_paths(source).map_err(|e| format!("{}: {e}", path.display()))
            },
            _ => Ok(vec![]),
        }
    }

    pub fn preview(
        &self,
        patches: &[Patch],
        reset: &[Vec<String>],
    ) -> Result<(String, Config, Config), String> {
        self.preview_with(patches, reset, ConfigRead::Ordinary)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn preview_with(
        &self,
        patches: &[Patch],
        reset: &[Vec<String>],
        mode: ConfigRead,
    ) -> Result<(String, Config, Config), WriteFailure> {
        let primary = self.primary_config(mode)?;
        let (fragment, config, underlay) = self.overlays(primary, patches, reset, mode)?;
        let config_dir = self.overlay.parent().map(std::path::Path::to_path_buf);
        let mut config = match mode {
            // The config dir is the overlay's parent, so the search is never consulted.
            ConfigRead::Ordinary => crate::config::load_layout_and_config(
                None,
                config,
                config_dir.clone(),
                self.primary.as_deref(),
                None,
                None,
                std::path::PathBuf::from("."),
                &yinz_runtime::ConfigSearch::empty(),
            )
            .map(|(_, config)| config)
            .map_err(|e| disk_failure(mode, "layout", &self.overlay, e)),
            ConfigRead::Checked | ConfigRead::Saved | ConfigRead::Transfer => {
                crate::config::load_default_layout_config(
                    config,
                    config_dir.clone(),
                    self.primary.as_deref(),
                    mode,
                )
                .map_err(|e| WriteFailure::config("layout", &self.overlay, e))
            },
        }?;
        // Inspection and unrelated saves must still work while a selection needs repair.
        let edits_themes = patches
            .iter()
            .map(|patch| &patch.path)
            .chain(reset)
            .any(|path| {
                matches!(
                    path.first().map(String::as_str),
                    Some("theme" | "theme_dark" | "theme_light" | "theme_dir" | "themes")
                )
            });
        if edits_themes {
            crate::config::select_themes(&mut config, None, config_dir, mode).map(|_| ())
        } else {
            crate::config::preload_themes_with(&mut config, None, config_dir, mode)
        }
        .map_err(|e| disk_failure(mode, "themes", &self.overlay, e))?;
        Ok((fragment, config, underlay))
    }

    fn primary_config(&self, mode: ConfigRead) -> Result<Config, WriteFailure> {
        let config_dir = self.overlay.parent();
        let main = self
            .primary
            .as_deref()
            .filter(|path| self.files.get(*path).is_some_and(Option::is_some));
        let mut config = Config::read_primary(main, config_dir, mode, |path| {
            self.files
                .get(path)
                .cloned()
                .flatten()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        })
        .map_err(|error| disk_failure(mode, "primary", main.unwrap_or(&self.overlay), error))?;
        crate::config::preload_themes_with(
            &mut config,
            None,
            config_dir.map(std::path::Path::to_path_buf),
            mode,
        )
        .map_err(|e| WriteFailure::config("themes", &self.overlay, e))?;
        Ok(config)
    }

    fn overlays(
        &self,
        mut config: Config,
        patches: &[Patch],
        reset: &[Vec<String>],
        mode: ConfigRead,
    ) -> Result<(String, Config, Config), WriteFailure> {
        let managed_path = self.overlay.join(crate::config::MANAGED_CONFIG_FILE_NAME);
        let invalid = |why: String| WriteFailure::validation("edits", &managed_path, why);
        let mut managed: KdlDocument = self
            .files
            .get(&managed_path)
            .and_then(|s| s.as_deref())
            .unwrap_or("")
            .parse()
            .map_err(|e: kdl::KdlError| invalid(format!("{}: {e}", managed_path.display())))?;
        let mut fragment = KdlDocument::new();
        let mut edits = patches_to_kdl(patches).map_err(invalid)?;
        for path in reset {
            if path.is_empty() {
                return Err(invalid("Reset must name a target".into()));
            }
            for path in expand_binding_paths(path).map_err(invalid)? {
                let mut node = KdlNode::new("reset");
                for part in &path {
                    node.push(part.clone());
                }
                edits.ensure_children().nodes_mut().push(node);
            }
        }
        fragment.nodes_mut().push(edits);
        crate::config::merge_kdl_fragment(&mut managed, &fragment);
        let layout_dir = yinz_runtime::home::get_layout_dir(
            self.overlay.parent().map(std::path::Path::to_path_buf),
        );
        let mut underlay = config.clone();
        for (path, source) in &self.files {
            if self.primary.as_ref() == Some(path) {
                continue;
            }
            let base = Some(config.clone());
            let layer = if path == &managed_path {
                underlay = config.clone();
                // These edits are not in the file yet, so a line of it would say nothing.
                let edited = managed.to_string();
                Config::from_kdl_with(&edited, base, mode, layout_dir.as_deref())
            } else if let Some(source) = source {
                Config::from_file_text(path, source.clone(), base, mode, layout_dir.as_deref())
            } else {
                continue;
            };
            // The name of a file that is fine without the new edits says nothing about them.
            let before = || {
                let source = source.as_deref().unwrap_or_default();
                let base = Some(underlay.clone());
                Config::from_kdl_with(source, base, mode, layout_dir.as_deref())
            };
            config = layer.map_err(|error| match &error {
                ConfigError::KdlError(e) if mode == ConfigRead::Ordinary && e.src.is_some() => {
                    disk_failure(mode, "layer", path, error)
                },
                _ if path == &managed_path && before().is_ok() => {
                    disk_failure(mode, "layer", path, error)
                },
                _ => WriteFailure::config("layer", path, error),
            })?;
        }
        Ok((fragment.to_string(), config, underlay))
    }
}

/// The paths that the edits in a managed configuration file set or remove, in the form of
/// [`Patch::path`]. A reset only gives an earlier edit up, so it is not one of them.
pub fn managed_paths(source: &str) -> Result<Vec<Vec<String>>, String> {
    let document: KdlDocument = source.parse().map_err(|e: kdl::KdlError| e.to_string())?;
    let Some(block) = document.get(EDITS_BLOCK) else {
        return Ok(vec![]);
    };
    let mut paths: Vec<Vec<String>> = vec![];
    for patch in patches_from_kdl(block).map_err(validation_error)? {
        paths.retain(|path| !path.starts_with(&patch.path));
        if !patch.reset {
            paths.push(patch.path);
        }
    }
    Ok(paths)
}

/// Action spellings accepted by the configuration parser.
pub const ACTION_NAMES: &[&str] = &[
    "Quit",
    "FocusNextPane",
    "FocusPreviousPane",
    "FocusPaneTabs",
    "PreviousPaneTab",
    "NextPaneTab",
    "FocusLastPane",
    "FocusHostSession",
    "FocusGuestSession",
    "ToggleHostFullscreen",
    "SwitchFocus",
    "ScrollUp",
    "SwapTextSelectionEnds",
    "FollowPaneCursor",
    "ActivateNotification",
    "ActivateLastNotification",
    "ReturnFromNotification",
    "ToggleNotificationDetail",
    "ScrollDown",
    "ScrollToBottom",
    "ScrollToTop",
    "ScrollToPreviousPrompt",
    "ScrollToNextPrompt",
    "SelectCommandAtScrollPosition",
    "CopyLastCommandOutput",
    "PageScrollUp",
    "PageScrollDown",
    "HalfPageScrollUp",
    "HalfPageScrollDown",
    "ToggleFocusFullscreen",
    "ToggleFocusNoUiFullscreen",
    "TogglePaneFrames",
    "ToggleCommandPalette",
    "OpenAgents",
    "OpenSessions",
    "RunMacro",
    "ToggleMother",
    "ToggleActiveSyncTab",
    "TogglePaneEmbedOrFloating",
    "ToggleFloatingPanes",
    "CloseFocus",
    "UndoRenamePane",
    "NoOp",
    "GoToNextTab",
    "GoToPreviousTab",
    "NewTabGroup",
    "GoToNextTabGroup",
    "MovePaneToNextTabGroup",
    "MovePaneToPreviousTabGroup",
    "GoToPreviousTabGroup",
    "GoToTabInGroup",
    "SwitchTabGroup",
    "RenameTabGroup",
    "CloseTabGroup",
    "CloseTab",
    "ToggleTab",
    "UndoRenameTab",
    "ToggleMouseMode",
    "Detach",
    "SetDarkTheme",
    "SetLightTheme",
    "ToggleTheme",
    "Copy",
    "Clear",
    "Confirm",
    "Deny",
    "EditScrollback",
    "ShowFloatingPanes",
    "HideFloatingPanes",
    "SwitchSession",
    "Write",
    "WriteChars",
    "SwitchToMode",
    "SetPaneFrameStyle",
    "Search",
    "Resize",
    "MoveFocus",
    "MoveTextSelection",
    "PanPane",
    "MoveNotificationSelection",
    "MoveTab",
    "MoveFocusOrTab",
    "MovePane",
    "MovePaneBackwards",
    "DumpScreen",
    "DumpLayout",
    "NewPane",
    "PaneNameInput",
    "NewTab",
    "OverrideLayout",
    "GoToTab",
    "TabNameInput",
    "SearchInput",
    "SearchToggleOption",
    "Run",
    "LaunchOrFocusPlugin",
    "LaunchPlugin",
    "PreviousSwapLayout",
    "NextSwapLayout",
    "BreakPane",
    "BreakPaneRight",
    "BreakPaneLeft",
    "RenameSession",
    "Notify",
    "MessagePlugin",
    "MessagePluginId",
    "TogglePanePinned",
    "TogglePaneInGroup",
    "ToggleGroupMarking",
];

pub fn action_templates(config: &Config) -> Result<Vec<Node>, String> {
    let mut bindings = config.clone();
    bindings.themes = Default::default();
    let nodes = document(&bindings)?;
    fn find(nodes: &[Node], name: &str) -> Option<Node> {
        for node in nodes {
            if node.name == name {
                return Some(node.clone());
            }
            if let Some(node) = find(&node.children, name) {
                return Some(node);
            }
        }
        None
    }
    Ok(ACTION_NAMES
        .iter()
        .map(|name| {
            if let Some(node) = find(&nodes, name) {
                return node;
            }
            let mut node = Node {
                name: (*name).into(),
                arguments: vec![],
                properties: Default::default(),
                children: vec![],
            };
            let candidates = [
                vec![],
                vec![Value::from("normal")],
                vec![Value::from("left")],
                vec![Value::from("up")],
                vec![Value::from("full")],
                vec![Value::from("CaseSensitivity")],
                vec![Value::from(1)],
                vec![Value::from(1), Value::from("Group")],
                vec![Value::from("")],
            ];
            for args in candidates {
                node.arguments = args;
                if let Ok(kdl) = to_kdl(&node, &[])
                    && crate::kdl::action::from_kdl((&kdl, &config.options)).is_ok()
                {
                    return node;
                }
            }
            if *name == "SwitchSession" {
                node.arguments.clear();
                node.properties
                    .insert("name".into(), Value::from("session"));
            }
            node
        })
        .collect())
}

pub const SECTIONS: &[&str] = &[
    "themes",
    "keybinds",
    "env",
    "plugins",
    "plugin_runners",
    "load_plugins",
    "overlay_tab_plugins",
    "plugin_text_sizes",
    "hooks",
    "context_menu",
];

pub fn templates(config: &Config) -> Result<std::collections::BTreeMap<String, Vec<Node>>, String> {
    fn node(name: &str, arguments: Vec<Value>, children: Vec<Node>) -> Node {
        Node {
            name: name.into(),
            arguments,
            children,
            properties: Default::default(),
        }
    }
    let mut result = std::collections::BTreeMap::new();
    result.insert(
        "env".into(),
        vec![node("NAME", vec![Value::from("")], vec![])],
    );
    let with = |name: &str, properties: &[(&str, &str)]| Node {
        properties: properties
            .iter()
            .map(|(key, value)| ((*key).into(), Value::from(*value)))
            .collect(),
        ..node(name, vec![], vec![])
    };
    // A plugin comes from a file or from one revision of a repository, so each is an entry.
    result.insert(
        "plugins".into(),
        std::iter::once(with(
            "new-plugin",
            &[("location", "file:/path/to/plugin.kdl")],
        ))
        .chain(
            [
                ("git-branch-plugin", "branch", "main"),
                ("git-tag-plugin", "tag", "v1.0.0"),
                (
                    "git-commit-plugin",
                    "commit",
                    "0123456789abcdef0123456789abcdef01234567",
                ),
            ]
            .map(|(name, revision, value)| {
                with(
                    name,
                    &[
                        ("repo", "https://example.com/plugin.git"),
                        ("entrypoint", "plugin.kdl"),
                        (revision, value),
                    ],
                )
            }),
        )
        .collect(),
    );
    result.insert(
        "plugin_runners".into(),
        vec![node("new-runner", vec![Value::from("program")], vec![])],
    );
    result.insert("plugin_runners/*".into(), vec![node("env", vec![], vec![])]);
    result.insert(
        "plugin_runners/*/env".into(),
        vec![node("NAME", vec![Value::from("")], vec![])],
    );
    result.insert(
        "load_plugins".into(),
        std::iter::once(node("file:/path/to/plugin.kdl", vec![], vec![]))
            .chain(
                config
                    .plugins
                    .aliases
                    .keys()
                    .map(|name| node(name, vec![], vec![])),
            )
            .collect(),
    );
    result.insert(
        "overlay_tab_plugins".into(),
        std::iter::once(with("file:/path/to/plugin.kdl", &[("label", "Plugin")]))
            .chain(
                config
                    .plugins
                    .aliases
                    .keys()
                    .map(|name| with(name, &[("label", name)])),
            )
            .collect(),
    );
    result.insert(
        "plugin_text_sizes".into(),
        std::iter::once("file:/path/to/plugin.kdl")
            .chain(config.plugins.aliases.keys().map(String::as_str))
            .map(|name| node(name, vec![Value::from("compact")], vec![]))
            .collect(),
    );
    result.insert(
        "hooks".into(),
        yinz_types::input::hooks::HookPoint::ALL
            .iter()
            .map(|p| node(p.as_str(), vec![Value::from("")], vec![]))
            .collect(),
    );
    for root in ["plugins", "load_plugins", "hooks"] {
        result.insert(
            format!("{root}/*"),
            vec![
                node("cwd", vec![Value::from("")], vec![]),
                node("key", vec![Value::from("")], vec![]),
            ],
        );
    }
    result.insert(
        "keybinds".into(),
        catalog()
            .into_iter()
            .find(|s| s.name == "default_mode")
            .into_iter()
            .flat_map(|s| s.choices)
            .map(|mode| node(mode, vec![], vec![]))
            .collect(),
    );
    result.insert(
        "keybinds/*".into(),
        vec![node(
            "bind",
            vec![Value::from("Ctrl x")],
            vec![node("NoOp", vec![], vec![])],
        )],
    );
    let actions = action_templates(config)?;
    result.insert("keybinds/*/*".into(), actions.clone());
    result.insert(
        "context_menu".into(),
        vec![
            Node {
                children: vec![node("Copy", vec![], vec![])],
                ..with("New item", &[("shortcut", "")])
            },
            node("separator", vec![], vec![]),
        ],
    );
    result.insert("context_menu/*".into(), actions);
    if let Some(theme) = config.themes.get_theme("default").or_else(|| {
        config
            .themes
            .inner()
            .iter()
            .min_by_key(|(name, _)| *name)
            .map(|(_, theme)| theme)
    }) {
        let mut example = Config::default();
        example.themes.insert("new-theme".into(), theme.clone());
        if let Some(theme) = document(&example)?
            .into_iter()
            .find(|n| n.name == "themes")
            .and_then(|n| n.children.into_iter().next())
        {
            let mut components = theme.children.clone();
            if !components
                .iter()
                .any(|node| node.name == "frame_unselected")
                && let Some(mut frame) = components
                    .iter()
                    .find(|node| node.name == "frame_selected")
                    .cloned()
            {
                frame.name = "frame_unselected".into();
                components.push(frame);
            }
            for component in &components {
                result.insert(
                    format!("themes/*/{}", component.name),
                    component.children.clone(),
                );
            }
            result.insert("themes/*".into(), components);
            result.insert("themes".into(), vec![theme]);
        }
    }
    Ok(result)
}

pub fn find_node<'a>(nodes: &'a [Node], path: &[String]) -> Option<&'a Node> {
    let (first, rest) = path.split_first()?;
    let node = nodes.iter().find(|n| &node_key(n) == first)?;
    if rest.is_empty() {
        Some(node)
    } else {
        find_node(&node.children, rest)
    }
}

// Clone KDL bindings so empty action/configuration blocks survive a reset.
fn split_reset_binding(binding: &KdlNode, key: &str) -> Result<Vec<KdlNode>, String> {
    let bindings = single_key_bindings(&from_kdl(binding))?;
    if !bindings.iter().any(|binding| node_key(binding) == key) {
        return Ok(vec![binding.clone()]);
    }
    Ok(bindings
        .into_iter()
        .map(|single| {
            let mut node = binding.clone();
            node.entries_mut().retain(|entry| entry.name().is_some());
            for argument in single.arguments {
                if let Some(key) = argument.as_str() {
                    node.push(key);
                }
            }
            node
        })
        .collect())
}

fn reset_keybind_blocks(root: &KdlNode, path: &[String]) -> Result<Vec<KdlNode>, String> {
    let mode = path[0].parse::<InputMode>().map_err(|e| e.to_string())?;
    let children = root.children().ok_or("Keybinds have no children")?;
    let mut blocks = vec![];
    let mut reset_unbinds = vec![];
    for block in children.nodes() {
        let shared = matches!(
            block.name().value(),
            "shared" | "shared_among" | "shared_except"
        );
        if block.name().value() == "unbind" {
            let is_reset = path.len() == 1
                || single_key_bindings(&from_kdl(block))?
                    .iter()
                    .any(|binding| node_key(binding) == path[1]);
            if is_reset {
                reset_unbinds.push(block);
            } else {
                blocks.push(block.clone());
            }
            continue;
        }
        if !keybind_block_covers(block, mode) {
            blocks.push(block.clone());
            continue;
        }
        let mut target = block.clone();
        if path.len() > 1 {
            let bindings = target
                .ensure_children()
                .nodes()
                .iter()
                .map(|binding| split_reset_binding(binding, &path[1]))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .collect();
            *target.ensure_children().nodes_mut() = bindings;
        }
        let mut rewritten = target.clone();
        if path.len() > 1 {
            reset_managed_path(rewritten.ensure_children(), &path[1..]);
            if rewritten == target {
                blocks.push(block.clone());
                continue;
            }
        }
        if shared {
            // Preserve the original block identity for subsequent legacy writes.
            if target.get(KEYBIND_BLOCK_SOURCE).is_none() {
                let arguments: Vec<_> = target
                    .entries()
                    .iter()
                    .filter(|entry| entry.name().is_none())
                    .filter_map(|entry| entry.value().as_string())
                    .collect();
                let source = serde_json::to_string(&(target.name().value(), arguments))
                    .map_err(|e| e.to_string())?;
                target.insert(KEYBIND_BLOCK_SOURCE, source.clone());
                rewritten.insert(KEYBIND_BLOCK_SOURCE, source);
            }
            let mut remaining = target.clone();
            if path.len() > 1 {
                remaining
                    .ensure_children()
                    .nodes_mut()
                    .retain(|child| node_key(&from_kdl(child)) == path[1]);
            }
            if remaining.name().value() == "shared_among" {
                remaining.entries_mut().retain(|entry| {
                    entry.name().is_some()
                        || entry
                            .value()
                            .as_string()
                            .and_then(|name| name.parse::<InputMode>().ok())
                            != Some(mode)
                });
            } else {
                remaining.push(format!("{mode:?}").to_lowercase());
            }
            target = rewritten;
            if path.len() > 2 {
                let mut changed = target.clone();
                changed
                    .ensure_children()
                    .nodes_mut()
                    .retain(|child| node_key(&from_kdl(child)) == path[1]);
                changed.set_name("shared_among");
                changed.entries_mut().retain(|entry| entry.name().is_some());
                changed.push(format!("{mode:?}").to_lowercase());
                target
                    .ensure_children()
                    .nodes_mut()
                    .retain(|child| node_key(&from_kdl(child)) != path[1]);
                blocks.push(changed);
            }
            // Unbinds must still run after binds from the same original block.
            if path.get(1).is_some_and(|key| key.starts_with("unbind:")) {
                blocks.push(target);
                blocks.push(remaining);
                continue;
            }
            blocks.push(remaining);
        } else {
            target = rewritten;
        }
        if path.len() > 1 {
            blocks.push(target);
        }
    }
    for unbind in reset_unbinds {
        for (unbind_mode, mut block) in split_global_unbind(unbind)? {
            if unbind_mode == mode {
                if path.len() == 1 {
                    continue;
                }
                let lines = block.ensure_children();
                *lines.nodes_mut() = split_reset_binding(unbind, &path[1])?;
                reset_managed_path(lines, &path[1..]);
            }
            blocks.push(block);
        }
    }
    Ok(blocks)
}

fn valid_keybind_structure(root: &KdlNode) -> bool {
    fn valid_binding(binding: &KdlNode) -> bool {
        matches!(binding.name().value(), "bind" | "unbind")
            && (binding.name().value() != "bind" || binding.children().is_some())
            && binding.entries().iter().all(|entry| {
                entry
                    .value()
                    .as_string()
                    .is_some_and(|key| key.parse::<KeyWithModifier>().is_ok())
            })
    }

    root.children().is_some_and(|children| {
        children.nodes().iter().all(|block| {
            if keybind_block_source(block).is_err() {
                return false;
            }
            if block.name().value() == "unbind" {
                return valid_binding(block);
            }
            let valid_mode = match block.name().value() {
                "shared" | "shared_among" | "shared_except" => {
                    block.entries().iter().all(|entry| {
                        entry
                            .name()
                            .is_some_and(|name| name.value() == KEYBIND_BLOCK_SOURCE)
                            || entry
                                .value()
                                .as_string()
                                .is_some_and(|mode| mode.parse::<InputMode>().is_ok())
                    })
                },
                mode => mode.parse::<InputMode>().is_ok(),
            };
            valid_mode
                && block
                    .children()
                    .is_some_and(|children| children.nodes().iter().all(valid_binding))
        })
    })
}

pub fn reset_managed_path(document: &mut KdlDocument, path: &[String]) {
    if path.len() > 1
        && path[0] == "keybinds"
        && path[1].parse::<yinz_types::data::InputMode>().is_ok()
    {
        for node in document
            .nodes_mut()
            .iter_mut()
            .filter(|node| node.name().value() == "keybinds")
        {
            // Keep invalid fragments intact so the loader rejects them before writing.
            if !valid_keybind_structure(node) {
                continue;
            }
            if let Ok(blocks) = reset_keybind_blocks(node, &path[1..]) {
                *node.ensure_children().nodes_mut() = blocks;
            }
        }
        return;
    }
    fn reset(document: &mut KdlDocument, path: &[String], depth: usize) {
        let Some(target) = path.get(depth) else {
            return;
        };
        let is_target = |node: &KdlNode| {
            let key = node_key(&from_kdl(node));
            match path {
                [root, ..] if depth == 1 => stored_name(root, &key) == stored_name(root, target),
                _ => key == *target,
            }
        };
        if depth + 1 == path.len() {
            document.nodes_mut().retain(|node| !is_target(node));
            return;
        }
        for node in document.nodes_mut().iter_mut().filter(|n| is_target(n)) {
            if let Some(children) = node.children_mut().as_mut() {
                reset(children, path, depth + 1);
            }
        }
    }
    reset(document, path, 0);
}

fn action_property_defaults(
) -> impl IntoIterator<Item = (&'static str, &'static str, ActionPropertyValue)> {
    use ActionPropertyValue::{Bool, Number, String};
    [
        ("EditScrollback", "ansi", Bool(false)),
        ("SwitchSession", "name", String("".into())),
        ("SwitchSession", "tab_position", Number(0.into())),
        ("SwitchSession", "pane_id", Number(0.into())),
        ("SwitchSession", "is_plugin", Bool(false)),
        ("SwitchSession", "layout", String("".into())),
        ("SwitchSession", "cwd", String("".into())),
        ("LaunchOrFocusPlugin", "cwd", String("".into())),
        ("MessagePlugin", "in_place", Bool(false)),
        ("MessagePlugin", "cwd", String("".into())),
        ("MessagePluginId", "in_place", Bool(false)),
    ]
}

pub fn snapshot_action_properties() -> BTreeMap<String, BTreeMap<String, ActionPropertyValue>> {
    let mut actions = BTreeMap::new();
    for (action, key, value) in action_property_defaults() {
        actions
            .entry(action.into())
            .or_insert_with(BTreeMap::new)
            .insert(key.into(), value);
    }
    actions
}

pub fn action_properties() -> BTreeMap<&'static str, BTreeMap<&'static str, Value>> {
    let mut actions = BTreeMap::new();
    for (action, key, value) in action_property_defaults() {
        let value = match value {
            ActionPropertyValue::String(value) => Value::String(value),
            ActionPropertyValue::Number(value) => Value::Number(value),
            ActionPropertyValue::Bool(value) => Value::Bool(value),
        };
        actions
            .entry(action)
            .or_insert_with(BTreeMap::new)
            .insert(key, value);
    }
    actions
}

pub fn action_children() -> std::collections::BTreeMap<String, Vec<Node>> {
    [
        (
            "NewTab",
            vec![
                ("layout", Value::from("")),
                ("should_change_focus_to_new_tab", Value::from(false)),
                ("cwd", Value::from("")),
                ("name", Value::from("")),
            ],
        ),
        (
            "OverrideLayout",
            vec![
                ("layout", Value::from("")),
                ("cwd", Value::from("")),
                ("name", Value::from("")),
                ("retain_existing_terminal_panes", Value::from(false)),
                ("retain_existing_plugin_panes", Value::from(false)),
                ("apply_only_to_active_tab", Value::from(false)),
            ],
        ),
        (
            "Run",
            vec![
                ("cwd", Value::from("")),
                ("name", Value::from("")),
                ("direction", Value::from("")),
                ("close_on_exit", Value::from(false)),
                ("start_suspended", Value::from(false)),
                ("floating", Value::from(false)),
                ("in_place", Value::from(false)),
                ("close_replaced_pane", Value::from(false)),
                ("stacked", Value::from(false)),
                ("x", Value::from("")),
                ("y", Value::from("")),
                ("width", Value::from("")),
                ("height", Value::from("")),
                ("pinned", Value::from(false)),
                ("borderless", Value::from(false)),
            ],
        ),
        (
            "LaunchOrFocusPlugin",
            vec![
                ("floating", Value::from(false)),
                ("overlay", Value::from(false)),
                ("move_to_focused_tab", Value::from(false)),
                ("in_place", Value::from(false)),
                ("close_replaced_pane", Value::from(false)),
                ("skip_plugin_cache", Value::from(false)),
            ],
        ),
        (
            "LaunchPlugin",
            vec![
                ("floating", Value::from(false)),
                ("in_place", Value::from(false)),
                ("close_replaced_pane", Value::from(false)),
                ("skip_plugin_cache", Value::from(false)),
            ],
        ),
        (
            "MessagePlugin",
            vec![
                ("launch_new", Value::from(false)),
                ("skip_cache", Value::from(false)),
                ("floating", Value::from(false)),
                ("name", Value::from("")),
                ("payload", Value::from("")),
                ("title", Value::from("")),
            ],
        ),
        (
            "MessagePluginId",
            vec![("name", Value::from("")), ("payload", Value::from(""))],
        ),
    ]
    .into_iter()
    .map(|(action, fields)| {
        (
            action.into(),
            fields
                .into_iter()
                .map(|(name, value)| Node {
                    name: name.into(),
                    arguments: vec![value],
                    properties: Default::default(),
                    children: vec![],
                })
                .collect(),
        )
    })
    .collect()
}
