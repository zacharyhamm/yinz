use super::*;
use agent_proto::completion::{MAX_REQUEST_BYTES, MAX_TOOLS};
use serde_json::json;

const DISABLED: &str =
    "agent-service is configured with plugin_completions \"false\"; no completion was made";
const FULL: &str = "agent-service already has 8 completions in flight; try again when one finishes";
const PER_CALLER: &str = "one caller may have 2 completions in flight at a time";
const NO_KEY: &str = "agent-service has no API key configured; set OPENAI_API_KEY or point api_key_env at the variable that holds one";

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).into(), (*value).into()))
        .collect()
}

fn env() -> BTreeMap<String, String> {
    map(&[("OPENAI_API_KEY", "secret-key")])
}

fn plugin(id: u32) -> PipeSource {
    PipeSource::Plugin(PluginId::new(id))
}

fn cli(pipe: &str) -> PipeSource {
    PipeSource::Cli(pipe.into())
}

fn message(source: PipeSource, payload: Option<String>) -> PipeMessage {
    PipeMessage {
        source,
        name: "llm_complete".into(),
        payload,
        args: BTreeMap::new(),
        is_private: false,
        pane_id: None,
        call: None,
    }
}

fn ask(source: PipeSource, id: &str) -> PipeMessage {
    let payload = json!({"request_id": id, "messages": [{"role": "user", "content": "hello"}]});
    message(source, Some(payload.to_string()))
}

/// The context and body of the one web request in `commands`.
fn sent(commands: &[PluginCommand]) -> (BTreeMap<String, String>, Value) {
    let Some(PluginCommand::WebRequest(url, HttpVerb::Post, headers, body, context, None, None)) =
        commands.last()
    else {
        panic!("expected a web request, got {commands:?}");
    };
    assert_eq!(url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(headers["Authorization"], "Bearer secret-key");
    assert!(!String::from_utf8_lossy(body).contains("secret-key"));
    (context.clone(), serde_json::from_slice(body).unwrap())
}

/// The reply sent to plugin `id`.
fn replied(commands: &[PluginCommand], id: u32) -> Value {
    let [PluginCommand::MessageToPlugin(message)] = commands else {
        panic!("expected one reply, got {commands:?}");
    };
    assert_eq!(message.message_name, "llm_complete_result");
    assert_eq!(message.destination_plugin_id, Some(PluginId::new(id)));
    assert!(message.plugin_url.is_none());
    serde_json::from_str(message.message_payload.as_deref().unwrap()).unwrap()
}

/// The reply written to a CLI pipe, which is unblocked right after it.
fn printed(commands: &[PluginCommand], pipe: &str) -> Value {
    let [PluginCommand::CliPipeOutput(to, output), PluginCommand::UnblockCliPipeInput(unblocked)] =
        commands
    else {
        panic!("expected output and unblock, got {commands:?}");
    };
    assert_eq!((to.as_str(), unblocked.as_str()), (pipe, pipe));
    serde_json::from_str(output.strip_suffix('\n').unwrap()).unwrap()
}

fn completion(content: &str) -> Vec<u8> {
    json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]})
        .to_string()
        .into_bytes()
}

#[test]
fn refusals_name_the_first_problem_and_echo_a_readable_id() {
    let off = map(&[("plugin_completions", "false")]);
    let on = BTreeMap::new();
    let big = json!({"request_id": "big", "pad": "x".repeat(MAX_REQUEST_BYTES)}).to_string();
    let oversize = format!(
        "a completion request is at most {MAX_REQUEST_BYTES} bytes, and this one is {}",
        big.len()
    );
    let user = json!([{"role": "user", "content": "hello"}]);
    let tools = vec![json!({}); MAX_TOOLS + 1];
    let cases = [
        // Each payload is refused before the disabled switch and the missing key are looked at.
        (big, &off, "big", oversize),
        (
            json!({"request_id": "empty", "messages": []}).to_string(),
            &off,
            "empty",
            "a completion needs at least one message".into(),
        ),
        (
            json!({"request_id": "tools", "messages": user, "tools": tools}).to_string(),
            &off,
            "tools",
            "a completion offers at most 64 tools, and this one has 65".into(),
        ),
        (
            json!({"request_id": "off", "messages": user}).to_string(),
            &off,
            "off",
            DISABLED.into(),
        ),
        (
            json!({"request_id": "key", "messages": user}).to_string(),
            &on,
            "key",
            NO_KEY.into(),
        ),
    ];
    let mut completions = Completions::default();
    for (payload, config, id, error) in cases {
        let request = message(plugin(5), Some(payload));
        let reply = replied(&completions.start(&request, config, &BTreeMap::new()), 5);
        assert_eq!(reply["request_id"], id);
        assert_eq!(reply["error"], error);
    }
    for (payload, id) in [
        (None, ""),
        (Some("{".to_owned()), ""),
        (Some(r#"{"request_id":"typed"}"#.to_owned()), "typed"),
        (Some(r#"{"request_id":7,"messages":[]}"#.to_owned()), ""),
    ] {
        let reply = replied(
            &completions.start(&message(plugin(5), payload), &on, &env()),
            5,
        );
        assert_eq!(reply["request_id"], id);
        let error = reply["error"].as_str().unwrap();
        assert!(
            error.starts_with("that is not a completion request: "),
            "{error}"
        );
    }
}

#[test]
fn limits_apply_per_caller_and_overall_until_a_request_finishes() {
    let config = BTreeMap::new();
    let mut completions = Completions::default();
    let mut contexts = Vec::new();
    for id in [1, 1, 2, 2, 3, 3, 4] {
        contexts.push(sent(&completions.start(&ask(plugin(id), "same"), &config, &env())).0);
    }
    let refused = completions.start(&ask(plugin(1), "third"), &config, &env());
    assert_eq!(replied(&refused, 1)["error"], PER_CALLER);
    contexts.push(sent(&completions.start(&ask(plugin(4), "same"), &config, &env())).0);
    // The overall limit is checked first, and before the missing key.
    let refused = completions.start(&ask(plugin(1), "ninth"), &config, &BTreeMap::new());
    assert_eq!(replied(&refused, 1)["error"], FULL);

    let finished = completions
        .finish(200, &completion("done"), &contexts[0])
        .unwrap();
    assert_eq!(replied(&finished, 1)["content"], "done");
    sent(&completions.start(&ask(plugin(1), "again"), &config, &env()));
}

#[test]
fn a_pinned_model_wins_over_the_requested_and_configured_ones() {
    let pinned = map(&[
        ("model", "configured"),
        ("plugin_completion_model", "pinned"),
    ]);
    let configured = map(&[("model", "configured"), ("summary_model", "cheap")]);
    for (config, requested, expected) in [
        (&pinned, Some("requested"), "pinned"),
        (&configured, Some("requested"), "requested"),
        (&configured, None, "configured"),
    ] {
        let payload = json!({
            "model": requested, "messages": [{"role": "user", "content": "hello"}],
        });
        let request = message(plugin(5), Some(payload.to_string()));
        let (_, body) = sent(&Completions::default().start(&request, config, &env()));
        assert_eq!(body["model"], expected);
    }
}

#[test]
fn answers_return_to_their_own_caller_once_and_out_of_order() {
    let config = BTreeMap::new();
    let mut completions = Completions::default();
    let first = sent(&completions.start(&ask(plugin(5), "same"), &config, &env())).0;
    let commands = completions.start(&ask(cli("pipe"), "same"), &config, &env());
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0], PluginCommand::BlockCliPipeInput("pipe".into()));
    let second = sent(&commands).0;

    let body = json!({
        "model": "answering", "usage": {"prompt_tokens": 4, "completion_tokens": 3, "total_tokens": 7},
        "choices": [{"finish_reason": "tool_calls", "message": {"content": "hello back", "tool_calls": [
            {"id": "tool-1", "type": "function", "function": {"name": "inspect", "arguments": "{\"id\":7}"}}
        ]}}],
    })
    .to_string();
    let reply = printed(
        &completions.finish(200, body.as_bytes(), &second).unwrap(),
        "pipe",
    );
    assert_eq!(reply["request_id"], "same");
    assert_eq!(reply["content"], "hello back");
    assert_eq!(
        reply["tool_calls"],
        json!([{"id": "tool-1", "name": "inspect", "arguments": "{\"id\":7}"}])
    );
    assert_eq!(reply["usage"]["total_tokens"], 7);

    let failure = br#"{"error":{"message":"overloaded"}}"#;
    let answer = completions.finish(500, failure, &first).unwrap();
    assert_eq!(replied(&answer, 5)["error"], "HTTP 500: overloaded");
    // Both contexts are still recognized, so a duplicate never reaches the summaries.
    for context in [&first, &second] {
        let duplicate = completions.finish(200, body.as_bytes(), context);
        assert_eq!(duplicate, Some(Vec::new()));
    }
    let summary = map(&[("summary_id", "1")]);
    assert!(completions.finish(200, b"{}", &summary).is_none());
}

#[test]
fn every_cli_request_with_a_payload_is_blocked_answered_and_unblocked_once() {
    let mut completions = Completions::default();
    let config = BTreeMap::new();
    let empty = message(cli("pipe"), None);
    assert!(completions.start(&empty, &config, &env()).is_empty());

    let refused = completions.start(&ask(cli("pipe"), "x"), &config, &BTreeMap::new());
    assert_eq!(refused[0], PluginCommand::BlockCliPipeInput("pipe".into()));
    assert_eq!(printed(&refused[1..], "pipe")["error"], NO_KEY);

    let (context, _) = sent(&completions.start(&ask(cli("pipe"), "slow"), &config, &env()));
    for _ in 0..MAX_TICKS {
        assert!(completions.tick().is_empty());
    }
    let reply = printed(&completions.tick(), "pipe");
    assert_eq!(reply["request_id"], "slow");
    assert_eq!(reply["error"], "no answer from the model in time");
    assert!(completions.tick().is_empty());
    let late = completions.finish(200, &completion("late"), &context);
    assert_eq!(late, Some(Vec::new()));
}

#[test]
fn a_keybind_request_runs_without_a_reply() {
    let mut completions = Completions::default();
    let config = BTreeMap::new();
    let request = ask(PipeSource::Keybind, "key");
    let (context, _) = sent(&completions.start(&request, &config, &env()));
    let answer = completions.finish(200, &completion("done"), &context);
    assert_eq!(answer, Some(Vec::new()));
}

#[test]
fn a_reply_over_the_transport_limit_becomes_an_error_for_the_same_request() {
    let mut completions = Completions::default();
    let request = ask(plugin(5), "large");
    let (context, _) = sent(&completions.start(&request, &BTreeMap::new(), &env()));
    let body = completion(&"x".repeat(MAX_REPLY_BYTES));
    let reply = replied(&completions.finish(200, &body, &context).unwrap(), 5);
    assert_eq!(reply["request_id"], "large");
    assert_eq!(reply["content"], "");
    assert_eq!(
        reply["error"],
        "completion reply exceeds the 67108864-byte transport limit"
    );
}
