//! JSON messages have no revisions. Released readers reject unknown launch
//! fields, so a JSON runner announces that it reads environment templates.
use crate::{postcard::Codec, v1, TypedReply};
use yinz_types::{agent::provider::AgentProvider, data::Event};

/// The Ready capability of a runner that reads `model_env`, `effort_env` and
/// `permission_env` in provider lists. Postcard selects this per message instead.
pub const PROVIDER_ENVIRONMENT: &str = "agent-provider-environment/1";

fn clear(providers: &mut [AgentProvider]) {
    for provider in providers {
        provider.launch.clear_environment();
    }
}

pub(crate) fn omit_from_reply(reply: &mut TypedReply) {
    if let TypedReply::AgentProviders(providers) = reply {
        clear(providers);
    }
}

/// Omit environment templates from a v1 JSON event.
pub(crate) fn omit_from_json(event: &mut v1::Json) {
    let providers = event
        .get_mut("AgentProvidersChanged")
        .and_then(v1::Json::as_array_mut);
    for provider in providers.into_iter().flatten() {
        if let Some(launch) = provider.get_mut("launch").and_then(v1::Json::as_object_mut) {
            for field in ["model_env", "effort_env", "permission_env"] {
                launch.remove(field);
            }
        }
    }
}

/// Omit environment templates from an event for a JSON runner that never announced them.
pub fn prepare_provider_event(codec: &Codec, ready: &v1::Ready, operation: &mut v1::Operation) {
    use v1::Operation::{Event as Worker, ParentUpdate, Update, WorkerEvent};
    if reads_environment(codec, ready) {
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

pub(crate) fn reads_environment(codec: &Codec, ready: &v1::Ready) -> bool {
    !matches!(codec, Codec::Json) || ready.supports(PROVIDER_ENVIRONMENT)
}
