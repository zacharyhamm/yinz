//! Where the OpenAI-compatible endpoint is, and how its answers are shaped.
//!
//! Shared endpoint configuration for agent summaries and stateless plugin completions.
//!
//! Nothing here calls the Yinz host, so all of it runs on the host triple.

use std::collections::BTreeMap;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";
pub const DEFAULT_API_KEY_ENV: &str = "OPENAI_API_KEY";

/// Look up a key, treating whitespace-only values as absent. An exported-but-empty
/// `OPENAI_API_KEY` should produce agent's config banner, not an `Authorization: Bearer `
/// header that fails confusingly at the API.
pub fn non_empty(map: &BTreeMap<String, String>, key: &str) -> Option<String> {
    map.get(key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Accept whatever shape of base URL the user has lying around.
///
/// ```text
/// https://api.openai.com/v1         -> https://api.openai.com/v1/chat/completions
/// https://api.openai.com/v1/        -> https://api.openai.com/v1/chat/completions
/// https://host/v1/chat/completions  -> unchanged
/// https://host/v1/responses         -> https://host/v1/chat/completions
/// http://localhost:11434            -> http://localhost:11434/v1/chat/completions
/// ```
///
/// Trim either endpoint suffix before adding the configured API version.
pub fn completions_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    let base = base
        .strip_suffix("/chat/completions")
        .or_else(|| base.strip_suffix("/responses"))
        .unwrap_or(base)
        .trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

/// Best-effort human-readable message from a non-2xx response body.
pub fn api_error_message(status: u16, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let detail = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(|m| m.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.trim().chars().take(500).collect());

    if detail.trim().is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {detail}")
    }
}

/// A resolved place to send one non-streaming request.
///
/// Used by `agent-service` for summaries and stateless plugin requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Fully resolved completions endpoint, derived from the configured base URL.
    pub url: String,
    pub api_key: String,
    /// The model to ask, chosen for the lane that resolved this: `summary_model` falling
    /// back to `model` for a summary, `model` alone for a completion.
    pub model: String,
}

/// Which of the two configured models an endpoint is resolved for.
///
/// A type rather than a bool because the two lanes are asymmetric: the summary lane falls
/// back from `summary_model` to `model`, and the completion lane must not fall the other
/// way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Model {
    Summary,
    Completion,
}

impl Endpoint {
    /// Resolve from a plugin KDL block and the session environment, with the
    /// precedence: KDL wins over env, env wins over the built-in default.
    ///
    /// `None` when there is no API key, or when summaries are switched off. Both are
    /// ordinary states for a background caller with nowhere to put a banner: it simply
    /// does nothing, which is what an unconfigured session should cost.
    ///
    /// There is deliberately no `api_key` KDL key, matching completion requests: that would put a secret
    /// in a config file for no gain over pointing `api_key_env` at a different variable.
    pub fn resolve(kdl: &BTreeMap<String, String>, env: &BTreeMap<String, String>) -> Option<Self> {
        if !summaries_enabled(kdl) {
            return None;
        }
        Self::resolve_for(kdl, env, Model::Summary)
    }

    /// The same endpoint, for a caller that is not asking for a summary.
    ///
    /// Not gated on `summaries`: that key means *do not describe my agents*, which is a
    /// statement about one feature rather than about whether the session has a model at
    /// all. [`plugin_completions_enabled`] is the key that governs this lane, and the
    /// caller checks it — the two `None`s here stay the ones about configuration.
    ///
    /// Resolves `model` and never `summary_model`. A plugin asking a real question must
    /// not silently land on whatever cheap model the user picked for one-line pane
    /// summaries, which is exactly what [`Endpoint::resolve`]'s precedence would do.
    pub fn resolve_for_completion(
        kdl: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
    ) -> Option<Self> {
        Self::resolve_for(kdl, env, Model::Completion)
    }

    /// The shared body of both resolvers: everything but which model key wins.
    fn resolve_for(
        kdl: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
        model: Model,
    ) -> Option<Self> {
        let base_url = non_empty(kdl, "base_url")
            .or_else(|| non_empty(env, "OPENAI_BASE_URL"))
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
        // The summary model falls back to the completion model rather than to the built-in
        // default, so configuring one model configures both.
        let model = match model {
            Model::Summary => non_empty(kdl, "summary_model").or_else(|| non_empty(kdl, "model")),
            Model::Completion => non_empty(kdl, "model"),
        }
        .or_else(|| non_empty(env, "OPENAI_MODEL"))
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
        let api_key_env =
            non_empty(kdl, "api_key_env").unwrap_or_else(|| DEFAULT_API_KEY_ENV.to_owned());
        let api_key = non_empty(env, &api_key_env)?;
        Some(Endpoint {
            url: completions_url(&base_url),
            api_key,
            model,
        })
    }

    /// Headers for a buffered, non-streaming completion. `Accept: application/json` rather
    /// than `text/event-stream`: there is no stream to frame here, and an endpoint
    /// told to expect SSE may well send it.
    pub fn headers(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Accept".to_owned(), "application/json".to_owned()),
            (
                "Authorization".to_owned(),
                format!("Bearer {}", self.api_key),
            ),
        ])
    }
}

/// Whether the KDL block leaves idle summaries on.
///
/// Same stance as agent's `tools` key: anything but an explicit `false` leaves them on, so
/// a typo does not silently disable the feature.
///
/// Public because [`Endpoint::resolve`] answers `None` for two different reasons and one
/// caller has to tell them apart. "No API key" means *I have no model*, and a pane whose
/// agent reports for itself can still be summarised from its own words. `summaries
/// "false"` means *do not do this*, and that has to switch off the local fallback too —
/// see `send_run_summary` in `agent-service`.
pub fn summaries_enabled(kdl: &BTreeMap<String, String>) -> bool {
    !non_empty(kdl, "summaries").is_some_and(|value| value.eq_ignore_ascii_case("false"))
}

/// Whether the KDL block lets other plugins spend the user's API key.
///
/// Same stance as [`summaries_enabled`] and agent's `tools` key: anything but an explicit
/// `false` leaves it on, so a typo does not silently disable the feature.
///
/// What keeps that default honest is not the flag but the shape of what is on offer. A
/// caller names messages, tools and at most a model — never a URL, a key, a header or a
/// provider — so the worst a hostile plugin can do is spend tokens at the user's own
/// endpoint rather than carry the key anywhere. The rest of the guard is structural: the
/// caps in `completion::validate` and the daemon's concurrency limit.
pub fn plugin_completions_enabled(kdl: &BTreeMap<String, String>) -> bool {
    !non_empty(kdl, "plugin_completions").is_some_and(|value| value.eq_ignore_ascii_case("false"))
}

/// A model the user pinned for plugin completions, which overrides any a caller names.
///
/// For the session that wants the feature on but not at a caller's choice of price. Unset
/// is the ordinary case, and then the caller's model wins over the configured one — a
/// plugin that knows it needs a reasoning model should be able to say so.
pub fn pinned_completion_model(kdl: &BTreeMap<String, String>) -> Option<String> {
    non_empty(kdl, "plugin_completion_model")
}

// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "unit/llm.rs"]
mod tests;
