//! Agent providers with environment templates and newer input settings.
use super::*;
use crate::TypedReply;
use d::PluginCommand;

view!(LaunchV2<'a> => provider::AgentLaunch {
    args: Vec<&'a str>, model_args: Vec<&'a str>, prompt_args: Vec<&'a str>, resume_args: Vec<&'a str>,
    resume_last_args: Vec<&'a str>, resume_before_args: bool, permissions: Vec<(&'a str, Vec<&'a str>)>,
    permission_descriptions: Strings<'a>, efforts: Vec<(&'a str, Vec<&'a str>)>,
    model_env: Strings<'a>, effort_env: Vec<(&'a str, Strings<'a>)>,
    permission_env: Vec<(&'a str, Strings<'a>)>
});
choices!(MidTurn => provider::MidTurnInput { Joins, Queued });
view!(InputV2<'a> => provider::AgentInput {
    clear_key: &'a str, submit_key: &'a str, submit_delay_ms: u64, paste_prefix: &'a str,
    command_prefixes: Vec<&'a str>, newline: &'a str, slash_commands: bool,
    reset_command: Option<&'a str>, mid_turn: Option<MidTurn>, clear_key_mid_turn: bool
});
view!(AgentProviderV2<'a> => provider::AgentProvider {
    kind: &'a str, executable: &'a str, aliases: Vec<&'a str>, launch: LaunchV2<'a>,
    restart: Option<Restart<'a>>,
    input: Option<InputV2<'a>>, hooks: Vec<Artifact<'a>>
} private { skills });
pub type ProvidersV2<'a> = Vec<AgentProviderV2<'a>>;

/// Whether a command registers fields that only [AgentProviderV2] carries.
pub(in crate::postcard) fn registers_new_fields(command: &PluginCommand) -> bool {
    matches!(command, PluginCommand::RegisterAgentProvider(p) if p.has_negotiated_fields())
}

pub(in crate::postcard) fn provider_success(list: ProvidersV2<'_>) -> Result<TypedReply> {
    let reply = TypedReply::AgentProviders(list.guest()?);
    crate::reply_validation::validate(&reply)?;
    Ok(reply)
}

pub(in crate::postcard) fn provider_event(
    list: ProvidersV2<'_>,
    worker: bool,
) -> Result<crate::v1::Operation> {
    use crate::v1::Operation;
    let event = Box::new(Event::AgentProvidersChanged(list.guest()?));
    Ok(if worker {
        Operation::WorkerEvent { event }
    } else {
        Operation::ParentUpdate { event }
    })
}
