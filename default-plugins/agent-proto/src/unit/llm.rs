use super::*;

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn completions_url_accepts_every_shape_of_base_url() {
    for (base, want) in [
        (
            "https://api.openai.com/v1",
            "https://api.openai.com/v1/chat/completions",
        ),
        (
            "https://api.openai.com/v1/",
            "https://api.openai.com/v1/chat/completions",
        ),
        (
            "https://host/v1/chat/completions",
            "https://host/v1/chat/completions",
        ),
        // A base written as the *other* endpoint still names the same root, or
        // selecting `api "chat"` against it would reach /v1/responses/v1/chat/completions.
        (
            "https://host/v1/responses",
            "https://host/v1/chat/completions",
        ),
        (
            "http://localhost:11434",
            "http://localhost:11434/v1/chat/completions",
        ),
    ] {
        assert_eq!(completions_url(base), want, "{base}");
    }
}

#[test]
fn an_endpoint_needs_a_key_and_nothing_else() {
    let endpoint = Endpoint::resolve(&map(&[]), &map(&[("OPENAI_API_KEY", "sk-1")]))
        .expect("a key is all it takes");
    assert_eq!(endpoint.url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(endpoint.model, DEFAULT_MODEL);
    assert_eq!(endpoint.api_key, "sk-1");

    assert!(Endpoint::resolve(&map(&[]), &map(&[])).is_none());
    // Exported but empty is the same as absent, or the Authorization header would go
    // out with nothing after "Bearer ".
    assert!(Endpoint::resolve(&map(&[]), &map(&[("OPENAI_API_KEY", "  ")])).is_none());
}

#[test]
fn kdl_wins_over_env_and_env_over_the_default() {
    let endpoint = Endpoint::resolve(
        &map(&[("base_url", "http://localhost:11434"), ("model", "llama3")]),
        &map(&[
            ("OPENAI_API_KEY", "sk-1"),
            ("OPENAI_BASE_URL", "https://ignored"),
            ("OPENAI_MODEL", "ignored"),
        ]),
    )
    .expect("resolved");
    assert_eq!(endpoint.url, "http://localhost:11434/v1/chat/completions");
    assert_eq!(endpoint.model, "llama3");

    let from_env = Endpoint::resolve(
        &map(&[]),
        &map(&[
            ("OPENAI_API_KEY", "sk-1"),
            ("OPENAI_BASE_URL", "http://localhost:8080"),
            ("OPENAI_MODEL", "mistral"),
        ]),
    )
    .expect("resolved");
    assert_eq!(from_env.url, "http://localhost:8080/v1/chat/completions");
    assert_eq!(from_env.model, "mistral");
}

/// Configuring one model configures both; naming `summary_model` sends the cheap work
/// somewhere else without touching the conversation.
#[test]
fn the_summary_model_falls_back_to_the_chat_model() {
    let shared = Endpoint::resolve(
        &map(&[("model", "gpt-5")]),
        &map(&[("OPENAI_API_KEY", "k")]),
    )
    .expect("resolved");
    assert_eq!(shared.model, "gpt-5");

    let split = Endpoint::resolve(
        &map(&[("model", "gpt-5"), ("summary_model", "gpt-4o-mini")]),
        &map(&[("OPENAI_API_KEY", "k")]),
    )
    .expect("resolved");
    assert_eq!(split.model, "gpt-4o-mini");
}

#[test]
fn a_different_api_key_variable_can_be_named() {
    let endpoint = Endpoint::resolve(
        &map(&[("api_key_env", "MY_KEY")]),
        &map(&[("MY_KEY", "sk-2"), ("OPENAI_API_KEY", "sk-1")]),
    )
    .expect("resolved");
    assert_eq!(endpoint.api_key, "sk-2");
}

/// Only an explicit `false` switches summaries off — a typo must not silently disable
/// them.
#[test]
fn summaries_are_on_unless_switched_off_in_so_many_words() {
    let env = map(&[("OPENAI_API_KEY", "sk-1")]);
    assert!(Endpoint::resolve(&map(&[("summaries", "false")]), &env).is_none());
    assert!(Endpoint::resolve(&map(&[("summaries", "FALSE")]), &env).is_none());
    assert!(Endpoint::resolve(&map(&[("summaries", "true")]), &env).is_some());
    assert!(Endpoint::resolve(&map(&[("summaries", "flase")]), &env).is_some());
    assert!(Endpoint::resolve(&map(&[]), &env).is_some());
}

/// `summaries "false"` is a statement about describing agents, not about whether the
/// session has a model — a plugin asking its own question is unaffected.
#[test]
fn a_completion_endpoint_resolves_with_summaries_switched_off() {
    let kdl = map(&[("summaries", "false")]);
    let env = map(&[("OPENAI_API_KEY", "sk-1")]);
    assert!(Endpoint::resolve(&kdl, &env).is_none());
    let endpoint = Endpoint::resolve_for_completion(&kdl, &env).expect("resolved");
    assert_eq!(endpoint.api_key, "sk-1");
    assert_eq!(endpoint.url, "https://api.openai.com/v1/chat/completions");
}

/// The whole reason the completion lane has a resolver of its own: a real question must
/// not land on whatever cheap model was picked for one-line pane summaries.
#[test]
fn a_completion_endpoint_prefers_the_chat_model_over_the_summary_model() {
    let kdl = map(&[("model", "gpt-5"), ("summary_model", "gpt-4o-mini")]);
    let env = map(&[("OPENAI_API_KEY", "k")]);
    assert_eq!(Endpoint::resolve(&kdl, &env).unwrap().model, "gpt-4o-mini");
    assert_eq!(
        Endpoint::resolve_for_completion(&kdl, &env).unwrap().model,
        "gpt-5"
    );
}

/// With no `model` at all it still falls through env and then the built-in default,
/// rather than reaching sideways for `summary_model`.
#[test]
fn a_completion_endpoint_falls_through_env_to_the_default_model() {
    let env = map(&[("OPENAI_API_KEY", "k")]);
    assert_eq!(
        Endpoint::resolve_for_completion(&map(&[("summary_model", "cheap")]), &env)
            .unwrap()
            .model,
        DEFAULT_MODEL
    );
    assert_eq!(
        Endpoint::resolve_for_completion(
            &map(&[("summary_model", "cheap")]),
            &map(&[("OPENAI_API_KEY", "k"), ("OPENAI_MODEL", "from-env")]),
        )
        .unwrap()
        .model,
        "from-env"
    );
}

#[test]
fn a_completion_endpoint_is_none_without_a_key() {
    assert!(Endpoint::resolve_for_completion(&map(&[]), &map(&[])).is_none());
    assert!(
        Endpoint::resolve_for_completion(&map(&[]), &map(&[("OPENAI_API_KEY", "  ")])).is_none()
    );
}

/// Only an explicit `false`, for the reason summaries take the same stance.
#[test]
fn plugin_completions_are_on_unless_switched_off_in_so_many_words() {
    assert!(!plugin_completions_enabled(&map(&[(
        "plugin_completions",
        "false"
    )])));
    assert!(!plugin_completions_enabled(&map(&[(
        "plugin_completions",
        "FALSE"
    )])));
    assert!(plugin_completions_enabled(&map(&[(
        "plugin_completions",
        "flase"
    )])));
    assert!(plugin_completions_enabled(&map(&[(
        "plugin_completions",
        "true"
    )])));
    assert!(plugin_completions_enabled(&map(&[])));
    // The two gates are independent: switching summaries off says nothing about this.
    assert!(plugin_completions_enabled(&map(&[("summaries", "false")])));
}

#[test]
fn a_pinned_completion_model_is_read_and_whitespace_is_not_one() {
    assert_eq!(
        pinned_completion_model(&map(&[("plugin_completion_model", "gpt-5")])).as_deref(),
        Some("gpt-5")
    );
    assert_eq!(
        pinned_completion_model(&map(&[("plugin_completion_model", "   ")])),
        None
    );
    assert_eq!(pinned_completion_model(&map(&[("model", "gpt-5")])), None);
}

#[test]
fn headers_carry_the_key_and_ask_for_json_rather_than_a_stream() {
    let endpoint = Endpoint::resolve(&map(&[]), &map(&[("OPENAI_API_KEY", "sk-1")])).unwrap();
    let headers = endpoint.headers();
    assert_eq!(headers["Authorization"], "Bearer sk-1");
    assert_eq!(headers["Accept"], "application/json");
    assert_eq!(headers["Content-Type"], "application/json");
}

#[test]
fn api_error_message_prefers_the_providers_own_words() {
    assert_eq!(
        api_error_message(429, br#"{"error":{"message":"slow down"}}"#),
        "HTTP 429: slow down",
    );
    assert_eq!(api_error_message(500, b"  "), "HTTP 500");
    assert_eq!(
        api_error_message(502, b"bad gateway"),
        "HTTP 502: bad gateway"
    );
}
