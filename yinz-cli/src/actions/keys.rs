//! Key parsing and CLI diagnostics.
use super::parse_pane_id;
use std::str::FromStr;
use yinz_types::input::actions::Action;
use yinz_types::keys::KeyWithModifier;

pub(super) fn send_keys(keys: Vec<String>, pane_id: Option<String>) -> Result<Vec<Action>, String> {
    let mut actions = Vec::with_capacity(keys.len());
    let mut target = None;
    for (index, key_str) in keys.iter().enumerate() {
        let key = parse_key(key_str).map_err(|error| {
            format!(
                "Invalid key at position {}: \"{}\"\n  Error: {}",
                index + 1,
                key_str,
                error
            )
        })?;
        // Validate the first key before the target. An empty sequence has no target to check.
        if index == 0 {
            target = pane_id.as_deref().map(parse_pane_id).transpose()?;
        }
        let bytes = yinz_key_codec::keys::serialize_kitty(&key)
            .filter(|encoded| !encoded.is_empty())
            .ok_or_else(|| format!("Cannot encode key at position {}: {key_str:?}", index + 1))?
            .into_bytes();

        actions.push(match target {
            Some(pane_id) => Action::WriteToPaneId {
                key_with_modifier: Some(key),
                bytes,
                pane_id,
            },
            None => Action::Write {
                key_with_modifier: Some(key),
                bytes,
                is_kitty_keyboard_protocol: true,
            },
        });
    }
    Ok(actions)
}

/// Parse one key given as a command argument.
pub(crate) fn parse_key(key: &str) -> Result<KeyWithModifier, String> {
    KeyWithModifier::from_str(key).map_err(|error| format!("{error}\n{}", suggest_key_fix(key)))
}

fn suggest_key_fix(key_str: &str) -> String {
    if key_str.contains('-') {
        return "  Hint: Use spaces instead of hyphens (e.g., \"Ctrl a\" not \"Ctrl-a\")"
            .to_string();
    }

    if key_str.trim().is_empty() {
        return "  Hint: Key string cannot be empty".to_string();
    }

    let parts: Vec<&str> = key_str.split_whitespace().collect();
    if parts.len() > 1 {
        for part in &parts[..parts.len() - 1] {
            let lower = part.to_ascii_lowercase();
            if lower.starts_with("ctr") && lower != "ctrl" {
                return format!("  Hint: Did you mean \"Ctrl\" instead of \"{}\"?", part);
            }
            if !matches!(lower.as_str(), "ctrl" | "alt" | "shift" | "super") {
                return "  Hint: Valid modifiers are: Ctrl, Alt, Shift, Super".to_string();
            }
        }
    }

    "  Hint: Use format like \"Ctrl a\", \"Alt Shift F1\", or \"Enter\"".to_string()
}
