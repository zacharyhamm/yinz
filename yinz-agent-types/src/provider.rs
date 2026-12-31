//! Agent behavior registered by plugins and shared with host and guest callers.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path},
    sync::{Arc, LazyLock, RwLock},
};
use yinz_core::keys::KeyWithModifier;

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentProvider {
    pub kind: String,
    pub executable: String,
    pub aliases: Vec<String>,
    pub launch: AgentLaunch,
    pub restart: Option<AgentRestart>,
    /// Absent when lifecycle reporting exists without reliable prompt submission.
    pub input: Option<AgentInput>,
    pub hooks: Vec<AgentHookArtifact>,
    /// Where `yinz skills install` puts skills for this agent. Only the offline manifest reader
    /// sees it: [`register`] drops it, because older plugins reject unknown provider fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub skills: Option<AgentSkillsDirectory>,
}

/// Argument templates are argv elements, never shell commands. `{value}` is substituted
/// inside an element without splitting it. An empty template rejects that operation, unless
/// an environment template covers the same option.
///
/// Environment templates map variable names to values with the same `{value}` substitution.
/// They work beside or instead of the argument templates for the model, effort and permission
/// mode. Empty ones are left out of JSON, because released readers reject unknown fields.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentLaunch {
    pub args: Vec<String>,
    pub model_args: Vec<String>,
    pub prompt_args: Vec<String>,
    pub resume_args: Vec<String>,
    pub resume_last_args: Vec<String>,
    pub resume_before_args: bool,
    pub permissions: BTreeMap<String, Vec<String>>,
    pub permission_descriptions: BTreeMap<String, String>,
    pub efforts: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub model_env: EnvTemplate,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub effort_env: BTreeMap<String, EnvTemplate>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub permission_env: BTreeMap<String, EnvTemplate>,
}

/// Variable names and their value templates.
pub type EnvTemplate = BTreeMap<String, String>;

const MAX_ENV_ENTRIES: usize = 64;
const MAX_ENV_NAME: usize = 128;

impl AgentLaunch {
    /// Efforts declared through arguments, the environment or both.
    pub fn effort_choices(&self) -> BTreeSet<&str> {
        choices(&self.efforts, &self.effort_env)
    }

    /// Permission modes declared through arguments, the environment or both.
    pub fn permission_choices(&self) -> BTreeSet<&str> {
        choices(&self.permissions, &self.permission_env)
    }

    pub fn has_environment(&self) -> bool {
        !self.model_env.is_empty() || !self.effort_env.is_empty() || !self.permission_env.is_empty()
    }

    /// Whether only the environment templates declare this permission mode.
    pub fn is_environment_permission(&self, mode: &str) -> bool {
        self.permission_env.contains_key(mode) && !self.permissions.contains_key(mode)
    }

    /// Remove the fields that a peer without environment support would reject, and the
    /// descriptions of the permission modes that go with them.
    pub fn clear_environment(&mut self) {
        let mut descriptions = std::mem::take(&mut self.permission_descriptions);
        descriptions.retain(|mode, _| !self.is_environment_permission(mode));
        self.permission_descriptions = descriptions;
        self.model_env.clear();
        self.effort_env.clear();
        self.permission_env.clear();
    }

    /// Every variable that some choice of an option declares.
    pub fn declared_environment(&self) -> BTreeSet<&str> {
        self.model_env
            .keys()
            .chain(self.effort_env.values().flat_map(BTreeMap::keys))
            .chain(self.permission_env.values().flat_map(BTreeMap::keys))
            .map(String::as_str)
            .collect()
    }

    fn validate_environment(&self) -> Result<(), String> {
        let mut owners = BTreeMap::new();
        let options = [
            ("model", vec![&self.model_env]),
            ("effort", self.effort_env.values().collect()),
            ("permission mode", self.permission_env.values().collect()),
        ];
        for (option, templates) in options {
            for template in templates {
                if template.len() > MAX_ENV_ENTRIES {
                    return Err(format!(
                        "agent {option} environment template has more than {MAX_ENV_ENTRIES} variables"
                    ));
                }
                for (name, value) in template {
                    if name.len() > MAX_ENV_NAME || !valid_environment_name(name) {
                        return Err(format!(
                            "agent {option} environment template has an invalid variable name {name:?}"
                        ));
                    }
                    if reserved_environment(name) {
                        return Err(format!(
                            "agent {option} environment template cannot set reserved variable {name}"
                        ));
                    }
                    if value.len() > 8192 || value.contains('\0') {
                        return Err(format!(
                            "agent {option} environment template for {name} exceeds 8192 bytes or contains NUL"
                        ));
                    }
                    if let Some(owner) = owners.insert(name, option)
                        && owner != option
                    {
                        return Err(format!(
                            "agent environment variable {name} is declared for both {owner} and {option}"
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

fn choices<'a>(
    args: &'a BTreeMap<String, Vec<String>>,
    env: &'a BTreeMap<String, EnvTemplate>,
) -> BTreeSet<&'a str> {
    args.keys().chain(env.keys()).map(String::as_str).collect()
}

/// Whether a shell could assign this environment variable name.
pub fn valid_environment_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Variables that Yinz or a Bubblewrap environment sets itself.
pub fn reserved_environment(name: &str) -> bool {
    name.starts_with("YINZ_")
        || matches!(
            name,
            "HOME"
                | "PATH"
                | "TMPDIR"
                | "XDG_RUNTIME_DIR"
                | "XDG_CONFIG_HOME"
                | "XDG_CACHE_HOME"
                | "XDG_DATA_HOME"
                | "CARGO_TARGET_DIR"
        )
}

/// Explicit argv grammar for restarting without replaying the previous prompt/session.
/// Unknown options and ambiguous positionals are errors.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentRestart {
    pub values: Vec<String>,
    pub switches: Vec<String>,
    pub inline_values: Vec<String>,
    pub forbidden_commands: Vec<String>,
    pub remove_values: Vec<String>,
    pub remove_switches: Vec<String>,
    pub remove_optional_values: Vec<String>,
    pub keep_positionals: bool,
    pub max_positionals: usize,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentInput {
    /// Clears the whole composer after a marker paste, before each explicit prompt.
    pub clear_key: String,
    pub submit_key: String,
    pub submit_delay_ms: u64,
    pub paste_prefix: String,
    pub command_prefixes: Vec<String>,
    pub newline: String,
    /// The web app may send `/command arguments`: Yinz types the name and pastes the rest.
    /// Left out of JSON when unset, because released readers reject unknown fields.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub slash_commands: bool,
    /// The exact slash command that starts a new conversation in place. The web app recognizes
    /// commands by their slash. Left out of JSON when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub reset_command: Option<String>,
    /// What happens to text submitted while a turn runs. Absent when the agent must be idle.
    /// Left out of JSON when unset, because released readers reject unknown fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub mid_turn: Option<MidTurnInput>,
    /// Whether `clear_key` only edits the composer while a turn runs, without interrupting it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clear_key_mid_turn: bool,
}

/// How an agent takes text that is submitted while its turn runs.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidTurnInput {
    /// The text joins the running turn and is reported with its turn ID.
    Joins,
    /// The text waits for the next turn and is reported with that turn's ID.
    Queued,
}

impl Default for AgentInput {
    fn default() -> Self {
        Self {
            clear_key: "Ctrl c".into(),
            submit_key: "Enter".into(),
            submit_delay_ms: 100,
            paste_prefix: String::new(),
            command_prefixes: vec!["/".into()],
            newline: "\n".into(),
            slash_commands: false,
            reset_command: None,
            mid_turn: None,
            clear_key_mid_turn: false,
        }
    }
}

impl AgentInput {
    pub fn is_command_prompt(&self, prompt: &str) -> bool {
        self.command_prefixes
            .iter()
            .any(|prefix| prompt.trim_start().starts_with(prefix))
    }

    /// Whether `prompt` is exactly the declared reset command.
    pub fn is_reset(&self, prompt: &str) -> bool {
        self.reset_command.as_deref() == Some(prompt)
    }

    /// Whether this declares fields that a plugin protocol peer must negotiate.
    fn has_negotiated_fields(&self) -> bool {
        self.slash_commands
            || self.reset_command.is_some()
            || self.mid_turn.is_some()
            || self.clear_key_mid_turn
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentHookBase {
    #[default]
    Config,
    Home,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentHookArtifact {
    pub base: AgentHookBase,
    pub path: String,
    pub content: String,
    pub marker: String,
    pub executable: bool,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentSkillsDirectory {
    pub base: AgentHookBase,
    pub path: String,
}

impl AgentProvider {
    /// Whether this declares fields that a peer reads only after negotiating them.
    pub fn has_negotiated_fields(&self) -> bool {
        self.launch.has_environment()
            || self
                .input
                .as_ref()
                .is_some_and(AgentInput::has_negotiated_fields)
    }

    /// Remove the fields that a peer without them would reject.
    pub fn clear_negotiated_fields(&mut self) {
        self.launch.clear_environment();
        if let Some(input) = &mut self.input {
            input.slash_commands = false;
            input.reset_command = None;
            input.mid_turn = None;
            input.clear_key_mid_turn = false;
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_kind(&self.kind) || super::KINDS.contains(&self.kind.as_str()) {
            return Err("agent provider kind must be a new lowercase name of 1–32 letters, digits, underscores or hyphens".into());
        }
        if self.executable.is_empty()
            || self.executable.len() > 4096
            || self.executable.chars().any(char::is_control)
        {
            return Err(
                "agent provider executable must be a nonempty path without control characters"
                    .into(),
            );
        }
        if self.aliases.len() > 64 || self.aliases.iter().any(|alias| !valid_kind(alias)) {
            return Err("agent provider aliases must be lowercase agent names (at most 64)".into());
        }
        for name in self.names() {
            let normalized = name.to_ascii_lowercase();
            let name = normalized.as_str();
            let stem = name.split('.').next().unwrap_or_default();
            if [name, stem].iter().any(|candidate| {
                super::SHELLS.contains(candidate)
                    || super::hooks::INTERPRETERS.contains(candidate)
                    || matches!(*candidate, "env" | "yinz")
            }) {
                return Err(format!(
                    "agent provider cannot identify generic shell or interpreter {name:?}"
                ));
            }
            for candidate in [name, stem, stem.split('-').next().unwrap_or_default()] {
                if super::KINDS.contains(&candidate) || candidate == "antigravity" {
                    return Err(format!(
                        "agent provider name {name:?} conflicts with a builtin"
                    ));
                }
            }
        }
        let templates = [
            &self.launch.args,
            &self.launch.model_args,
            &self.launch.prompt_args,
            &self.launch.resume_args,
            &self.launch.resume_last_args,
        ];
        for args in templates
            .into_iter()
            .chain(self.launch.permissions.values())
            .chain(self.launch.efforts.values())
        {
            if args.len() > 128
                || args
                    .iter()
                    .any(|arg| arg.len() > 8192 || arg.contains('\0'))
            {
                return Err("agent argument templates exceed their limits or contain NUL".into());
            }
        }
        self.launch.validate_environment()?;
        let modes = self.launch.permission_choices();
        let efforts = self.launch.effort_choices();
        if modes.len() > 64
            || efforts.len() > 64
            || modes.iter().chain(&efforts).any(|name| {
                name.is_empty() || name.len() > 64 || name.chars().any(char::is_control)
            })
        {
            return Err("agent option names exceed their limits".into());
        }
        if self
            .launch
            .permission_descriptions
            .iter()
            .any(|(mode, description)| {
                !modes.contains(mode.as_str())
                    || description.len() > 128
                    || description.chars().any(char::is_control)
            })
        {
            return Err(
                "agent permission descriptions must name a declared mode and fit in 128 characters"
                    .into(),
            );
        }
        if let Some(restart) = &self.restart {
            let groups = [
                &restart.values,
                &restart.switches,
                &restart.inline_values,
                &restart.remove_values,
                &restart.remove_switches,
                &restart.remove_optional_values,
            ];
            let mut seen = std::collections::BTreeSet::new();
            for flags in groups {
                if flags.len() > 256
                    || flags.iter().any(|flag| {
                        !flag.starts_with('-')
                            || flag.len() < 2
                            || flag.len() > 128
                            || flag.contains(['=', ' ', '\t', '\n', '\r', '\0'])
                            || !seen.insert(flag)
                    })
                {
                    return Err("agent restart flags must be distinct bounded option names".into());
                }
            }
            if restart.max_positionals > 128
                || restart.forbidden_commands.len() > 256
                || restart.forbidden_commands.iter().any(|command| {
                    command.is_empty()
                        || command.len() > 128
                        || command.chars().any(char::is_control)
                })
            {
                return Err("agent restart grammar exceeds its limits".into());
            }
        }
        if let Some(input) = &self.input
            && (input.clear_key.parse::<KeyWithModifier>().is_err()
                || input.submit_key.parse::<KeyWithModifier>().is_err()
                || input.submit_delay_ms > 10_000
                || input.paste_prefix.len() > 4096
                || input.paste_prefix.chars().any(char::is_control)
                || input.command_prefixes.len() > 32
                || input.command_prefixes.iter().any(|prefix| {
                    prefix.is_empty() || prefix.len() > 32 || prefix.chars().any(char::is_control)
                })
                || !matches!(input.newline.as_str(), "\n" | "\r" | "\r\n"))
        {
            return Err("agent input settings are invalid or exceed their limits".into());
        }
        if let Some(command) = self
            .input
            .as_ref()
            .and_then(|input| input.reset_command.as_deref())
            && (command
                .strip_prefix('/')
                .is_none_or(|name| name.is_empty() || name.starts_with(char::is_whitespace))
                || command.len() > 128
                || command.trim_end() != command
                || command.chars().any(char::is_control))
        {
            return Err("agent reset command must be a slash command of at most 128 bytes on one line without surrounding whitespace".into());
        }
        if let Some(input) = &self.input
            && input.clear_key_mid_turn
            && input.mid_turn.is_none()
        {
            return Err("agent input clear_key_mid_turn requires mid_turn".into());
        }
        if self.hooks.len() > 16 {
            return Err("agent provider has too many hook artifacts".into());
        }
        for hook in &self.hooks {
            if !valid_relative_path(&hook.path)
                || hook.marker.is_empty()
                || hook.marker.len() > 256
                || hook.marker.chars().any(char::is_control)
                || hook.content.len() > 1024 * 1024
                || hook.content.contains('\0')
                || !hook.content.contains(&hook.marker)
            {
                return Err("agent hook artifacts require a relative path, a marker present in the content, and at most 1 MiB of text".into());
            }
        }
        if let Some(skills) = &self.skills
            && !valid_relative_path(&skills.path)
        {
            return Err("agent skills directory must be a relative path without `..`".into());
        }
        if serde_json::to_vec(self)
            .map_err(|error| format!("serialize agent provider: {error}"))?
            .len()
            > 2 * 1024 * 1024
        {
            return Err("agent provider exceeds 2 MiB".into());
        }
        Ok(())
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.kind.as_str())
            .chain(std::iter::once(super::program(&self.executable)))
            .chain(self.aliases.iter().map(String::as_str))
    }
}

/// Whether a declared path stays inside its home or config base.
fn valid_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
}

/// Check the syntax of a provider kind without consulting the registry.
pub fn valid_kind(kind: &str) -> bool {
    (1..=32).contains(&kind.len())
        && kind
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

/// Expand one argv template without interpreting shell syntax.
pub fn expand_args(template: &[String], value: &str) -> Vec<String> {
    template
        .iter()
        .map(|arg| arg.replace("{value}", value))
        .collect()
}

/// Expand one environment template. Names are fixed, only values take the choice.
pub fn expand_env(template: &EnvTemplate, value: &str) -> BTreeMap<String, String> {
    template
        .iter()
        .map(|(name, template)| (name.clone(), template.replace("{value}", value)))
        .collect()
}

type Registry = BTreeMap<String, (u64, Arc<AgentProvider>)>;
const MAX_REGISTRY_BYTES: usize = 8 * 1024 * 1024;

static REGISTRY: LazyLock<RwLock<Registry>> = LazyLock::new(|| RwLock::new(BTreeMap::new()));

thread_local! {
    static MODEL_SNAPSHOT: std::cell::RefCell<Option<Vec<Arc<AgentProvider>>>> = const { std::cell::RefCell::new(None) };
    static CACHED_MODEL_PROVIDERS: std::cell::RefCell<Vec<Arc<AgentProvider>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Evaluate a pure model against an explicit provider snapshot, without changing the host registry.
/// Nesting and unwinding restore the caller's context; other threads never observe it.
pub fn with_snapshot<T>(providers: &[AgentProvider], evaluate: impl FnOnce() -> T) -> T {
    let providers = if providers.is_empty() {
        Vec::new()
    } else {
        CACHED_MODEL_PROVIDERS.with(|cached| {
            let mut cached = cached.borrow_mut();
            if cached.len() != providers.len()
                || !cached
                    .iter()
                    .zip(providers)
                    .all(|(old, new)| old.as_ref() == new)
            {
                *cached = providers.iter().cloned().map(Arc::new).collect();
            }
            cached.clone()
        })
    };
    evaluate_snapshot(providers, evaluate)
}

/// Pin command detection and input grammar for one synchronous preparation.
pub fn with_current_snapshot<T>(evaluate: impl FnOnce() -> T) -> T {
    if MODEL_SNAPSHOT.with(|snapshot| snapshot.borrow().is_some()) {
        return evaluate();
    }
    let providers = REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .map(|(_, provider)| Arc::clone(provider))
        .collect();
    evaluate_snapshot(providers, evaluate)
}

fn evaluate_snapshot<T>(providers: Vec<Arc<AgentProvider>>, evaluate: impl FnOnce() -> T) -> T {
    struct Restore(Option<Vec<Arc<AgentProvider>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            MODEL_SNAPSHOT.with(|snapshot| *snapshot.borrow_mut() = self.0.take());
        }
    }
    let previous = MODEL_SNAPSHOT.with(|snapshot| snapshot.replace(Some(providers)));
    let _restore = Restore(previous);
    evaluate()
}

/// Recorded identities are canonical strings, never executable names.
pub fn registered_provider(kind: &str) -> Option<Arc<AgentProvider>> {
    if let Some(found) = MODEL_SNAPSHOT.with(|snapshot| {
        snapshot.borrow().as_ref().map(|providers| {
            providers
                .iter()
                .find(|provider| provider.kind == kind)
                .cloned()
        })
    }) {
        return found;
    }
    REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(kind)
        .map(|(_, provider)| Arc::clone(provider))
}

/// Find canonical kinds, executable names, or declared aliases. Returned snapshots remain
/// valid after the owning plugin reloads or unloads.
pub fn provider(kind: &str) -> Option<Arc<AgentProvider>> {
    let name = super::program(kind).to_ascii_lowercase();
    if let Some(found) = MODEL_SNAPSHOT.with(|snapshot| {
        snapshot.borrow().as_ref().map(|providers| {
            providers
                .iter()
                .find(|provider| {
                    provider
                        .names()
                        .any(|candidate| candidate.eq_ignore_ascii_case(&name))
                })
                .cloned()
        })
    }) {
        return found;
    }
    let registry = REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    registry.values().find_map(|(_, provider)| {
        provider
            .names()
            .any(|candidate| candidate.eq_ignore_ascii_case(&name))
            .then(|| Arc::clone(provider))
    })
}

pub fn providers() -> Vec<AgentProvider> {
    if let Some(providers) = MODEL_SNAPSHOT.with(|snapshot| {
        snapshot.borrow().as_ref().map(|providers| {
            providers
                .iter()
                .map(|provider| provider.as_ref().clone())
                .collect()
        })
    }) {
        return providers;
    }
    REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .map(|(_, provider)| provider.as_ref().clone())
        .collect()
}

pub fn register(owner: u64, provider: AgentProvider) -> Result<(), String> {
    provider.validate()?;
    let mut registry = REGISTRY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    insert(&mut registry, owner, provider)
}

fn insert(registry: &mut Registry, owner: u64, mut provider: AgentProvider) -> Result<(), String> {
    // Registered providers are sent to plugins, and older ones reject this field.
    provider.skills = None;
    if registry.len() >= 128 && !registry.contains_key(&provider.kind) {
        return Err("at most 128 agent providers may be registered".into());
    }
    for (kind, (existing_owner, existing)) in registry.iter() {
        if kind == &provider.kind && *existing_owner == owner {
            continue;
        }
        if provider.names().any(|name| {
            existing
                .names()
                .any(|other| name.eq_ignore_ascii_case(other))
        }) {
            return Err(format!(
                "agent provider conflicts with registered provider {kind}"
            ));
        }
    }
    let encoded_len = |provider: &AgentProvider| {
        serde_json::to_vec(provider)
            .map(|encoded| encoded.len() + 1)
            .map_err(|error| format!("serialize agent provider: {error}"))
    };
    let mut bytes = encoded_len(&provider)? + 2;
    for (kind, (_, existing)) in registry.iter() {
        if kind != &provider.kind {
            bytes += encoded_len(existing)?;
        }
        if bytes > MAX_REGISTRY_BYTES {
            return Err("agent provider registry exceeds 8 MiB".into());
        }
    }
    registry.insert(provider.kind.clone(), (owner, Arc::new(provider)));
    Ok(())
}

/// Owner zero is reserved for host snapshots; running plugins use their generation.
pub fn unregister_owner(owner: u64) -> bool {
    let mut registry = REGISTRY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = registry.len();
    if owner != 0 {
        registry.retain(|_, (registered_owner, _)| *registered_owner != owner);
    }
    registry.len() != before
}

/// Atomically replace the local descriptor snapshot.
pub fn replace_snapshot(providers: Vec<AgentProvider>) -> Result<(), String> {
    let mut registry = BTreeMap::new();
    for provider in providers {
        provider.validate()?;
        if registry.contains_key(&provider.kind) {
            return Err(format!(
                "duplicate agent provider {} in snapshot",
                provider.kind
            ));
        }
        insert(&mut registry, 0, provider)?;
    }
    *REGISTRY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = registry;
    Ok(())
}

#[cfg(test)]
#[path = "unit/provider_tests.rs"]
mod tests;
