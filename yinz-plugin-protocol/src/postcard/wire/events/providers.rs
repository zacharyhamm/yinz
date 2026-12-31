//! Agent providers with environment templates and newer input settings. The records for provider
//! registration, the provider lists and the provider event each add one
//! revision. Everything else keeps its previous declaration inside it.
use super::*;
use crate::TypedReply;
use d::{CommandType, PluginCommand};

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

record!(CallV5 {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    command: RequestV5<'a>
});
variants!(RequestV5<'a> {
    Previous(RequestV4<'a>), RegisterAgentProvider(Box<AgentProviderV2<'a>>)
});
record!(ReplyV5 { exchange_id: u64, next_id: u64, reply: AnswerV5<'a> });
variants!(AnswerV5<'a> {
    Previous(AnswerV4<'a>), RegisterAgentProvider(ProvidersV2<'a>), GetAgentProviders(ProvidersV2<'a>)
});
variants!(EventV7<'a> { Previous(EventV6<'a>), AgentProvidersChanged(ProvidersV2<'a>) });
record!(DeliveryV7 { call: Call<'a>, event: EventV7<'a> });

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

impl<'a> RequestV5<'a> {
    /// The previous request, unless it hides a registration from its own tag.
    pub(in crate::postcard) fn checked(self) -> Result<Self> {
        ensure!(
            !matches!(&self, Self::Previous(RequestV4::Service(c))
                if matches!(**c, ServiceCommand::RegisterAgentProvider(_))),
            "expected a revision 5 provider registration"
        );
        Ok(self)
    }
}

impl<'a> AnswerV5<'a> {
    pub(in crate::postcard) fn project(
        kind: CommandType,
        list: &'a Vec<provider::AgentProvider>,
    ) -> Result<Self> {
        let list = Vec::project(list)?;
        match kind {
            CommandType::RegisterAgentProvider => Ok(Self::RegisterAgentProvider(list)),
            CommandType::GetAgentProviders => Ok(Self::GetAgentProviders(list)),
            _ => anyhow::bail!("unexpected provider list for {kind}"),
        }
    }
    pub(in crate::postcard) fn checked(self) -> Result<Self> {
        ensure!(
            !matches!(&self, Self::Previous(AnswerV4::Service(s)) if matches!(
                **s,
                ServiceSuccess::RegisterAgentProvider(_) | ServiceSuccess::GetAgentProviders(_)
            )),
            "expected a revision 5 provider list"
        );
        Ok(self)
    }
}

impl<'a> EventV7<'a> {
    pub(in crate::postcard) fn project(event: &'a Event) -> Result<Self> {
        Ok(match event {
            Event::AgentProvidersChanged(list) => Self::AgentProvidersChanged(Vec::project(list)?),
            _ => Self::Previous(EventV6::project(event)?),
        })
    }
    pub(in crate::postcard) fn guest(self, worker: bool) -> Result<crate::v1::Operation> {
        match self {
            Self::Previous(EventV6::Previous(EventV5::Report(r)))
                if matches!(*r, Report::AgentProvidersChanged(_)) =>
            {
                anyhow::bail!("expected a revision 7 provider event")
            },
            Self::Previous(event) => event.guest(worker),
            Self::AgentProvidersChanged(list) => provider_event(list, worker),
        }
    }
}
