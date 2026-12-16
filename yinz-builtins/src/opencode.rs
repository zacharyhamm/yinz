//! OpenCode provider metadata for offline hook commands.

use yinz_errors::prelude::*;
use yinz_plugin_sdk::types::agent::provider::{
    AgentHookArtifact, AgentHookBase, AgentLaunch, AgentProvider, AgentRestart,
};

pub fn provider() -> Result<AgentProvider> {
    let provider = AgentProvider {
        kind: "opencode".into(),
        executable: "opencode".into(),
        aliases: Vec::new(),
        launch: AgentLaunch {
            model_args: ["--model", "{value}"].map(String::from).into(),
            prompt_args: ["--prompt", "{value}"].map(String::from).into(),
            resume_args: ["--session", "{value}"].map(String::from).into(),
            resume_last_args: vec!["--continue".into()],
            permissions: [
                ("auto".into(), vec!["--auto".into()]),
                ("skip".into(), vec!["--auto".into()]),
            ]
            .into(),
            permission_descriptions: ["auto", "skip"]
                .map(|mode| (mode.into(), "Auto-approves; explicit denials stay".into()))
                .into(),
            ..Default::default()
        },
        restart: Some(AgentRestart {
            values: [
                "-m",
                "--model",
                "--agent",
                "--log-level",
                "--port",
                "--hostname",
                "--mdns-domain",
                "--replay-limit",
            ]
            .map(String::from)
            .into(),
            switches: [
                "--auto",
                "--print-logs",
                "--pure",
                "--mdns",
                "--mini",
                "--no-replay",
            ]
            .map(String::from)
            .into(),
            inline_values: vec!["--cors".into()],
            forbidden_commands: [
                "completion",
                "acp",
                "mcp",
                "attach",
                "run",
                "debug",
                "providers",
                "auth",
                "agent",
                "upgrade",
                "uninstall",
                "serve",
                "web",
                "models",
                "stats",
                "export",
                "import",
                "github",
                "pr",
                "session",
                "plugin",
                "plug",
                "db",
                "help",
            ]
            .map(String::from)
            .into(),
            remove_values: ["--prompt", "-s", "--session"].map(String::from).into(),
            remove_switches: ["-c", "--continue", "--fork"].map(String::from).into(),
            keep_positionals: true,
            max_positionals: 1,
            ..Default::default()
        }),
        // Status hooks do not yet correlate submitted prompts with completion.
        input: None,
        hooks: vec![AgentHookArtifact {
            base: AgentHookBase::Config,
            path: "opencode/plugin/yinz.js".into(),
            content: include_str!("../assets/opencode-hook-v6.js").into(),
            marker: "yinz-opencode-plugin".into(),
            executable: false,
        }],
    };
    provider
        .validate()
        .map_err(|error| anyhow!("invalid builtin OpenCode provider: {error}"))?;
    Ok(provider)
}
