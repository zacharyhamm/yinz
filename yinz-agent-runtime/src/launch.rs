//! Starting a coding agent: what to run, and what Git setup to do first.
//!
//! Three callers ask for the same thing by three different routes — the `new-agent`
//! modal, where a person fills in a form; agent's `agent_spawn` tool, where a model fills in
//! a JSON object; and a Scheme plugin's `yinz-agent-spawn`, which the server answers
//! through `PluginCommand::SpawnAgent`. All of them mean "start `claude` on a fresh worktree
//! off `main`", and none has any business deciding separately what that means: a default
//! base branch that drifted, or a `cursor` that ran `cursor` on one path and `cursor-agent`
//! on the other, would be a difference nobody asked for and nobody would find until it bit.
//!
//! So the decision lives here, once, in the crate every caller already links.
//! [`AgentSpawnSpec`] (aliased [`Spec`]) is the request in terms every caller can fill in and
//! [`plan`] turns it into the pair Yinz wants. Everything here is pure and tests on the
//! host triple; the host call that acts on the plan is the server's `spawn_agent` handler.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub use yinz_types::agent::launch::options::{
    effort_levels, effort_options, normalize_kind, offered, permission_modes, AGY_PERMISSION_MODES,
    CLAUDE_PERMISSION_MODES, CODEX_PERMISSION_MODES, CURSOR_PERMISSION_MODES, DEFAULT_BASE,
    MUSE_PERMISSION_MODES, OFFERED, PI_PERMISSION_MODES, WORKTREE_PREFIX,
};
use yinz_types::agent::provider::{expand_env, provider, AgentProvider};

use yinz_types::{
    agent::AgentSpawnSpec,
    command::{CommandToRun, GitCheckout, PaneTarget},
};

/// The request, as every caller spells it. See [`AgentSpawnSpec`] for the fields.
pub type Spec = AgentSpawnSpec;

/// The provider chosen for a launch before reserving a pane.
pub enum OfferedProvider {
    Builtin(&'static str),
    Custom(Arc<AgentProvider>),
}

impl OfferedProvider {
    /// Resolve only canonical kinds offered in the chooser.
    pub fn resolve(kind: &str) -> Option<Self> {
        if let Some(&builtin) = OFFERED.iter().find(|&&builtin| builtin == kind) {
            return Some(Self::Builtin(builtin));
        }
        crate::provider::registered_provider(kind).map(Self::Custom)
    }

    /// A live pane can report a recognized builtin that the new-agent picker omits.
    pub fn from_live_agent(kind: &str) -> Option<Self> {
        Self::resolve(kind).or_else(|| {
            yinz_types::agent::KINDS
                .iter()
                .copied()
                .find(|&builtin| builtin == kind)
                .map(Self::Builtin)
        })
    }

    /// Plan with the selected executable and argument grammar for the entire launch.
    pub fn plan(&self, spec: &Spec) -> Result<(CommandToRun, GitCheckout), String> {
        let (kind, provider, program) = match self {
            Self::Builtin(kind) => (*kind, None, builtin_binary_for(kind)),
            Self::Custom(provider) => (
                provider.kind.as_str(),
                Some(provider.as_ref()),
                provider.executable.as_str(),
            ),
        };
        plan_command(spec, Some(kind), provider, program.to_owned(), false)
    }
}

/// Fresh conversation in an existing pane's location, with target-appropriate hooks.
pub fn command_in_context(
    kind: &str,
    cwd: Option<std::path::PathBuf>,
    target: PaneTarget,
) -> Result<yinz_types::command::CommandToRun, String> {
    let (command, _) = plan(&Spec {
        kind: Some(kind.to_owned()),
        hooks: Some(!target.is_remote()),
        ..Default::default()
    })?;
    Ok(yinz_types::command::CommandToRun {
        cwd,
        target,
        ..command
    })
}

/// The program a kind runs.
///
/// Identity for all but one: `cursor` ships its agent as `cursor-agent`, and the bare
/// `cursor` on the path is the editor. The mapping is here rather than at each call
/// site because there used to be two copies of it and they were one release apart from
/// disagreeing.
pub fn binary_for(kind: &str) -> String {
    if let Some(provider) = yinz_types::agent::provider::provider(kind) {
        return provider.executable.clone();
    }
    builtin_binary_for(kind).to_owned()
}

fn builtin_binary_for(kind: &str) -> &str {
    match normalize_kind(kind) {
        "cursor" => "cursor-agent",
        other => other,
    }
}

/// The agent dialect, independently of the executable used to launch it.
/// Explicit kinds and executable aliases share detection's canonical spelling.
pub fn kind_for_spec(spec: &Spec) -> Option<String> {
    trimmed(&spec.kind)
        .map(|kind| {
            yinz_types::agent::kind_of(kind)
                .unwrap_or_else(|| normalize_kind(&kind.to_lowercase()).to_owned())
        })
        .or_else(|| {
            let command = trimmed(&spec.command)?;
            yinz_types::agent::kind_from_program_and_args(std::path::Path::new(command), &spec.args)
        })
}

/// Route a Codex UI through the pane-aware launcher, retaining its original arguments.
pub fn wrap_codex(program: String, args: Vec<String>) -> (String, Vec<String>) {
    wrap_agent_launcher("codex", program, args)
}

/// Route a Muse session through the pane-aware launcher, retaining its original
/// arguments. Muse hooks run with a filtered environment, so the session id, not
/// an inherited pane variable, routes reports back to the pane - the same reason
/// Codex is wrapped.
pub fn wrap_muse(program: String, args: Vec<String>) -> (String, Vec<String>) {
    wrap_agent_launcher("muse", program, args)
}

fn wrap_agent_launcher(
    launcher: &str,
    program: String,
    args: Vec<String>,
) -> (String, Vec<String>) {
    let mut wrapped = vec![
        "agent".to_owned(),
        launcher.to_owned(),
        "--command".to_owned(),
        program,
        "--".to_owned(),
    ];
    wrapped.extend(args);
    ("yinz".to_owned(), wrapped)
}

/// Where a branch's worktree goes: `<dir>/<branch>`, with [`WORKTREE_PREFIX`] for a caller
/// who does not name a directory.
///
/// The branch is the whole of the last component, and there is no way to ask for anything
/// else — a caller chooses where a worktree is *placed*, never what it is called. A worktree
/// whose name and branch disagree is a folder nobody can identify from either half, and it
/// used to be one tool call away.
pub fn worktree_path_in(dir: Option<&str>, branch: &str) -> String {
    let dir = dir
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .unwrap_or(WORKTREE_PREFIX);
    format!("{}/{branch}", dir.trim_end_matches('/'))
}

/// The arguments a kind's program takes for what a [`Spec`] asks, as `(leading, flags)`:
/// `leading` goes before the caller's own arguments (a `resume` subcommand), `flags` after
/// them and before the prompt.
///
/// One table, verified against each program's `--help`. A mode a kind does not have is an
/// error naming the ones it does, never silently dropped: a caller who asked for permissions
/// off and got an agent that asks would not find out until it stalled.
pub fn shape_args(kind: Option<&str>, spec: &Spec) -> Result<(Vec<String>, Vec<String>), String> {
    let kind = kind.map(normalize_kind);
    if let Some(provider) = kind.and_then(yinz_types::agent::provider::provider) {
        return provider_args(&provider, spec);
    }
    builtin_shape_args(kind, spec)
}

fn builtin_shape_args(
    kind: Option<&str>,
    spec: &Spec,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut leading = Vec::new();
    let mut flags = Vec::new();
    let mut model = trimmed(&spec.model).map(str::to_owned);
    if let (Some("codex"), Some(model)) = (kind, model.as_deref()) {
        // ponytail: catch Claude shorthand; broader validation needs the configured
        // provider's catalog, not an allowlist that rejects custom model IDs.
        let alias = model.to_ascii_lowercase();
        let alias = alias.strip_suffix("[1m]").unwrap_or(&alias);
        if matches!(alias, "haiku" | "sonnet" | "opus" | "opusplan") {
            return Err(format!(
                "Codex does not support Claude model alias {model:?}; use --kind claude or a Codex model ID"
            ));
        }
    }
    if let Some(effort) = trimmed(&spec.effort) {
        let accepted = effort_levels(kind);
        if !accepted.contains(&effort) {
            return Err(format!(
                "{} does not support effort {effort:?}; accepted: {}",
                kind.unwrap_or("this command"),
                accepted.join(", ")
            ));
        }
        match kind {
            Some("codex") => flags.extend([
                "-c".to_owned(),
                format!("model_reasoning_effort=\"{effort}\""),
            ]),
            Some("claude" | "agy") => flags.extend(["--effort".to_owned(), effort.to_owned()]),
            Some("muse") => flags.extend(["--reasoning-effort".to_owned(), effort.to_owned()]),
            // pi spells the levels the same way, except the one the other kinds call
            // `none`: pi's own word for it is `off`.
            Some("pi") => flags.extend([
                "--thinking".to_owned(),
                if effort == "none" {
                    "off".to_owned()
                } else {
                    effort.to_owned()
                },
            ]),
            Some("cursor") => {
                let value = model
                    .as_mut()
                    .ok_or("Cursor effort requires an explicit model")?;
                if value.contains(['[', ']']) {
                    return Err(
                        "Cursor effort requires a model without bracket overrides".to_owned()
                    );
                }
                value.push_str(&format!("[effort={effort}]"));
            },
            _ => unreachable!(),
        }
    }
    if let Some(model) = model {
        flags.push("--model".to_owned());
        flags.push(model);
    }
    let mode = trimmed(&spec.permission_mode);
    let resume = trimmed(&spec.resume);
    let hooks = spec.hooks.unwrap_or(true);
    let unknown_mode = |accepted: &[&str], mode: &str| {
        Err(format!(
            "{kind} has no permission mode {mode:?}; it accepts: {}",
            accepted.join(", "),
            kind = kind.unwrap_or("this command"),
        ))
    };
    match kind {
        Some("claude") => {
            match mode {
                None => {},
                Some("skip") => flags.push("--dangerously-skip-permissions".to_owned()),
                Some(mode) if CLAUDE_PERMISSION_MODES.contains(&mode) => {
                    flags.push("--permission-mode".to_owned());
                    flags.push(mode.to_owned());
                },
                Some(mode) => return unknown_mode(CLAUDE_PERMISSION_MODES, mode),
            }
            match resume {
                None => {},
                Some("last") => flags.push("--continue".to_owned()),
                Some(id) => {
                    flags.push("--resume".to_owned());
                    flags.push(id.to_owned());
                },
            }
            if hooks {
                // The hooks that make the pane report its own state, handed over whole:
                // no script, no settings file, and nothing to install first.
                flags.push("--settings".to_owned());
                flags.push(claude_hook_settings_argument());
            }
        },
        Some("codex") => {
            if spec.hooks.unwrap_or(true) && resume.is_some() && mode.is_some() {
                return Err("Yinz's managed Codex bridge cannot resume with --permission-mode; omit --permission-mode to resume, or start a new conversation with the requested mode".to_owned());
            }
            match mode {
                None => {},
                Some("full-auto") => flags.push("--full-auto".to_owned()),
                Some("skip") => flags.push("--dangerously-bypass-approvals-and-sandbox".to_owned()),
                Some(mode) if CODEX_PERMISSION_MODES.contains(&mode) => {
                    flags.push("--ask-for-approval".to_owned());
                    flags.push(mode.to_owned());
                },
                Some(mode) => return unknown_mode(CODEX_PERMISSION_MODES, mode),
            }
            // A subcommand, so it goes first: `codex resume [OPTIONS] [SESSION_ID] [PROMPT]`.
            match resume {
                None => {},
                Some("last") => leading.extend(["resume".to_owned(), "--last".to_owned()]),
                Some(id) => leading.extend(["resume".to_owned(), id.to_owned()]),
            }
        },
        Some("cursor") => {
            match mode {
                None => {},
                Some("skip" | "force") => flags.push("--force".to_owned()),
                Some(mode) => return unknown_mode(CURSOR_PERMISSION_MODES, mode),
            }
            match resume {
                None => {},
                Some("last") => leading.push("resume".to_owned()),
                Some(id) => {
                    flags.push("--resume".to_owned());
                    flags.push(id.to_owned());
                },
            }
        },
        Some("muse") => {
            // No hooks are handed over here: Muse takes no inline hook settings, so a
            // spawned pane reports itself only when `yinz hooks install` has run -
            // the same shape Codex has, for the same reason.
            match mode {
                None => {},
                Some("skip") => flags.push("--yolo".to_owned()),
                Some(mode) if MUSE_PERMISSION_MODES.contains(&mode) => {
                    flags.push("--approval-mode".to_owned());
                    flags.push(mode.to_owned());
                },
                Some(mode) => return unknown_mode(MUSE_PERMISSION_MODES, mode),
            }
            // A subcommand, so it goes first: `muse resume --last` and
            // `muse resume <session-ref>`. Bare `muse resume` opens an interactive
            // picker, which is why a resume is always spelled with its target.
            match resume {
                None => {},
                Some("last") => leading.extend(["resume".to_owned(), "--last".to_owned()]),
                Some(id) => leading.extend(["resume".to_owned(), id.to_owned()]),
            }
        },
        Some("agy") => {
            // Keep the UI and hooks in one process tree and report the CLI's post-Stop state.
            if hooks
                && !spec
                    .args
                    .iter()
                    .any(|arg| matches!(arg.split('=').next(), Some("--settings" | "--server")))
            {
                if !spec.args.iter().any(|arg| arg == "--no-server") {
                    flags.push("--no-server".to_owned());
                }
                flags.extend(["--settings".to_owned(), agy_status_settings().to_string()]);
            }
            match mode {
                None => {},
                Some("skip") => flags.push("--dangerously-skip-permissions".to_owned()),
                Some("accept-edits" | "acceptEdits") => {
                    flags.push("--mode".to_owned());
                    flags.push("accept-edits".to_owned());
                },
                Some("plan") => {
                    flags.push("--mode".to_owned());
                    flags.push("plan".to_owned());
                },
                Some(mode) => return unknown_mode(AGY_PERMISSION_MODES, mode),
            }
            match resume {
                None => {},
                Some("last") => flags.push("--continue".to_owned()),
                Some(id) => {
                    flags.push("--conversation".to_owned());
                    flags.push(id.to_owned());
                },
            }
        },
        Some("pi") => {
            // No permission mode is spelled: pi's permission gating is its extensions',
            // not the command line's, and a caller who asked for one needs to hear that
            // rather than get an agent that asks about everything. Named rather than the
            // empty `unknown_mode` table, which would say "it accepts: " and nothing else.
            if let Some(mode) = mode {
                return Err(format!(
                    "pi has no permission mode {mode:?}; permissions are set by pi \
                     extensions, not the command line"
                ));
            }
            match resume {
                None => {},
                Some("last") => flags.push("--continue".to_owned()),
                Some(id) => {
                    flags.push("--session".to_owned());
                    flags.push(id.to_owned());
                },
            }
            if hooks {
                flags.push("--extension".to_owned());
                flags.push(super::pi::EXTENSION_ARGUMENT.to_owned());
            }
        },
        _ => {
            // A kind nothing here knows, or a bare command: `--model` is the one flag every
            // agent spells the same, and nothing else can be guessed at.
            if let Some(mode) = mode {
                return unknown_mode(&[], mode);
            }
            if resume.is_some() {
                return Err(format!(
                    "{} has no resume spelling known here; pass the flag in args",
                    kind.unwrap_or("this command")
                ));
            }
        },
    }
    Ok((leading, flags))
}

fn provider_args(
    provider: &yinz_types::agent::provider::AgentProvider,
    spec: &Spec,
) -> Result<(Vec<String>, Vec<String>), String> {
    use yinz_types::agent::provider::expand_args;
    let mut leading = provider.launch.args.clone();
    let mut flags = Vec::new();
    if let Some(model) = trimmed(&spec.model) {
        if provider.launch.model_args.is_empty() && provider.launch.model_env.is_empty() {
            return Err(format!(
                "{} does not support selecting a model",
                provider.kind
            ));
        }
        flags.extend(expand_args(&provider.launch.model_args, model));
    }
    for (label, value, options, choices) in [
        (
            "effort",
            trimmed(&spec.effort),
            &provider.launch.efforts,
            provider.launch.effort_choices(),
        ),
        (
            "permission mode",
            trimmed(&spec.permission_mode),
            &provider.launch.permissions,
            provider.launch.permission_choices(),
        ),
    ] {
        if let Some(value) = value {
            if !choices.contains(value) {
                return Err(format!(
                    "{} does not support {label} {value:?}; accepted: {}",
                    provider.kind,
                    choices.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
            // A choice declared only through the environment adds no arguments.
            if let Some(args) = options.get(value) {
                flags.extend(expand_args(args, value));
            }
        }
    }
    if let Some(resume) = trimmed(&spec.resume) {
        let template = if resume == "last" {
            &provider.launch.resume_last_args
        } else {
            &provider.launch.resume_args
        };
        if template.is_empty() {
            return Err(format!(
                "{} does not support resuming {resume:?}",
                provider.kind
            ));
        }
        if provider.launch.resume_before_args {
            leading.extend(expand_args(template, resume));
        } else {
            flags.extend(expand_args(template, resume));
        }
    }
    Ok((leading, flags))
}

/// The `--settings` value a spawned `claude` is handed: the hook wiring from
/// `yinz_types::agent`, as one JSON argument.
pub fn claude_hook_settings_argument() -> String {
    super::claude_hook_settings(super::CLAUDE_HOOK_REPORT_COMMAND).to_string()
}

fn legacy_claude_hook_settings() -> serde_json::Value {
    super::hook_settings(
        super::CLAUDE_HOOK_EVENTS,
        super::CLAUDE_HOOK_REPORT_COMMAND,
        super::CLAUDE_HOOK_TIMEOUT_SECONDS,
    )
}

fn claude_question_only_settings() -> serde_json::Value {
    let mut settings = super::claude_hook_settings(super::CLAUDE_HOOK_REPORT_COMMAND);
    settings["hooks"]["PermissionRequest"][1]["matcher"] = "AskUserQuestion".into();
    settings
}

pub fn agy_status_settings() -> serde_json::Value {
    serde_json::json!({"statusLine":{
        "command": r#""$HOME/.gemini/yinz/yinz-hook.sh" --agy-status"#,
        "stack_with_default": true
    }})
}

fn is_hook_settings(settings: serde_json::Value) -> bool {
    settings == agy_status_settings()
        || settings == super::claude_hook_settings(super::CLAUDE_HOOK_REPORT_COMMAND)
        || settings == legacy_claude_hook_settings()
        || settings == claude_question_only_settings()
}

/// The planned arguments without the `--settings <hook json>` pair this planner adds for
/// Claude or AGY, and the `--extension <path>` pair it adds for Pi: a few kilobytes of hook
/// wiring and a data-dir path that say nothing about the launch. Only the planner's own
/// pairs are dropped; any other `--settings` or `--extension` is kept.
pub fn display_args(args: &[String]) -> Vec<String> {
    let mut shown = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--settings"
            && args
                .get(index + 1)
                .is_some_and(|arg| serde_json::from_str(arg).is_ok_and(is_hook_settings))
            || args[index] == "--extension"
                && args
                    .get(index + 1)
                    .is_some_and(|arg| super::pi::is_extension_argument(arg))
        {
            index += 2;
            continue;
        }
        shown.push(args[index].clone());
        index += 1;
    }
    shown
}

/// A pane's stringified command (`RunCommand`'s space-joined form) without the planner's
/// hook wiring: the `--settings <hook json>` pair, the `YINZ_CLAUDE_INLINE_HOOKS`
/// and agent-pane markers, and the
/// `env` wrapper when the markers were all it carried.
///
/// The settings are matched as JSON, not text: a plugin and the server can order the same
/// object's keys differently. Pi's generated extension is filtered by `RunCommand`
/// before its arguments are joined. For display only. Classification reads the full command.
pub fn display_command(command: &str) -> String {
    const FLAG: &str = " --settings ";
    let mut command = command.to_owned();
    if let Some(flag) = command.find(&format!("{FLAG}{{")) {
        let json = flag + FLAG.len();
        let mut values =
            serde_json::Deserializer::from_str(&command[json..]).into_iter::<serde_json::Value>();
        if values
            .next()
            .is_some_and(|value| value.is_ok_and(is_hook_settings))
        {
            let end = json + values.byte_offset();
            let rest = &command[end..];
            if rest.is_empty() || rest.starts_with(' ') {
                command.replace_range(flag..end, "");
            }
        }
    }
    let mut words: Vec<&str> = command.split(' ').collect();
    let is_env = |word: &str| word == "env" || word.ends_with("/env");
    let runs_a_program = words.iter().skip(1).any(|word| !word.contains('='));
    if runs_a_program && words.first().is_some_and(|word| is_env(word)) {
        let pane_marker = format!("{}=1", yinz_types::agent::AGENT_PANE_ENV);
        words.retain(|word| {
            !matches!(
                *word,
                "YINZ_CLAUDE_INLINE_HOOKS=1" | "YINZ_CLAUDE_INLINE_HOOKS=0"
            ) && *word != pane_marker
        });
        if words.get(1).is_some_and(|word| !word.contains('=')) {
            words.remove(0);
        }
    }
    let start = if words.first().is_some_and(|word| is_env(word)) {
        words
            .iter()
            .skip(1)
            .position(|word| !word.contains('='))
            .map(|index| index + 1)
    } else {
        Some(0)
    };
    if let Some(start) = start
        && words.get(start..start + 6).is_some_and(|args| {
            (args[0] == "yinz" || args[0].ends_with("/yinz"))
                && args[1] == "agent"
                && matches!(args[2], "claude" | "codex-untracked")
                && args[3] == "--command"
                && args[5] == "--"
        })
    {
        let executable = words[start + 4];
        words.splice(start..start + 6, [executable]);
    }
    words.join(" ")
}

/// The environment of the options a launch chose.
#[derive(Default)]
struct ChosenEnvironment {
    /// Every variable the chosen options declare under any of their choices. A request value
    /// for one of these belongs to another choice.
    names: BTreeSet<String>,
    values: BTreeMap<String, String>,
}

impl ChosenEnvironment {
    fn new(provider: &AgentProvider, spec: &Spec) -> Self {
        let launch = &provider.launch;
        let mut chosen = Self::default();
        if let Some(model) = trimmed(&spec.model) {
            chosen.names.extend(launch.model_env.keys().cloned());
            chosen.values.extend(expand_env(&launch.model_env, model));
        }
        for (value, options) in [
            (trimmed(&spec.effort), &launch.effort_env),
            (trimmed(&spec.permission_mode), &launch.permission_env),
        ] {
            if let Some(value) = value {
                chosen
                    .names
                    .extend(options.values().flat_map(|vars| vars.keys().cloned()));
                if let Some(template) = options.get(value) {
                    chosen.values.extend(expand_env(template, value));
                }
            }
        }
        chosen
    }

    /// Drop this environment's variables from the `env(1)` wrappers at the front of a request's
    /// own command, which would otherwise win over the wrapper the planner adds. An unset goes
    /// only when a chosen value replaces it. A wrapper that
    /// starts from an empty environment also hides the planner's, so it takes the values itself.
    fn apply_to_wrappers(&mut self, program: &str, args: &[String]) -> Result<Vec<String>, String> {
        let is_env = |word: &str| yinz_types::agent::program(word) == "env";
        if self.names.is_empty() || !is_env(program) {
            return Ok(args.to_vec());
        }
        let mut kept = Vec::with_capacity(args.len());
        let mut cleared = false;
        let mut options_done = false;
        let mut words = args.iter();
        while let Some(word) = words.next() {
            if !options_done && word.starts_with('-') {
                match self.env_option(word)? {
                    EnvOption::Keep => kept.push(word.clone()),
                    EnvOption::End => {
                        options_done = true;
                        kept.push(word.clone());
                    },
                    EnvOption::Clear => {
                        cleared = true;
                        kept.push(word.clone());
                    },
                    EnvOption::Drop => (),
                    EnvOption::Value { unset } => {
                        let value = words.next().ok_or("incomplete env option")?;
                        // `-iu NAME` also clears.
                        cleared |= !word.starts_with("--") && word.contains('i');
                        if !unset || !self.values.contains_key(value) {
                            kept.extend([word.clone(), value.clone()]);
                        } else if let Some(flags) = word
                            .strip_suffix('u')
                            .filter(|flags| flags.len() > 1 && !word.starts_with("--"))
                        {
                            kept.push(flags.to_owned());
                        }
                    },
                }
            } else if let Some((name, _)) = word.split_once('=') {
                if !self.names.contains(name) {
                    kept.push(word.clone());
                }
            } else if is_env(word) {
                options_done = false;
                kept.push(word.clone());
            } else {
                if cleared {
                    kept.extend(assignments(&std::mem::take(&mut self.values)));
                }
                kept.push(word.clone());
                kept.extend(words.by_ref().cloned());
            }
        }
        Ok(kept)
    }

    /// Read one option word of `env(1)`.
    fn env_option(&self, word: &str) -> Result<EnvOption, String> {
        const SPLIT: &str = "env --split-string cannot be combined with a model, effort or \
                             permission mode that sets environment variables";
        // An unset of a variable without a chosen value still hides an inherited one.
        let unset = |name: &str| {
            if self.values.contains_key(name) {
                EnvOption::Drop
            } else {
                EnvOption::Keep
            }
        };
        if let Some(long) = word.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            return Ok(match (name, value) {
                ("", None) => EnvOption::End,
                ("ignore-environment", _) => EnvOption::Clear,
                ("unset", Some(name)) => unset(name),
                ("unset", None) => EnvOption::Value { unset: true },
                ("chdir" | "argv0", None) => EnvOption::Value { unset: false },
                ("split-string", _) => return Err(SPLIT.into()),
                _ => EnvOption::Keep,
            });
        }
        let flags = &word[1..];
        let mut option = if flags.is_empty() {
            EnvOption::Clear
        } else {
            EnvOption::Keep
        };
        for (index, flag) in flags.char_indices() {
            let value = &flags[index + 1..];
            match flag {
                'i' => option = EnvOption::Clear,
                'S' => return Err(SPLIT.into()),
                'u' | 'C' | 'a' if value.is_empty() => {
                    return Ok(EnvOption::Value { unset: flag == 'u' })
                },
                'u' if index == 0 => return Ok(unset(value)),
                'u' if self.values.contains_key(value) => {
                    return Err(format!("put env option -u {value} in a word of its own"))
                },
                'u' | 'C' | 'a' => break,
                _ => (),
            }
        }
        Ok(option)
    }
}

/// What one word of `env(1)` options means for the variables after it.
enum EnvOption {
    Keep,
    Drop,
    /// Start from an empty environment.
    Clear,
    /// The next word is this option's value.
    Value {
        unset: bool,
    },
    /// `--`
    End,
}

fn assignments(env: &BTreeMap<String, String>) -> Vec<String> {
    env.iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect()
}

/// The assignments in a launched command's `env(1)` wrapper that hold its provider's options.
/// The process that `env` becomes no longer shows them in its own arguments.
pub fn option_assignments(program: &std::path::Path, args: &[String]) -> Vec<String> {
    let Some(provider) = yinz_types::agent::kind_from_program_and_args(program, args)
        .as_deref()
        .and_then(provider)
    else {
        return vec![];
    };
    let Some((_, own)) = yinz_types::agent::unwrapped_program_and_args(program, args) else {
        return vec![];
    };
    let names = provider.launch.declared_environment();
    // The last assignment is the one the agent received.
    let env: BTreeMap<String, String> = args[..args.len() - own.len()]
        .iter()
        .filter_map(|word| word.split_once('='))
        .filter(|(name, _)| names.contains(name))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    assignments(&env)
}

fn launch_environment(
    spec: &Spec,
    kind: Option<&str>,
    chosen: ChosenEnvironment,
) -> BTreeMap<String, String> {
    let mut env = spec.env.clone();
    env.retain(|name, _| !chosen.names.contains(name));
    env.extend(chosen.values);
    if kind == Some("claude") {
        // Override inherited markers too: installed hooks must report without inline hooks.
        let inline_hooks = spec.hooks.unwrap_or(true);
        env.insert(
            "YINZ_CLAUDE_INLINE_HOOKS".into(),
            if inline_hooks { "1" } else { "0" }.into(),
        );
    }
    env
}

/// What to run, and what to do to the repository before running it.
///
/// The error strings are the ones shown to whoever asked — the modal puts them in its
/// status row, agent hands them back to the model as the tool result — so they say what
/// is missing rather than that something is.
pub fn plan(spec: &Spec) -> Result<(CommandToRun, GitCheckout), String> {
    let kind = kind_for_spec(spec);
    let provider = kind.as_deref().and_then(provider);
    let executable = trimmed(&spec.command);
    if let (Some(explicit), Some(executable)) = (trimmed(&spec.kind), executable)
        && let Some(detected) = yinz_types::agent::kind_from_program_and_args(
            std::path::Path::new(executable),
            &spec.args,
        )
        && kind.as_deref() != Some(detected.as_str())
    {
        return Err(format!(
            "agent kind {explicit:?} conflicts with {detected} executable {executable:?}"
        ));
    }
    let program = match (kind.as_deref(), executable, &provider) {
        (_, Some(command), _) => command.to_owned(),
        (Some(_), None, Some(provider)) => provider.executable.clone(),
        (Some(kind), None, None) => match trimmed(&spec.kind) {
            Some(name) if yinz_types::agent::kind_of(name).is_some() && name.contains('/') => {
                name.to_owned()
            },
            Some(name)
                if yinz_types::agent::kind_of(name).is_some() && name.contains(['.', '-']) =>
            {
                name.to_lowercase()
            },
            _ => builtin_binary_for(kind).to_owned(),
        },
        (None, None, _) => return Err("an agent or a command is required".to_owned()),
    };
    let indirect_agent = yinz_types::agent::kind_of(&program).is_none()
        && yinz_types::agent::kind_from_program_and_args(
            std::path::Path::new(&program),
            &spec.args,
        )
        .is_some();
    plan_command(
        spec,
        kind.as_deref(),
        provider.as_deref(),
        program,
        indirect_agent,
    )
}

fn plan_command(
    spec: &Spec,
    kind: Option<&str>,
    provider: Option<&AgentProvider>,
    program: String,
    indirect_agent: bool,
) -> Result<(CommandToRun, GitCheckout), String> {
    if matches!(kind, Some("codex" | "muse")) && spec.hooks.unwrap_or(true) && indirect_agent {
        return Err("managed Codex and Muse require a directly executable agent, not an interpreter command; point command at the agent's executable shim".to_owned());
    }

    let (leading, flags) = match provider {
        Some(provider) => provider_args(provider, spec)?,
        None => builtin_shape_args(kind, spec)?,
    };
    if indirect_agent && !leading.is_empty() {
        return Err("resume for an interpreter or wrapper command requires a directly executable agent shim; alternatively, put the complete resume invocation in args and omit resume".to_owned());
    }
    let mut chosen = provider
        .map(|provider| ChosenEnvironment::new(provider, spec))
        .unwrap_or_default();
    let mut args = leading;
    args.extend(chosen.apply_to_wrappers(&program, &spec.args)?);
    args.extend(flags);
    // Settled from the flags alone, before the prompt joins them: a prompt whose text reads
    // like a flag is still a prompt, and what the agent was asked to do says nothing about
    // how it was asked to run.
    let env = launch_environment(spec, kind, chosen);
    let options_ended = ends_options(&program, &spec.args);
    args.extend(prompt_args(kind, provider, spec, options_ended)?);

    let (program, args) = match kind {
        Some("codex") if spec.hooks.unwrap_or(true) => wrap_codex(program, args),
        Some("codex") => wrap_agent_launcher("codex-untracked", program, args),
        Some("claude") => wrap_agent_launcher("claude", program, args),
        Some("muse") if spec.hooks.unwrap_or(true) => wrap_muse(program, args),
        _ => (program, args),
    };
    let (path, args) = if env.is_empty() {
        (program, args)
    } else {
        let mut wrapped = assignments(&env);
        wrapped.push(program);
        wrapped.extend(args);
        ("env".to_owned(), wrapped)
    };

    let command = CommandToRun {
        path: path.into(),
        args,
        target: PaneTarget::Local,
        ..Default::default()
    };

    // A directory to put a worktree in, on a spec that will not cut one, is a caller who
    // means something this cannot do. Answered rather than ignored: the alternative is an
    // agent somewhere other than where the field says, with nothing said about it.
    let worktree_dir = trimmed(&spec.worktree_dir);

    let Some(branch) = trimmed(&spec.branch) else {
        // A worktree asked for with nothing to put in it. Saying so beats silently
        // running in the current checkout, which is the one thing the caller said
        // they did not want.
        if spec.worktree == Some(true) {
            return Err("a branch is required to create a worktree".to_owned());
        }
        if worktree_dir.is_some() {
            return Err("worktree_dir applies only to a spawn that cuts a worktree".to_owned());
        }
        return Ok((command, GitCheckout::Current));
    };

    let base = trimmed(&spec.base).unwrap_or(DEFAULT_BASE);
    if !spec.worktree.unwrap_or(true) {
        if worktree_dir.is_some() {
            return Err("worktree_dir applies only to a spawn that cuts a worktree".to_owned());
        }
        return Ok((
            command,
            GitCheckout::NewBranch {
                branch: branch.to_owned(),
                base: base.to_owned(),
            },
        ));
    }
    let path = worktree_path_in(worktree_dir, branch);
    Ok((
        command,
        GitCheckout::NewWorktree {
            branch: branch.to_owned(),
            base: base.to_owned(),
            path: path.into(),
        },
    ))
}

/// Whether the caller's own arguments have a separator that ends the options of the agent. One in
/// front of an agent that runs inside a wrapper such as `env` ends the options of the wrapper.
fn ends_options(program: &str, args: &[String]) -> bool {
    yinz_types::agent::unwrapped_program_and_args(std::path::Path::new(program), args)
        .map_or(args, |(_, own)| own)
        .iter()
        .any(|arg| arg == "--")
}

/// Opening prompt grammar shared by launches and restarts of held commands. `options_ended` is
/// whether the arguments before the prompt already have a separator that ends the agent's options.
pub(crate) fn prompt_args(
    kind: Option<&str>,
    provider: Option<&yinz_types::agent::provider::AgentProvider>,
    spec: &Spec,
    options_ended: bool,
) -> Result<Vec<String>, String> {
    // `muse resume` takes no opening prompt - the parser rejects the combination -
    // so a spec asking for both is refused rather than planned into a command
    // that dies on launch. Every other kind takes its prompt positionally beside
    // a resume.
    if kind == Some("muse") && trimmed(&spec.resume).is_some() && trimmed(&spec.prompt).is_some() {
        return Err(
            "a muse resume takes no opening prompt; prompt the pane after it starts".to_owned(),
        );
    }
    let mut args = Vec::new();
    // Prompt placement belongs to the provider; argv templates preserve it as one argument.
    if let Some(prompt) = trimmed(&spec.prompt) {
        if let Some(provider) = &provider {
            if provider.launch.prompt_args.is_empty() {
                return Err(format!(
                    "{} does not support an opening prompt",
                    provider.kind
                ));
            }
            args.extend(yinz_types::agent::provider::expand_args(
                &provider.launch.prompt_args,
                prompt,
            ));
        } else {
            if kind == Some("agy") {
                args.push("--prompt-interactive".to_owned());
            } else if prompt.starts_with('-')
                && !options_ended
                && matches!(kind, Some("claude" | "codex" | "cursor" | "muse" | "pi"))
            {
                // A Markdown list or the name of an option is still a prompt.
                args.push("--".to_owned());
            }
            args.push(prompt.to_owned());
        }
    }

    Ok(args)
}

/// What resuming a recorded run means: the same agent, the same session, the folder the
/// run was in.
///
/// No Git work, which is the one thing that makes this different from every other launch
/// here. A run being resumed already has its checkout — the worktree it was cut in is
/// still there, and its path is what the run recorded as its `cwd`. So this stops at a
/// [`CommandToRun`] rather than going through [`open`], whose host call resolves a
/// repository root and would refuse a run recorded outside one.
///
/// `session_id` is the agent's own, as `AgentRun` stores it. `host` is the machine the
/// `cwd` is on, absent for this one, in the spelling `PaneTarget::parse_display` reads.
/// `bubblewrap` is the recorded environment target (a checkout),
/// so the resume uses that environment's writable state or fails closed.
///
/// Every refusal here is written to be read on a divider one row high, so each says what is
/// missing in as few characters as it can and leaves the reasoning to these comments.
pub fn resume_command(
    kind: &str,
    session_id: &str,
    cwd: Option<&str>,
    host: Option<&str>,
    bubblewrap: Option<&str>,
) -> Result<CommandToRun, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        // A run recorded by a hook script that reported no session id of its own: its id
        // is the `kind:pane:<n>:<started at>:<machine>` fallback, and there is nothing in
        // it to hand to `--resume`.
        return Err("this run recorded no session id to resume".to_owned());
    }
    let target = match bubblewrap.map(str::trim).filter(|root| !root.is_empty()) {
        Some(_) if host.is_some() => {
            return Err("this run recorded both a host and a Bubblewrap environment".to_owned())
        },
        Some(root) => PaneTarget::bubblewrap(std::path::Path::new(root))?,
        None => PaneTarget::parse_display(host),
    };

    let cwd = cwd
        .filter(|cwd| !cwd.trim().is_empty())
        .map(std::path::PathBuf::from);
    let spec = Spec {
        kind: Some(kind.to_owned()),
        resume: Some(session_id.to_owned()),
        ..Default::default()
    };
    // The checkout is `Current` by construction - no branch is named - and it is the pane's
    // `cwd` below that says where "current" is, not this.
    let (command, _) = plan(&spec)?;
    Ok(CommandToRun {
        cwd,
        target,
        ..command
    })
}

/// A field the caller filled in, or `None` for one they left blank.
///
/// Whitespace-only counts as blank: a form field the user tabbed through and a JSON
/// key the model sent as `""` both mean "I did not say", and neither should reach Git
/// as a branch name.
fn trimmed(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Codex needs network access to connect to Yinz's Unix socket; this also enables internet access.
pub fn allow_sandboxed_yinz(spec: &mut AgentSpawnSpec) -> Result<(), String> {
    if kind_for_spec(spec).as_deref() != Some("codex") {
        return Err(
            "--allow-yinz applies only to Codex launches (--kind codex or a Codex command)".into(),
        );
    }
    spec.args.extend(codex_yinz_args());
    Ok(())
}

pub fn codex_yinz_args() -> [String; 2] {
    [
        "-c".into(),
        "sandbox_workspace_write.network_access=true".into(),
    ]
}

#[cfg(test)]
#[path = "unit/launch_tests.rs"]
mod launch_tests;

#[cfg(test)]
#[path = "unit/launch.rs"]
mod tests;
