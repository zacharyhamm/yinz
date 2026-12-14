//! Naming a plugin in the user's plugin folder, for everything that writes one: `yinz plugins
//! write`, and agent's `plugin_write`, which spells the same rules in host paths.
//!
//! A name is `keys` or `folder/module` - a file, or one folder deep for a module a plugin
//! imports - and defaults to `<dir>/<name>.scm`. The CLI also accepts explicit Scheme
//! filenames. Path validation prevents a name from escaping the folder.

use std::path::{Component, Path, PathBuf};
use strum::IntoEnumIterator;
use yinz_types::data::PermissionType;
/// The store's own columns, and the prefix that makes a namespace a shared one. Re-exported
/// here because a plugin that writes plugins - and the guide's tests - check a source against
/// the same two rules the store itself enforces, and a second copy of either would drift.
pub use {
    yinz_types::plugin_data::RESERVED_ATTR_NAMES, yinz_types::plugin_data::SHARED_NAMESPACE_PREFIX,
};

/// The longest plugin name accepted, so a name cannot be used to build an unreasonable path.
pub const MAX_PLUGIN_NAME_LEN: usize = 64;

/// Whether a path names a Scheme plugin source.
///
/// ```
/// use std::path::Path;
/// use yinz_plugin_authoring::authoring::{is_script_plugin, edits::apply_edits};
///
/// assert!(is_script_plugin(Path::new("keys.scm")));
/// assert!(apply_edits("(load)", &[]).is_err());
/// ```
pub fn is_script_plugin(path: &Path) -> bool {
    use yinz_types::input::plugins::{plugin_entry, PluginEntry};
    plugin_entry(path) == PluginEntry::Steel
}

/// `<dir>/<name>.scm`, or an explicit Scheme filename, after validating the name.
pub fn resolve_plugin_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let (name, extension) = validated_name(name)?;
    if !dir.is_absolute() {
        return Err("the plugin folder is not an absolute path".to_owned());
    }
    let path = dir.join(format!("{name}.{extension}"));
    // Belt and braces: the rules above admit no `..`, and this says so a second way.
    if path.components().any(|c| matches!(c, Component::ParentDir)) || !path.starts_with(dir) {
        return Err(format!("{name:?} is not a plugin name"));
    }
    Ok(path)
}

/// Validate managed input independently of any configured filesystem root.
pub fn validated_name(name: &str) -> Result<(&str, &str), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name is required and must not be empty".to_owned());
    }
    let (name, extension) = match name.rsplit_once('.') {
        Some((stem, ext @ ("scm" | "ss" | "sld"))) => (stem, ext),
        Some((_, "lua")) => {
            return Err("Lua plugins are no longer supported; migrate to Steel Scheme".into())
        },
        _ => (name, "scm"),
    };
    if name.len() > MAX_PLUGIN_NAME_LEN {
        return Err(format!(
            "a plugin name may be at most {MAX_PLUGIN_NAME_LEN} characters"
        ));
    }
    let components: Vec<&str> = name.split('/').collect();
    if components.len() > 2 {
        return Err(format!(
            "{name:?} is not a plugin name: at most one folder, for a module a plugin requires"
        ));
    }
    for component in &components {
        if component.is_empty() || *component == "." || *component == ".." {
            return Err(format!("{name:?} is not a plugin name"));
        }
        // One rule that refuses `\`, NUL, spaces and every traversal at once.
        if !component
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(
                "a plugin name is a file name, or folder/file: letters, digits, '.', '_' and \
                 '-' only"
                    .to_owned(),
            );
        }
        // Never option-shaped, whatever a shell later does with it.
        if component.starts_with('-') {
            return Err("a plugin name may not start with '-'".to_owned());
        }
    }
    Ok((name, extension))
}

/// The backup a write keeps of the file it replaces: `keys` becomes `keys.bak`, which is
/// `keys.bak.scm` on disk and `plugin_read name=keys.bak` from a tool.
///
/// A sibling rather than a dotfile or a folder of versions: one previous version is what a
/// rewrite that lost a feature needs, and naming it as a plugin name means every rule that
/// already governs a plugin path governs this one too - including the refusal to write through
/// a symlink.
pub fn backup_name(name: &str) -> String {
    let name = name.trim();
    if let Some((stem, extension @ ("scm" | "ss" | "sld"))) = name.rsplit_once('.') {
        return format!("{stem}.bak.{extension}");
    }
    format!("{name}.bak")
}

/// Whether `name` names a backup rather than a plugin, so a listing can leave it out.
pub fn is_backup_name(name: &str) -> bool {
    let name = name.trim();
    let name = if is_script_plugin(Path::new(name)) {
        name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name)
    } else {
        name
    };
    name.ends_with(".bak")
}

fn parse_permission(name: &str) -> Option<PermissionType> {
    let pascal: String = name
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect();
    pascal.parse::<PermissionType>().ok()
}

/// Permissions as a plugin author spells them: `read_files`, not `ReadFiles`.
pub fn permission_names(permissions: &[PermissionType]) -> Vec<String> {
    permissions.iter().map(|p| permission_name(*p)).collect()
}

/// One permission, spelled the way a plugin asks for it.
pub fn permission_name(permission: PermissionType) -> String {
    let mut out = String::new();
    for (i, c) in permission.to_string().chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// Every permission a plugin may ask for, in the spelling it asks for it.
pub fn all_permission_names() -> Vec<String> {
    PermissionType::iter().map(permission_name).collect()
}

/// [`nearest_permission`] for a name in either spelling, answering the permission itself so
/// the caller can spell the suggestion its own way (`ReadFiles` for Scheme).
pub fn nearest_permission_type(typo: &str) -> Option<PermissionType> {
    let mut snake = String::new();
    for (i, c) in typo.trim().chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            snake.push('_');
        }
        snake.push(c.to_ascii_lowercase());
    }
    nearest_permission(&snake).and_then(|name| parse_permission(&name))
}

/// The known permission closest to `typo`, when one is close enough to name in a suggestion.
///
/// Ranked by shared words before edit distance, because these names are compounds and the word
/// someone got right says more than the letters they got wrong: `shared_data` is one word away
/// from `shared_plugin_data` and six letters away from `plugin_data`, and it is the first of
/// those that they meant.
fn nearest_permission(typo: &str) -> Option<String> {
    let words: Vec<&str> = typo.split('_').filter(|word| !word.is_empty()).collect();
    let mut best: Option<(usize, usize, String)> = None;
    for candidate in all_permission_names() {
        let shared = candidate
            .split('_')
            .filter(|word| words.contains(word))
            .count();
        let distance = edit_distance(typo, &candidate);
        let better = best
            .as_ref()
            .is_none_or(|(s, d, _)| shared > *s || (shared == *s && distance < *d));
        if better {
            best = Some((shared, distance, candidate));
        }
    }
    // No word in common and far enough away, and a suggestion is a guess: `weather` is not a
    // misspelling of anything.
    best.filter(|(shared, distance, name)| *shared > 0 || *distance * 2 <= name.len())
        .map(|(_, _, name)| name)
}

/// Levenshtein distance, for suggesting the permission someone meant.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            let next = (row[j] + 1).min(row[j + 1] + 1).min(previous + cost);
            previous = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

pub use yinz_types::authoring::{
    OutlineEntry, OutlineKind, PluginCheckMode, PluginCheckReport, PluginTestKind,
    PluginTestOptions, PluginTestReport, PluginTestResult,
};

#[cfg(test)]
#[path = "unit/authoring_tests.rs"]
mod tests;

pub mod edits;
