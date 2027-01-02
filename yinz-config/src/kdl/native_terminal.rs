use super::*;
use crate::kdl_parsing_error;
use yinz_types::input::native_terminal::{
    QuicKeepAlive, TerminalConfig, MAX_BUTTON_DEPTH, MAX_CONTRAST, MAX_SCROLL_ANIMATION_MS,
    MAX_SCROLL_MOMENTUM_FRICTION, MIN_CONTRAST, MIN_SCROLL_ANIMATION_MS,
    MIN_SCROLL_MOMENTUM_FRICTION,
};

pub(crate) fn from_kdl(block: &KdlNode) -> Result<TerminalConfig, ConfigError> {
    if !block.entries().is_empty() {
        return Err(kdl_parsing_error!(
            "terminal takes child settings".to_owned(),
            block
        ));
    }
    let mut object = serde_json::Map::new();
    for node in block
        .children()
        .into_iter()
        .flat_map(|children| children.nodes())
    {
        let name = node.name().value();
        let special = match name {
            "font_features" => Some(font_features_from_kdl(node)?.into()),
            "remote_background_images" => Some(remote_background_images_from_kdl(node)?),
            _ => None,
        };
        if let Some(value) = special {
            if object.insert(name.to_owned(), value).is_some() {
                return Err(kdl_parsing_error!(
                    format!("duplicate terminal setting {name}"),
                    node
                ));
            }
            continue;
        }
        let plain_positional = node.children().is_none()
            && node.entries().len() == 1
            && node.entries()[0].name().is_none();
        if matches!(name, "initial_columns" | "initial_rows")
            && (!plain_positional
                || node.ty().is_some()
                || node.entries()[0].ty().is_some()
                || !node.entries()[0]
                    .value()
                    .as_i64()
                    .is_some_and(|value| (2..=1000).contains(&value)))
        {
            return Err(kdl_parsing_error!(
                format!("terminal {name} must be a plain integer between 2 and 1000 cells"),
                node
            ));
        }
        if matches!(name, "notch_width" | "notch_height") {
            let numeric = node.entries().first().and_then(|entry| {
                let value = entry.value();
                value
                    .as_i64()
                    .map(|value| value as f64)
                    .or_else(|| value.as_f64())
            });
            let typed = node.ty().is_some()
                || node
                    .entries()
                    .first()
                    .is_some_and(|entry| entry.ty().is_some());
            if !plain_positional
                || typed
                || !numeric
                    .is_some_and(|value| value.is_finite() && (0.0..=1024.0).contains(&value))
            {
                return Err(kdl_parsing_error!(
                    format!(
                        "terminal {name} must be a plain number between 0 and 1024 logical pixels"
                    ),
                    node
                ));
            }
        }
        if matches!(
            name,
            "padding" | "padding_top" | "padding_right" | "padding_bottom" | "padding_left"
        ) {
            let numeric = node.entries().first().and_then(|entry| {
                let value = entry.value();
                value
                    .as_i64()
                    .map(|value| value as f64)
                    .or_else(|| value.as_f64())
            });
            let typed = node.ty().is_some()
                || node
                    .entries()
                    .first()
                    .is_some_and(|entry| entry.ty().is_some());
            if !plain_positional
                || typed
                || !numeric.is_some_and(|value| value.is_finite() && (0.0..=256.0).contains(&value))
            {
                return Err(kdl_parsing_error!(
                    format!(
                        "terminal {name} must be a plain number between 0 and 256 logical pixels"
                    ),
                    node
                ));
            }
        }
        if name == "padding_balance"
            && (!plain_positional
                || node.ty().is_some()
                || node.entries()[0].ty().is_some()
                || node.entries()[0].value().as_bool().is_none())
        {
            return Err(kdl_parsing_error!(
                "terminal padding_balance must be a plain boolean true or false".to_owned(),
                node
            ));
        }
        if matches!(
            name,
            "blur" | "clipboard_publisher" | "notch_mode" | "tall_tabs" | "predictive_echo"
        ) && (!plain_positional
            || node.ty().is_some()
            || node.entries()[0].ty().is_some()
            || node.entries()[0].value().as_bool().is_none())
        {
            // A valid value is stored by the generic path, which also reports
            // a repeated node.
            return Err(kdl_parsing_error!(
                format!("terminal {name} must be a plain boolean true or false"),
                node
            ));
        }
        if name == "quic_keep_alive_ms"
            && (!plain_positional
                || node.ty().is_some()
                || node.entries()[0].ty().is_some()
                || node.entries()[0]
                    .value()
                    .as_i64()
                    .and_then(|ms| u16::try_from(ms).ok())
                    .and_then(|ms| QuicKeepAlive::try_from(ms).ok())
                    .is_none())
        {
            return Err(kdl_parsing_error!(
                format!("terminal {name} {}", QuicKeepAlive::RANGE_ERROR),
                node
            ));
        }
        if name == "remote_transport"
            && (!plain_positional
                || node.ty().is_some()
                || node.entries()[0].ty().is_some()
                || !matches!(node.entries()[0].value().as_string(), Some("ssh" | "quic")))
        {
            // A valid value is stored by the generic path, which also reports
            // a repeated node.
            return Err(kdl_parsing_error!(
                "terminal remote_transport must be \"ssh\" or \"quic\"".to_owned(),
                node
            ));
        }
        if name == "minimum_contrast" {
            // Range as in the pinned source's minimum_contrast_from_kdl,
            // compared in f64; a valid value is stored by the generic path,
            // which also reports a repeated node.
            let ratio =
                (plain_positional && node.ty().is_none() && node.entries()[0].ty().is_none())
                    .then(|| {
                        let value = node.entries()[0].value();
                        value
                            .as_i64()
                            .map(|value| value as f64)
                            .or_else(|| value.as_f64())
                    })
                    .flatten();
            if !ratio.is_some_and(|ratio| {
                ratio.is_finite()
                    && (f64::from(MIN_CONTRAST)..=f64::from(MAX_CONTRAST)).contains(&ratio)
            }) {
                return Err(kdl_parsing_error!(
                    "terminal minimum_contrast must be a plain number from 1 to 21 (1 turns it off)"
                        .to_owned(),
                    node
                ));
            }
        }
        if name == "opacity" {
            // 0..=1 as in the pinned source, compared in f64; a valid value is
            // stored by the generic path, which also reports a repeated node.
            let opacity =
                (plain_positional && node.ty().is_none() && node.entries()[0].ty().is_none())
                    .then(|| {
                        let value = node.entries()[0].value();
                        value
                            .as_i64()
                            .map(|value| value as f64)
                            .or_else(|| value.as_f64())
                    })
                    .flatten();
            if !opacity.is_some_and(|opacity| opacity.is_finite() && (0.0..=1.0).contains(&opacity))
            {
                return Err(kdl_parsing_error!(
                    "terminal opacity must be a plain number from 0 to 1".to_owned(),
                    node
                ));
            }
        }
        if name == "opacity_mode" {
            // Matched ASCII-case-insensitively like the pinned source; stored
            // (and therefore serialized) in canonical lowercase.
            let mode =
                (plain_positional && node.ty().is_none() && node.entries()[0].ty().is_none())
                    .then(|| node.entries()[0].value().as_string())
                    .flatten()
                    .map(str::to_ascii_lowercase)
                    .filter(|mode| matches!(mode.as_str(), "background" | "everything"));
            let Some(mode) = mode else {
                return Err(kdl_parsing_error!(
                    "terminal opacity_mode must be \"background\" or \"everything\"".to_owned(),
                    node
                ));
            };
            if object.insert(name.to_owned(), mode.into()).is_some() {
                return Err(kdl_parsing_error!(
                    "duplicate terminal setting opacity_mode".to_owned(),
                    node
                ));
            }
            continue;
        }
        if name == "padding_color" {
            // Matched ASCII-case-insensitively like the pinned source; stored
            // (and therefore serialized) in canonical lowercase.
            let mode =
                (plain_positional && node.ty().is_none() && node.entries()[0].ty().is_none())
                    .then(|| node.entries()[0].value().as_string())
                    .flatten()
                    .map(str::to_ascii_lowercase)
                    .filter(|mode| matches!(mode.as_str(), "background" | "extend"));
            let Some(mode) = mode else {
                return Err(kdl_parsing_error!(
                    "terminal padding_color must be \"background\" or \"extend\"".to_owned(),
                    node
                ));
            };
            if object.insert(name.to_owned(), mode.into()).is_some() {
                return Err(kdl_parsing_error!(
                    "duplicate terminal setting padding_color".to_owned(),
                    node
                ));
            }
            continue;
        }
        if !plain_positional {
            return Err(kdl_parsing_error!(
                format!("terminal {} takes one plain value", node.name().value()),
                node
            ));
        }
        let raw_name = node.name().value();
        let name = match raw_name {
            "font_family" => "font",
            "font_ligatures" => "ligatures",
            _ => raw_name,
        };
        let value = node.entries()[0].value();
        if name == "ligatures"
            && (value.as_bool().is_none()
                || node.ty().is_some()
                || node.entries()[0].ty().is_some())
        {
            return Err(kdl_parsing_error!(
                format!("terminal {raw_name} (ligatures/font_ligatures) must be a plain boolean true or false"),
                node
            ));
        }
        if matches!(
            name,
            "cursor_trail"
                | "cursor_unfocused_hollow"
                | "smooth_scrolling"
                | "scroll_momentum"
                | "bookmark_swipe"
                | "button_font_italic"
                | "title_font_italic"
        ) && (value.as_bool().is_none()
            || node.ty().is_some()
            || node.entries()[0].ty().is_some())
        {
            return Err(kdl_parsing_error!(
                format!("terminal {name} must be a plain boolean true or false"),
                node
            ));
        }
        if name == "background_image"
            && (value.as_string().is_none()
                || node.ty().is_some()
                || node.entries()[0].ty().is_some())
        {
            return Err(kdl_parsing_error!(
                "terminal background_image must be the plain path of a PNG or JPEG file".to_owned(),
                node
            ));
        }
        if let Some(expected) = button_setting_error(name, node) {
            return Err(kdl_parsing_error!(
                format!("terminal {name} must be {expected}"),
                node
            ));
        }
        if matches!(
            name,
            "scroll_animation_duration" | "bookmark_swipe_duration"
        ) && (node.ty().is_some()
            || node.entries()[0].ty().is_some()
            || !value.as_i64().is_some_and(|value| {
                (i64::from(MIN_SCROLL_ANIMATION_MS)..=i64::from(MAX_SCROLL_ANIMATION_MS))
                    .contains(&value)
            }))
        {
            return Err(kdl_parsing_error!(
                format!(
                    "terminal {name} must be a plain integer between {MIN_SCROLL_ANIMATION_MS} and {MAX_SCROLL_ANIMATION_MS} milliseconds"
                ),
                node
            ));
        }
        if name == "scroll_momentum_friction"
            && (node.ty().is_some()
                || node.entries()[0].ty().is_some()
                || !value
                    .as_i64()
                    .map(|value| value as f64)
                    .or_else(|| value.as_f64())
                    .is_some_and(|value| {
                        (f64::from(MIN_SCROLL_MOMENTUM_FRICTION)
                            ..=f64::from(MAX_SCROLL_MOMENTUM_FRICTION))
                            .contains(&value)
                    }))
        {
            return Err(kdl_parsing_error!(
                format!(
                    "terminal {name} must be a plain number from {MIN_SCROLL_MOMENTUM_FRICTION} to {MAX_SCROLL_MOMENTUM_FRICTION}"
                ),
                node
            ));
        }
        if matches!(
            name,
            "baseline_offset" | "underline_offset" | "underline_thickness"
        ) && (node.ty().is_some()
            || node.entries()[0].ty().is_some()
            || !value
                .as_i64()
                .is_some_and(|value| (-64..=64).contains(&value)))
        {
            return Err(kdl_parsing_error!(
                format!(
                    "terminal {name} must be a plain integer between -64 and 64 logical pixels"
                ),
                node
            ));
        }
        if matches!(name, "cell_width" | "line_height") {
            let numeric = value
                .as_i64()
                .map(|value| value as f64)
                .or_else(|| value.as_f64());
            if node.ty().is_some() || node.entries()[0].ty().is_some() || numeric.is_none() {
                return Err(kdl_parsing_error!(
                    format!("terminal {name} must be a plain numeric multiplier between 0.5 and 3"),
                    node
                ));
            }
            if numeric.is_some_and(|value| !value.is_finite() || !(0.5..=3.0).contains(&value)) {
                return Err(kdl_parsing_error!(
                    format!("terminal {name} must be a finite multiplier between 0.5 and 3"),
                    node
                ));
            }
        }
        let json = if let Some(value) = value.as_string() {
            serde_json::Value::from(value)
        } else if let Some(value) = value.as_bool() {
            serde_json::Value::from(value)
        } else if let Some(value) = value.as_i64() {
            serde_json::Value::from(value)
        } else if let Some(value) = value.as_f64() {
            serde_json::Value::from(value)
        } else {
            return Err(kdl_parsing_error!(
                "invalid terminal value".to_owned(),
                node
            ));
        };
        if let Some(previous) = object.insert(name.to_owned(), json.clone()) {
            return Err(kdl_parsing_error!(
                if name == "font" {
                    format!("duplicate terminal font/font_family setting: earlier value {previous}, conflicting {raw_name} {json}; use only one spelling per block")
                } else if name == "ligatures" {
                    format!("duplicate terminal ligatures/font_ligatures setting: earlier value {previous}, conflicting {raw_name} {json}; use only one spelling per block")
                } else {
                    format!("duplicate terminal setting {name}")
                },
                node
            ));
        }
    }
    if object.remove("clipboard_publisher").is_some() {
        log::warn!("terminal clipboard_publisher is retired and has no effect");
    }
    let config: TerminalConfig = serde_json::from_value(object.into())
        .map_err(|error| kdl_parsing_error!(error.to_string(), block))?;
    // opacity is range-checked at its node above.
    if config
        .font_size
        .is_some_and(|value| !value.is_finite() || !(3.0..=384.0).contains(&value))
    {
        return Err(kdl_parsing_error!(
            "terminal font_size must be between 3 and 384".to_owned(),
            block
        ));
    }
    if config
        .font_weight
        .is_some_and(|weight| !(100..=900).contains(&weight))
    {
        return Err(kdl_parsing_error!(
            "font_weight must be between 100 and 900".to_owned(),
            block
        ));
    }
    Ok(config)
}

/// Each SSH destination names one local path. An empty block resets the entire setting.
fn remote_background_images_from_kdl(node: &KdlNode) -> Result<serde_json::Value, ConfigError> {
    let Some(children) = node
        .children()
        .filter(|_| node.ty().is_none() && node.entries().is_empty())
    else {
        return Err(kdl_parsing_error!(
            "terminal remote_background_images takes a block of SSH hosts and image paths"
                .to_owned(),
            node
        ));
    };
    let mut images = serde_json::Map::new();
    for child in children.nodes() {
        let host = child.name().value();
        yinz_runtime::remote_hosts::validate_ssh_host(host).map_err(|error| {
            kdl_parsing_error!(
                format!("terminal remote_background_images: {error}"),
                child.name()
            )
        })?;
        let path = match child.entries() {
            [entry]
                if entry.name().is_none()
                    && entry.ty().is_none()
                    && child.ty().is_none()
                    && child.children().is_none() =>
            {
                entry.value().as_string()
            },
            _ => None,
        };
        let Some(path) = path else {
            return Err(kdl_parsing_error!(
                format!(
                    "terminal remote_background_images: {host:?} takes one plain PNG or JPEG path"
                ),
                child
            ));
        };
        if images.insert(host.to_owned(), path.into()).is_some() {
            return Err(kdl_parsing_error!(
                format!("duplicate host {host:?} in terminal remote_background_images"),
                child
            ));
        }
    }
    Ok(images.into())
}

/// What a button setting takes, if `node` does not have that. The node has one positional entry.
fn button_setting_error(name: &str, node: &KdlNode) -> Option<String> {
    let entry = node.entries().first()?;
    let value = entry.value();
    let integer = value.as_i64();
    let number = integer.map(|value| value as f64).or_else(|| value.as_f64());
    let (valid, expected) = match name {
        "button_depth" | "button_pressed_depth" => (
            value.as_bool().is_some()
                || integer.is_some_and(|depth| depth.unsigned_abs() <= MAX_BUTTON_DEPTH as u64),
            format!(
                "true, false or a plain integer between -{MAX_BUTTON_DEPTH} and {MAX_BUTTON_DEPTH} logical pixels"
            ),
        ),
        "button_edge" => (
            matches!(value.as_string(), Some("solid" | "soft")),
            "\"solid\" or \"soft\"".to_owned(),
        ),
        "button_font" | "title_font" => (
            value.as_string().is_some(),
            "a plain font family name".to_owned(),
        ),
        "button_font_weight" | "title_font_weight" => (
            integer.is_some_and(|weight| (100..=900).contains(&weight)),
            "a plain integer between 100 and 900".to_owned(),
        ),
        "button_font_size" | "title_font_size" => (
            number.is_some_and(|size| (3.0..=384.0).contains(&size)),
            "a plain number between 3 and 384 points".to_owned(),
        ),
        _ => return None,
    };
    (!valid || node.ty().is_some() || entry.ty().is_some()).then_some(expected)
}

/// One `font_features` node with zero or more plain string arguments; a bare node
/// is an explicitly empty list. Each entry is validated with its own span.
fn font_features_from_kdl(node: &KdlNode) -> Result<Vec<String>, ConfigError> {
    if node.children().is_some() || node.ty().is_some() {
        return Err(kdl_parsing_error!(
            "terminal font_features takes plain string arguments only, without a type annotation or children".to_owned(),
            node
        ));
    }
    let mut features = Vec::with_capacity(node.entries().len());
    for entry in node.entries() {
        if entry.name().is_some() || entry.ty().is_some() {
            return Err(kdl_parsing_error!(
                "terminal font_features: a font feature must be a plain string argument, without a name or type annotation".to_owned(),
                entry
            ));
        }
        let Some(text) = entry.value().as_string() else {
            return Err(kdl_parsing_error!(
                "terminal font_features: a font feature must be given as a string".to_owned(),
                entry
            ));
        };
        if yinz_types::input::native_terminal::parse_font_feature(text).is_none() {
            return Err(kdl_parsing_error!(
                format!("terminal font_features: {text:?} is not a font feature; use a four-character OpenType tag such as \"ss01\", optionally prefixed with + to turn it on or - to turn it off"),
                entry
            ));
        }
        features.push(text.to_owned());
    }
    Ok(features)
}

pub(crate) fn merge(
    base: &TerminalConfig,
    overlay: TerminalConfig,
) -> Result<TerminalConfig, ConfigError> {
    if let (Some(previous), Some(winning)) = (&base.font_family, &overlay.font_family)
        && previous != winning
        && !(previous.trim().is_empty() && winning.trim().is_empty())
    {
        log::warn!("terminal font/font_family override: {previous:?} -> {winning:?}; later configuration layer wins");
    }
    let mut base = serde_json::to_value(base)
        .map_err(|error| ConfigError::new_kdl_error(error.to_string(), 0, 0))?;
    let overlay = serde_json::to_value(overlay)
        .map_err(|error| ConfigError::new_kdl_error(error.to_string(), 0, 0))?;
    if let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object()) {
        for (key, value) in overlay {
            if !value.is_null() {
                base.insert(key.clone(), value.clone());
            }
        }
    }
    serde_json::from_value(base)
        .map_err(|error| ConfigError::new_kdl_error(error.to_string(), 0, 0))
}
pub(crate) fn to_kdl(config: &TerminalConfig) -> Option<KdlNode> {
    let object = serde_json::to_value(config).ok()?;
    let mut children = KdlDocument::new();
    for (name, value) in object.as_object()? {
        if name == "remote_background_images" {
            let mut hosts = KdlDocument::new();
            for (host, path) in value.as_object()? {
                let mut entry = KdlNode::new(host.as_str());
                entry.push(path.as_str()?);
                hosts.nodes_mut().push(entry);
            }
            crate::editor::quote_names(&mut hosts);
            let mut node = KdlNode::new(name.as_str());
            node.set_children(hosts);
            children.nodes_mut().push(node);
            continue;
        }
        if let serde_json::Value::Array(features) = value {
            // A bare node keeps an explicitly empty list distinct from omission.
            let mut node = KdlNode::new(name.as_str());
            for feature in features {
                node.push(KdlValue::String(feature.as_str()?.to_owned()));
            }
            children.nodes_mut().push(node);
            continue;
        }
        let value = match value {
            serde_json::Value::String(value) => KdlValue::String(value.clone()),
            serde_json::Value::Bool(value) => KdlValue::Bool(*value),
            serde_json::Value::Number(value) => crate::editor::number_to_kdl(value)?,
            _ => continue,
        };
        let mut node = KdlNode::new(name.as_str());
        node.push(value);
        children.nodes_mut().push(node);
    }
    if children.nodes().is_empty() {
        return None;
    }
    let mut node = KdlNode::new("terminal");
    node.set_children(children);
    Some(node)
}
