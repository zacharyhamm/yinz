//! Launch defaults and chooser options shared by native and plugin consumers.

use crate::provider::{provider, providers};

/// The branch a new one is cut from when the caller does not say.
///
/// A default rather than a probe of the repository's own HEAD: the modal has to
/// show *something* in the field before it knows which project is selected, and a
/// value that changed as you moved the project select would be worse than one you
/// can read and correct.
pub const DEFAULT_BASE: &str = "main";

/// Where worktrees go, relative to the repository's primary checkout.
pub const WORKTREE_PREFIX: &str = ".worktrees/";

/// The agents a chooser offers, in the order it should offer them.
///
/// Agent detection recognizes more kinds than the chooser and launch tool offer.
pub const OFFERED: &[&str] = &["codex", "claude", "pi", "cursor", "muse", "agy"];

pub fn offered() -> Vec<String> {
    OFFERED
        .iter()
        .map(|kind| (*kind).to_owned())
        .chain(providers().into_iter().map(|provider| provider.kind))
        .collect()
}

/// The permission modes `claude --permission-mode` accepts, plus `skip` for
/// `--dangerously-skip-permissions`.
pub const CLAUDE_PERMISSION_MODES: &[&str] = &[
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
    "skip",
];

/// The approval policies `codex --ask-for-approval` accepts, plus `full-auto` for
/// `--full-auto` and `skip` for `--dangerously-bypass-approvals-and-sandbox`.
pub const CODEX_PERMISSION_MODES: &[&str] = &[
    "untrusted",
    "on-failure",
    "on-request",
    "never",
    "full-auto",
    "skip",
];

/// `cursor-agent` has one switch: `--force`, which `skip` and `force` both name.
pub const CURSOR_PERMISSION_MODES: &[&str] = &["skip", "force"];

/// The approval modes `muse --approval-mode` accepts, plus `skip` for `--yolo`,
/// which disables approval and sandboxing and trusts the workspace - the closest
/// analog of Codex's bypass flag. A spawned pane's workspace is the fresh worktree
/// it was cut for, so the trust `--yolo` carries stays inside that checkout.
pub const MUSE_PERMISSION_MODES: &[&str] = &["untrusted", "on-request", "never", "skip"];

/// Antigravity modes: `accept-edits`, `plan`, and `skip` for `--dangerously-skip-permissions`.
pub const AGY_PERMISSION_MODES: &[&str] = &["accept-edits", "plan", "skip"];

/// pi has no permission modes of its own: permission gating is done by pi extensions
/// the user installs.
pub const PI_PERMISSION_MODES: &[&str] = &[];

/// Canonicalize an agent kind alias (e.g. "antigravity" -> "agy").
pub fn normalize_kind(kind: &str) -> &str {
    match kind {
        "antigravity" => "agy",
        other => other,
    }
}

/// The reasoning efforts a kind accepts, shared by the launcher and its chooser.
pub fn effort_levels(kind: Option<&str>) -> &'static [&'static str] {
    match kind.map(normalize_kind) {
        Some("codex") => &["none", "minimal", "low", "medium", "high", "xhigh"],
        Some("claude" | "cursor") => &["low", "medium", "high", "xhigh", "max"],
        Some("muse") => &[
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ],
        Some("agy") => &["low", "medium", "high", "max"],
        // pi's own spellings, plus the two the other kinds share: `none` for what pi
        // calls `off`, and `max`, which pi accepts and codex does not.
        Some("pi") => &["none", "minimal", "low", "medium", "high", "xhigh", "max"],
        _ => &[],
    }
}

fn owned(choices: std::collections::BTreeSet<&str>) -> Vec<String> {
    choices.into_iter().map(str::to_owned).collect()
}

/// Current effort choices, including plugin registrations.
pub fn effort_options(kind: &str) -> Vec<String> {
    if let Some(provider) = provider(kind) {
        return owned(provider.launch.effort_choices());
    }
    effort_levels(Some(kind))
        .iter()
        .map(|value| (*value).to_owned())
        .collect()
}

pub fn permission_modes(kind: &str) -> Vec<String> {
    if let Some(provider) = provider(kind) {
        return owned(provider.launch.permission_choices());
    }
    let modes = match normalize_kind(kind) {
        "codex" => CODEX_PERMISSION_MODES,
        "claude" => CLAUDE_PERMISSION_MODES,
        "cursor" => CURSOR_PERMISSION_MODES,
        "muse" => MUSE_PERMISSION_MODES,
        "agy" => AGY_PERMISSION_MODES,
        // pi's permission gating is its extensions', not a flag; the select offers
        // only the default, which is the truth of it.
        "pi" => PI_PERMISSION_MODES,
        _ => &[],
    };
    modes.iter().map(|value| (*value).to_owned()).collect()
}
