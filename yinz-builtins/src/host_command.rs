use std::{collections::BTreeMap, time::Duration};
use yinz_plugin_sdk::{
    protocol::{command_permission, decode_command},
    types::{data::PipeSource, plugin_commands::CommandInfo},
    Capabilities, CommandType, Error, Host, Json, PermissionType, PipeMessage, Plugin,
    PluginCommand,
};

const COMMAND: &str = "yinz.host";
const DESCRIPTION: &str = "Runs one host command for a CLI caller and returns its JSON reply. \
    Payload: one PluginCommand as JSON, such as {\"GetPaneInfo\":{\"Terminal\":1}}. \
    `yinz plugins docs schema` has the shapes";

/// Headless: runs one host command for each `yinz plugins call yinz.host '<JSON>'`.
///
/// A builtin holds every permission, so this must never act for another plugin, which could
/// otherwise use it to pass its own grants.
pub struct HostCommand;

impl Plugin for HostCommand {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let commands = vec![CommandInfo {
            name: COMMAND.into(),
            description: DESCRIPTION.into(),
        }];
        let Err(error) = host.command(PluginCommand::SetCommands(commands)) else {
            return;
        };
        host.log(&format!(
            "cannot register {COMMAND}, so this instance stops: {}",
            error.into_user()
        ));
        // Started by its bare location, it is not shared and can never serve a call. If it kept
        // running, `yinz plugins start host-command` would select it instead of the alias.
        // The host interrupts a plugin that closes while it loads, which can lose the log line
        // above. It delivers no timer until loading ends, so close from that later turn.
        let stop = host.sleep(Duration::ZERO, |host| {
            if let Err(error) = host.command(PluginCommand::CloseSelf) {
                host.log(&format!("cannot stop: {error}"));
            }
            Ok(())
        });
        if let Err(error) = stop {
            host.log(&format!("cannot stop: {error}"));
        }
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        // A message for every plugin that listens, not a request to this one.
        if message.call.is_none() && !message.is_private && message.name != COMMAND {
            return false;
        }
        // The source comes first: a call from another plugin has a call ID too.
        let refused = if !matches!(message.source, PipeSource::Cli(_)) {
            Some("yinz.host accepts calls only from the CLI: yinz plugins call yinz.host '<JSON>'")
        } else if message.call.is_none() {
            Some("yinz.host needs a caller that waits for the reply. Use `yinz plugins call`, not `yinz pipe`")
        } else {
            None
        };
        let (kind, result) = match refused {
            Some(reason) => (None, Err(reason.to_owned())),
            None => run(message.payload.as_deref(), host),
        };
        // Never the payload or the decode error, which can quote it.
        let name = kind.map_or_else(|| "invalid command".to_owned(), |kind| kind.to_string());
        let caller = message.pane_id.map_or_else(
            || "outside a pane".to_owned(),
            |pane| format!("from {pane}"),
        );
        match refused {
            Some(reason) => host.log(&format!("refused a message {caller}: {reason}")),
            None => host.log(&format!("{name} {caller}")),
        }
        if let Some(call) = message.call {
            reply(call, result, host);
        }
        false
    }
}

/// Run the command in `payload`. The kind is `None` when the payload is not a command.
fn run(
    payload: Option<&str>,
    host: &mut Host<'_>,
) -> (Option<CommandType>, Result<String, String>) {
    let (kind, command) = match decode(payload) {
        Ok(decoded) => decoded,
        Err(error) => return (None, Err(error)),
    };
    let result = match refusal(kind) {
        Some(reason) => Err(format!("yinz.host does not run {kind}: {reason}")),
        None => host
            .raw_json(command)
            .map(|reply| reply.to_string())
            .map_err(|error| error.into_user().to_string()),
    };
    (Some(kind), result)
}

/// The command's kind and the JSON it was read from. The host gets this same value, so the
/// command that was checked is the one that runs.
fn decode(payload: Option<&str>) -> Result<(CommandType, Json), String> {
    let payload = payload.ok_or("the payload is missing: pass one PluginCommand as JSON")?;
    let json: Json =
        serde_json::from_str(payload).map_err(|error| format!("invalid JSON: {error}"))?;
    let command = decode_command(json.clone()).map_err(|error| format!("{error:#}"))?;
    Ok((CommandType::from(&command), json))
}

fn reply(call: String, result: Result<String, String>, host: &mut Host<'_>) {
    let was_ok = result.is_ok();
    let sent = host.command(PluginCommand::ReplyToCall {
        call: call.clone(),
        result,
    });
    let Err(error) = sent else {
        return;
    };
    let error = error.into_user();
    host.log(&format!("cannot reply: {error}"));
    // The host refuses a reply that is too long, and the caller would wait for its whole limit.
    if was_ok && matches!(error, Error::Message(_)) {
        let result = Err(format!(
            "the command ran, but its reply was refused: {error}"
        ));
        if let Err(error) = host.command(PluginCommand::ReplyToCall { call, result }) {
            host.log(&format!("cannot reply: {error}"));
        }
    }
}

/// Why `kind` cannot run here, or `None` if it can.
///
/// A new command that needs a permission is allowed unless it is listed below. List it if it
/// registers something for this plugin, answers with a later event, or can report success
/// without running.
fn refusal(kind: CommandType) -> Option<&'static str> {
    match command_permission(kind) {
        None => return Some("it needs no permission and concerns only the plugin that sends it"),
        Some(PermissionType::InterceptInput) => {
            return Some("it would take over the user's input for this plugin")
        },
        Some(_) => {},
    }
    Some(match kind {
        CommandType::RegisterDefaultKeybindings
        | CommandType::RegisterAgentProvider
        | CommandType::RegisterProjectProvider
        | CommandType::PublishProjectLocations
        | CommandType::CommandPalette
        | CommandType::PutContextMenuEntry
        | CommandType::RemoveContextMenuEntry
        | CommandType::PutStatusSegment
        | CommandType::RemoveStatusSegment
        | CommandType::SetPaneRegexHighlights
        | CommandType::ClearPaneHighlights
        | CommandType::SetQuitNotice
        | CommandType::SetPaneCloseGuard
        | CommandType::DataWatch
        | CommandType::DataUnwatch
        | CommandType::SubscribePaneOutput
        | CommandType::HttpRespond
        | CommandType::HttpAssets
        | CommandType::HttpPublish
        | CommandType::HttpSection
        | CommandType::HttpAgentCard
        | CommandType::GetHttpSections => "it manages something that the sending plugin owns",
        CommandType::RunCommand | CommandType::WebRequest | CommandType::CancelWebRequest => {
            "its result arrives in a later event. Use the shell instead"
        },
        // Without `_allow_exec_host_cmd` the host skips it and still reports success.
        CommandType::ExecCmd => "it reports success even if nothing runs. Use the shell instead",
        CommandType::ListClients => {
            "its result arrives in a later event. Use `yinz action list-clients` instead"
        },
        CommandType::RunAction => "its result arrives in a later event. Use `yinz action` instead",
        CommandType::AgentControl | CommandType::AgentView => {
            "its result arrives in a later event. Use `yinz agent` instead"
        },
        CommandType::CallCommand => {
            "its result arrives in a later event. Use `yinz plugins call` instead"
        },
        CommandType::TestPlugin
        | CommandType::CancelPluginTest
        | CommandType::Pick
        | CommandType::ChangeHostFolder
        | CommandType::SetContextMenu => "its result arrives in a later event",
        CommandType::SpawnAgent => {
            "it opens a pane near the sending plugin. Use `yinz agent spawn` instead"
        },
        CommandType::OpenFileNearPlugin
        | CommandType::OpenFileFloatingNearPlugin
        | CommandType::OpenFileInPlaceOfPlugin
        | CommandType::OpenTerminalNearPlugin
        | CommandType::OpenTerminalFloatingNearPlugin
        | CommandType::OpenTerminalInPlaceOfPlugin
        | CommandType::OpenCommandPaneNearPlugin
        | CommandType::OpenCommandPaneInGitCheckoutNearPlugin
        | CommandType::OpenCommandPaneFloatingNearPlugin
        | CommandType::OpenCommandPaneInPlaceOfPlugin => {
            "it opens a pane near or in place of the sending plugin, which has no pane"
        },
        CommandType::GrantPluginPermissions => "plugin permissions are fixed by the manifest",
        _ => return None,
    })
}

#[cfg(test)]
#[path = "unit/host_command.rs"]
mod tests;
