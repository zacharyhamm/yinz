//! Section actions use the ordinary authenticated web queue. A browser can echo a
//! selection, but only this adapter can attach an invocation to the guest request.
use super::*;
use crate::plugin_map::PluginEnv;
use sha2::{Digest, Sha256};
use yinz_types::web::{WebMethod, WebReply, WebRequest, WebResponse};

pub(super) fn offer(
    card: &PublishedCard,
    agent: &Value,
    event: Value,
    display: &Value,
    label: &str,
) -> Value {
    // Keep the mapping revision private. Replacing even an identical mapping
    // changes the binding. Neither a label nor a section-local ID is authority.
    let mut hash = Sha256::new();
    hash.update(json!([card.registration, card.mapping.id, agent, event, display]).to_string());
    hash.update(card.revision.as_bytes());
    json!({"label":label,"selection":{"card":card.mapping.id,"agent":agent,"event":event,
        "token":hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect::<String>()}})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    card: String,
    token: String,
    agent: WebAgentRef,
    event: Option<Event>,
    comment: Option<String>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    run: String,
    revision: u64,
    kind: String,
}

fn stale() -> WebReply {
    WebReply::Response(WebResponse {
        status: 409,
        headers: vec![("content-type".into(), "application/json".into())],
        body: json!({"error":{"code":"action_unavailable","message":"Action unavailable. Refresh and select it again."}}).to_string(),
    })
}

pub(crate) fn route(request: &WebRequest) -> Option<&str> {
    match request.segments.as_slice() {
        [api, plugins, section, action]
            if api == "api" && plugins == "plugins" && action == "yinz-agent-action" =>
        {
            Some(section)
        },
        _ => None,
    }
}

pub(crate) fn prepare(
    env: &PluginEnv,
    request: &WebRequest,
    section: &str,
) -> std::result::Result<Value, WebReply> {
    if request.method != WebMethod::Post || !request.query.is_empty() {
        return Err(stale());
    }
    let input: Invocation =
        serde_json::from_str(request.body.as_deref().ok_or_else(stale)?).map_err(|_| stale())?;
    if input.comment.as_ref().is_some_and(|c| c.trim().is_empty()) {
        return Err(stale());
    }
    let generation = env.generation.ok_or_else(stale)?;
    let current = || {
        env.web
            .action_card(env.plugin_id, generation, section, &input.card)
    };
    let card = current().ok_or_else(stale)?;
    let live = detail_target(
        snapshot(&env.senders).map_err(|_| crate::web_host::unavailable())?,
        &input.agent.id,
    )
    .filter(|live| live.matches(&input.agent))
    .ok_or_else(stale)?;
    let mut invocation = input.validate(&card, &live).ok_or_else(stale)?;
    // Peer snapshots come from checkpoints. Require the owning screen's read-only
    // identity check before accessing retained text or dispatching either action.
    if !live.current_session {
        let remaining = request
            .deadline_ms
            .saturating_sub(agent_proto::agents::now_ms());
        if remaining <= 0 {
            return Err(stale());
        }
        let deadline = Instant::now() + Duration::from_millis(remaining.min(5000) as u64);
        verify_peer(
            &socket_dir(&env.senders).map_err(|_| stale())?,
            &live,
            &input.agent,
            WebAgentAction::VerifyIdentity,
            deadline,
        )
        .map_err(|_| stale())?;
    }
    if let Some(event) = &input.event {
        let source = live.label_source.run.as_ref().ok_or_else(stale)?;
        let reply = card
            .mapping
            .timeline
            .as_ref()
            .and_then(|t| t.action.as_ref())
            .is_some_and(|a| a.assistant_reply);
        if current().as_ref() != Some(&card) {
            return Err(stale());
        }
        let entry = history::action_event(&env.data_access, source, &input.agent, event.revision)
            .map_err(|_| crate::web_host::unavailable())?
            .filter(|entry| entry.kind.label() == event.kind)
            .ok_or_else(stale)?;
        if reply && input.comment.is_none() {
            if entry.text.trim().is_empty() {
                return Err(stale());
            }
            invocation["event"]["reply"] = json!(entry.text);
        }
    }
    if current().as_ref() != Some(&card) {
        return Err(stale());
    }
    Ok(invocation)
}

impl Invocation {
    fn validate(&self, published: &PublishedCard, live: &WebLiveAgent) -> Option<Value> {
        let card = &published.mapping;
        let mut selection = json!({});
        let mut remaining = ANNOTATION_RESPONSE_BYTES;
        project_annotations(
            &mut selection,
            live,
            std::slice::from_ref(&card.key),
            &mut remaining,
        );
        let annotation = &selection["pane_annotations"][&card.key];
        let (id, label, display) = if let Some(event) = &self.event {
            let timeline = card.timeline.as_ref()?;
            let action = timeline.action.as_ref()?;
            let source = live.label_source.run.as_ref()?;
            if live.run.as_ref() != Some(&event.run)
                || source.id != event.run
                || source.host_id.is_empty()
                || annotation["run"] != event.run
                || (action.assistant_reply && !matches!(event.kind.as_str(), "message" | "result"))
            {
                return None;
            }
            let notes = timeline_notes(
                annotation,
                timeline.event_field.as_deref()?,
                &HashSet::from([event.revision]),
                published.revision,
            )?;
            (
                &action.id,
                &action.label,
                notes["events"].as_array()?.first()?.clone(),
            )
        } else {
            let action = card.action.as_ref()?;
            (
                &action.id,
                &action.label,
                card_display(card, &published.registration, annotation)?,
            )
        };
        let expected = offer(
            published,
            &json!(self.agent),
            json!(self.event),
            &display,
            label,
        );
        (expected["selection"]["token"] == self.token).then(|| {
            json!({
                "id":id,"card":card.id,"agent":self.agent,"event":self.event,"comment":self.comment
            })
        })
    }
}
