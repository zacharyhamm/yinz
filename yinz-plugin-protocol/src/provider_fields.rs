//! JSON messages have no revisions. Released readers reject unknown provider
//! fields, so a JSON runner announces that it reads the newer ones.
use crate::{postcard::Codec, v1, TypedReply};
use yinz_types::{agent::provider::AgentProvider, data::Event};

/// The Ready capability of a runner that reads the environment templates, command
/// declarations and mid-turn settings in provider lists. Postcard selects this per message
/// instead.
pub const PROVIDER_FIELDS: &str = "agent-provider-fields/1";

fn clear(providers: &mut [AgentProvider]) {
    for provider in providers {
        provider.clear_negotiated_fields();
    }
}

pub(crate) fn omit_from_reply(reply: &mut TypedReply) {
    if let TypedReply::AgentProviders(providers) = reply {
        clear(providers);
    }
}

/// Omit the negotiated fields from a v1 JSON event.
pub(crate) fn omit_from_json(event: &mut v1::Json) {
    let providers = event
        .get_mut("AgentProvidersChanged")
        .and_then(v1::Json::as_array_mut);
    const FIELDS: [(&str, &[&str]); 2] = [
        ("launch", &["model_env", "effort_env", "permission_env"]),
        (
            "input",
            &[
                "slash_commands",
                "reset_command",
                "mid_turn",
                "clear_key_mid_turn",
            ],
        ),
    ];
    for provider in providers.into_iter().flatten() {
        if let Some(launch) = provider.get_mut("launch") {
            omit_environment_descriptions(launch);
        }
        for (part, fields) in FIELDS {
            if let Some(part) = provider.get_mut(part).and_then(v1::Json::as_object_mut) {
                for field in fields {
                    part.remove(*field);
                }
            }
        }
    }
}

/// The JSON form of the description cleanup in `AgentLaunch::clear_environment`.
fn omit_environment_descriptions(launch: &mut v1::Json) {
    let modes = |field: &str| launch.get(field).and_then(v1::Json::as_object);
    let removed: Vec<String> = modes("permission_env")
        .into_iter()
        .flat_map(|env| env.keys())
        .filter(|mode| !modes("permissions").is_some_and(|args| args.contains_key(*mode)))
        .cloned()
        .collect();
    if let Some(descriptions) = launch
        .get_mut("permission_descriptions")
        .and_then(v1::Json::as_object_mut)
    {
        for mode in removed {
            descriptions.remove(&mode);
        }
    }
}

/// Omit the negotiated fields from an event for a JSON runner that never announced them.
pub fn prepare_provider_event(codec: &Codec, ready: &v1::Ready, operation: &mut v1::Operation) {
    use v1::Operation::{Event as Worker, ParentUpdate, Update, WorkerEvent};
    if reads_fields(codec, ready) {
        return;
    }
    match operation {
        ParentUpdate { event } | WorkerEvent { event } => {
            if let Event::AgentProvidersChanged(providers) = event.as_mut() {
                clear(providers);
            }
        },
        Update(delivery) | Worker(delivery) => omit_from_json(&mut delivery.event),
        _ => (),
    }
}

pub(crate) fn reads_fields(codec: &Codec, ready: &v1::Ready) -> bool {
    !matches!(codec, Codec::Json) || ready.supports(PROVIDER_FIELDS)
}
