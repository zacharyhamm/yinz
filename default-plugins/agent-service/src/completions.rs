use agent_proto::{
    completion,
    llm::{self, Endpoint},
    wire::{CompletionReply, CompletionRequest, COMPLETE_RESULT},
};
use serde_json::Value;
use std::collections::BTreeMap;
use yinz_tile::prelude::*;

const COMPLETE_ID: &str = "complete_id";
const MAX_PENDING: usize = 8;
const MAX_PER_CALLER: usize = 2;
const MAX_TICKS: u32 = 24;
const MAX_REPLY_BYTES: usize = 67_108_864;

struct Pending {
    source: PipeSource,
    request_id: String,
    ticks: u32,
}

/// Stateless completions asked for by other plugins and the CLI. Every accepted request is
/// answered exactly once: the entry is removed before its answer is built.
#[derive(Default)]
pub struct Completions {
    pending: BTreeMap<u64, Pending>,
    last_id: u64,
}

impl Completions {
    /// `config` is the service's alias configuration and `env` the session environment.
    pub fn start(
        &mut self,
        message: &PipeMessage,
        config: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
    ) -> Vec<PluginCommand> {
        let source = &message.source;
        let mut commands = Vec::new();
        if let PipeSource::Cli(pipe) = source {
            if message.payload.is_none() {
                return commands;
            }
            commands.push(PluginCommand::BlockCliPipeInput(pipe.clone()));
        }
        let text = message.payload.as_deref().unwrap_or_default();
        match self.accept(text, source, config, env) {
            Ok((request, endpoint)) => {
                self.last_id += 1;
                let model = llm::pinned_completion_model(config)
                    .or_else(|| request.model.clone())
                    .unwrap_or_else(|| endpoint.model.clone());
                commands.push(PluginCommand::WebRequest(
                    endpoint.url.clone(),
                    HttpVerb::Post,
                    endpoint.headers(),
                    completion::completion_request_body(&request, &model),
                    BTreeMap::from([(COMPLETE_ID.to_owned(), self.last_id.to_string())]),
                    None,
                    None,
                ));
                self.pending.insert(
                    self.last_id,
                    Pending {
                        source: source.clone(),
                        request_id: request.request_id,
                        ticks: 0,
                    },
                );
            },
            Err((request_id, refusal)) => {
                commands.extend(answer(
                    source,
                    completion::error_reply(&request_id, &refusal),
                ));
            },
        }
        commands
    }

    /// The request and where to send it, or the ID to answer and the reason it is refused.
    fn accept(
        &self,
        text: &str,
        source: &PipeSource,
        config: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
    ) -> std::result::Result<(CompletionRequest, Endpoint), (String, String)> {
        let request = completion::within_size(text).and_then(|()| {
            serde_json::from_str::<CompletionRequest>(text)
                .map_err(|error| format!("that is not a completion request: {error}"))
        });
        let request = request.map_err(|refusal| (readable_id(text), refusal))?;
        let refuse = |refusal: &str| Err((request.request_id.clone(), refusal.to_owned()));
        if let Err(refusal) = completion::validate(&request) {
            return refuse(&refusal);
        }
        if !llm::plugin_completions_enabled(config) {
            return refuse("agent-service is configured with plugin_completions \"false\"; no completion was made");
        }
        if self.pending.len() >= MAX_PENDING {
            return refuse(
                "agent-service already has 8 completions in flight; try again when one finishes",
            );
        }
        let mine = self
            .pending
            .values()
            .filter(|pending| pending.source == *source);
        if mine.count() >= MAX_PER_CALLER {
            return refuse("one caller may have 2 completions in flight at a time");
        }
        let Some(endpoint) = Endpoint::resolve_for_completion(config, env) else {
            return refuse("agent-service has no API key configured; set OPENAI_API_KEY or point api_key_env at the variable that holds one");
        };
        Ok((request, endpoint))
    }

    /// Take a web result that belongs to a completion. `None` leaves it to another handler; a
    /// duplicate or a reply after the timeout is taken and answers nobody.
    pub fn finish(
        &mut self,
        status: u16,
        body: &[u8],
        context: &BTreeMap<String, String>,
    ) -> Option<Vec<PluginCommand>> {
        let id = context.get(COMPLETE_ID)?;
        let pending = id.parse().ok().and_then(|id: u64| self.pending.remove(&id));
        Some(pending.map_or_else(Vec::new, |pending| {
            answer(
                &pending.source,
                completion::parse_completion(status, body, &pending.request_id),
            )
        }))
    }

    /// Age every request by one timer interval and answer those that waited too long.
    pub fn tick(&mut self) -> Vec<PluginCommand> {
        for pending in self.pending.values_mut() {
            pending.ticks += 1;
        }
        self.pending
            .extract_if(.., |_, pending| pending.ticks > MAX_TICKS)
            .flat_map(|(_, pending)| {
                answer(
                    &pending.source,
                    completion::error_reply(
                        &pending.request_id,
                        "no answer from the model in time",
                    ),
                )
            })
            .collect()
    }
}

/// The ID of a payload that is JSON but not a request, so that its caller can match the refusal.
fn readable_id(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| Some(value.get("request_id")?.as_str()?.to_owned()))
        .unwrap_or_default()
}

fn answer(source: &PipeSource, reply: CompletionReply) -> Vec<PluginCommand> {
    let encode = |reply: &CompletionReply| {
        serde_json::to_string(reply).expect("a completion reply holds only JSON values")
    };
    let mut output = encode(&reply);
    if output.len() > MAX_REPLY_BYTES {
        output = encode(&completion::error_reply(
            &reply.request_id,
            "completion reply exceeds the 67108864-byte transport limit",
        ));
    }
    match source {
        PipeSource::Plugin(id) => vec![PluginCommand::MessageToPlugin(
            MessageToPlugin::new(COMPLETE_RESULT)
                .with_destination_plugin_id(*id)
                .with_payload(output),
        )],
        PipeSource::Cli(pipe) => {
            output.push('\n');
            vec![
                PluginCommand::CliPipeOutput(pipe.clone(), output),
                PluginCommand::UnblockCliPipeInput(pipe.clone()),
            ]
        },
        PipeSource::Keybind => Vec::new(),
    }
}

#[cfg(test)]
#[path = "unit/completions.rs"]
mod tests;
