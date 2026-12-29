use super::*;
use serde_json::json;

/// A hook from its flat JSON. Parsing drops an unknown key, so refuse one.
pub(crate) fn hook(fields: Value) -> AgentHook {
    let hook = AgentHook::try_from(fields.clone()).unwrap();
    assert!(hook.unrecognised.is_empty(), "{:?}", hook.unrecognised);
    serde_json::from_value(fields).unwrap()
}

/// One run that receives events from pane 7.
struct Recorder {
    run: AgentRun,
    stored_tools: BTreeMap<String, u64>,
    capture: Capture,
}

impl Recorder {
    fn new() -> Self {
        Self::with(json!([]))
    }

    fn with(entries: Value) -> Self {
        let revision = entries.as_array().unwrap().len();
        let run = json!({
            "id": "claude:s", "pane_id": 7, "kind": "claude", "session_id": "s",
            "started_at_ms": 1, "revision": revision, "entries": entries,
        });
        Self {
            run: serde_json::from_value(run).unwrap(),
            stored_tools: BTreeMap::new(),
            capture: Capture::default(),
        }
    }

    /// Record an event of session `s`.
    fn event(&mut self, name: &str, fields: Value) -> bool {
        self.event_at(name, fields, 100)
    }

    fn event_at(&mut self, name: &str, mut fields: Value, now_ms: i64) -> bool {
        fields["hook_event_name"] = json!(name);
        fields["session_id"] = json!("s");
        let before = self.run.clone();
        let added =
            self.capture
                .record(7, &mut self.run, &self.stored_tools, &hook(fields), now_ms);
        assert_eq!(added, self.run != before);
        // Entries are only ever appended, and each takes the next revision.
        assert_eq!(self.run.entries[..before.entries.len()], before.entries[..]);
        let new = self.run.entries[before.entries.len()..].iter();
        assert!(new
            .map(|entry| entry.revision)
            .eq(before.revision + 1..=self.run.revision));
        added
    }

    fn batch(&mut self, index: u64, is_last: bool, delta: &str) -> bool {
        let fields = json!({"prompt_id": "turn", "message_id": "m", "index": index,
            "final": is_last, "delta": delta});
        self.event("MessageDisplay", fields)
    }

    fn cut_off(&mut self) -> bool {
        self.capture.cut_off(7, &mut self.run, 100)
    }

    fn entry(&self, index: usize) -> (&str, Option<&str>, Option<&str>, &str) {
        let entry = &self.run.entries[index];
        (
            entry.kind.label(),
            entry.worker_id.as_deref(),
            entry.conversation_turn_id.as_deref(),
            &entry.text,
        )
    }

    fn texts(&self) -> Vec<&str> {
        self.run.entries.iter().map(|e| e.text.as_str()).collect()
    }

    fn ids(&self) -> Vec<&str> {
        let ids = self.run.entries.iter();
        ids.map(|entry| entry.event_id.as_deref().unwrap_or_default())
            .collect()
    }
}

#[test]
fn conversation_is_attributed_and_alternative_completions_are_recorded_once() {
    let mut run = Recorder::new();
    assert!(run.event(
        "UserPromptSubmit",
        json!({"prompt_id": "one", "prompt": "first"})
    ));
    let display = json!({"prompt_id": "one", "message_id": "reply", "index": 0, "final": true,
        "delta": "answer"});
    assert!(run.event("MessageDisplay", display));
    assert!(!run.event("Stop", json!({"last_assistant_message": "answer"})));
    let complete = json!({"prompt_id": "one", "_yinz_claude_turn_complete": true,
        "last_assistant_message": "answer"});
    assert!(!run.event("Stop", complete));
    assert!(run.event(
        "UserPromptSubmit",
        json!({"prompt_id": "two", "prompt": "second"})
    ));
    let stop = json!({"prompt_id": "two", "last_assistant_message": "answer"});
    assert!(run.event("Stop", stop));
    let worker = json!({"agent_id": "w", "agent_type": "general-purpose", "assistant_messages": [{
        "source_id": "claude:s:w:source", "turn_id": "work", "worker_id": "w",
        "created_at_ms": 5, "text": "worker reply", "incomplete": false}]});
    assert!(run.event("SubagentStop", worker));
    let entries: Vec<_> = (0..5).map(|index| run.entry(index)).collect();
    assert_eq!(
        entries,
        [
            ("prompt", None, Some("one"), "first"),
            ("message", None, Some("one"), "answer"),
            ("prompt", None, Some("two"), "second"),
            ("result", None, Some("two"), "answer"),
            ("message", Some("w"), Some("work"), "worker reply"),
        ]
    );
    let times: Vec<_> = run.run.entries.iter().map(|e| e.created_at_ms).collect();
    assert_eq!(times, [100, 100, 100, 100, 5].map(Some));
}

#[test]
fn delayed_completion_is_recorded_on_the_turn_it_names() {
    for worker in [None, Some("w")] {
        for captured in [false, true] {
            let mut run = Recorder::new();
            let on = |turn: &str, mut fields: Value| {
                fields["agent_id"] = json!(worker);
                fields["turn_id"] = json!(turn);
                fields
            };
            run.event("UserPromptSubmit", on("one", json!({"prompt": "first"})));
            if captured {
                let display =
                    json!({"message_id": "m", "index": 0, "final": true, "delta": "answer"});
                run.event("MessageDisplay", on("one", display));
            }
            run.event("UserPromptSubmit", on("two", json!({"prompt": "second"})));
            let stop = on("one", json!({"last_assistant_message": "answer"}));
            assert_eq!(run.event("Stop", stop.clone()), !captured);
            assert!(!run.event("Stop", stop));
            let (index, kind) = if captured {
                (1, "message")
            } else {
                (2, "result")
            };
            assert_eq!(run.entry(index), (kind, worker, Some("one"), "answer"));
            assert_eq!(run.run.entries.len(), 3);
        }
    }
}

#[test]
fn turn_comes_from_the_prompt_id_then_the_turn_id_then_the_workers_prompt() {
    let entry = |revision: u64, worker: Option<&str>, turn: Option<&str>| {
        json!({"kind": "prompt", "revision": revision, "text": "p", "worker_id": worker,
            "conversation_turn_id": turn})
    };
    let run = Recorder::with(json!([
        entry(1, None, Some("main")),
        entry(2, Some("w"), Some("work")),
        entry(3, Some("other"), None)
    ]));
    for (name, fields, expected) in [
        ("Stop", json!({"prompt_id": "p", "turn_id": "t"}), Some("p")),
        ("Stop", json!({"turn_id": "t"}), Some("t")),
        ("Stop", json!({}), Some("main")),
        ("Stop", json!({"agent_id": "w"}), Some("work")),
        (
            "Stop",
            json!({"agent_id": "other"}),
            Some("prompt-revision:3"),
        ),
        ("Stop", json!({"agent_id": "unseen"}), None),
        ("UserPromptSubmit", json!({}), Some("prompt-revision:4")),
        ("UserPromptSubmit", json!({"turn_id": "t"}), Some("t")),
    ] {
        let mut fields = fields;
        fields["hook_event_name"] = json!(name);
        let turn = event_turn(&run.run, &hook(fields.clone()));
        assert_eq!(turn.as_deref(), expected, "{fields}");
    }
}

#[test]
fn identical_text_from_distinct_sources_is_kept() {
    for worker in [None, Some("w")] {
        let mut run = Recorder::new();
        for source in ["first", "second"] {
            let display = json!({"agent_id": worker, "prompt_id": "turn", "message_id": source,
                "index": 0, "final": true, "delta": "same reply"});
            assert!(run.event("MessageDisplay", display.clone()));
            assert!(!run.event("MessageDisplay", display));
        }
        for index in [0, 1] {
            assert_eq!(
                run.entry(index),
                ("message", worker, Some("turn"), "same reply")
            );
        }
    }

    // The same holds for recovered messages, in one event or in two.
    let message = |source: &str| {
        json!({"source_id": source, "worker_id": "w", "turn_id": "turn", "text": "same reply",
            "incomplete": false})
    };
    for payloads in [
        vec![json!([message("first"), message("second")])],
        vec![json!([message("first")]), json!([message("second")])],
    ] {
        let mut run = Recorder::new();
        for messages in payloads {
            let stop = json!({"agent_id": "w", "assistant_messages": messages});
            assert!(run.event("SubagentStop", stop.clone()));
            assert!(!run.event("SubagentStop", stop));
        }
        assert_eq!(run.texts(), ["same reply"; 2]);
    }
}

#[test]
fn live_and_recovered_worker_messages_share_a_source() {
    let live = || {
        json!({"agent_id": "w", "prompt_id": "live", "message_id": "reply", "index": 0,
            "final": true, "delta": "answer"})
    };
    let messages = || {
        json!([{"source_id": "claude:s:w:reply", "worker_id": "w", "turn_id": "source:reply",
            "created_at_ms": 5, "text": "answer", "incomplete": false}])
    };
    let stop = json!({"agent_id": "w", "agent_type": "general-purpose",
        "last_assistant_message": "answer", "assistant_messages": messages()});
    let end = json!({"assistant_messages": messages()});
    for recovery in [("SubagentStop", stop), ("SessionEnd", end.clone())] {
        for recovered_first in [false, true] {
            let mut events = [("MessageDisplay", live()), recovery.clone()];
            if recovered_first {
                events.reverse();
            }
            let mut run = Recorder::new();
            let [(first, fields), (second, later)] = events;
            assert!(run.event(first, fields));
            assert!(!run.event(second, later.clone()));
            assert!(!run.event(second, later));
        }
    }

    // Archives from before sources named the provider are recognized and stay as they are.
    let mut run = Recorder::with(json!([{"revision": 1, "kind": "message", "text": "answer",
        "worker_id": "w", "conversation_turn_id": "old", "created_at_ms": 1,
        "event_id": "message:[\"old\",\"s:w:reply\"]"}]));
    assert!(!run.event("MessageDisplay", live()));
    assert!(!run.event("SessionEnd", end));
}

#[test]
fn message_recovered_while_it_streams_is_not_stored_again() {
    for finishes in [false, true] {
        let mut run = Recorder::new();
        let part = |index: u64, is_last: bool, delta: &str| {
            json!({"agent_id": "w", "prompt_id": "live", "message_id": "reply", "index": index,
                "final": is_last, "delta": delta})
        };
        assert!(!run.event("MessageDisplay", part(0, false, "ans")));
        let stop = json!({"agent_id": "w", "assistant_messages": [{"source_id": "claude:s:w:reply",
            "worker_id": "w", "turn_id": "source:reply", "text": "answer", "incomplete": false}]});
        assert!(run.event("SubagentStop", stop));
        if finishes {
            assert!(!run.event("MessageDisplay", part(1, true, "wer")));
            assert!(run.capture.open().is_empty());
        }
        assert!(!run.cut_off());
        assert_eq!(run.texts(), ["answer"]);
    }
}

#[test]
fn worker_stop_is_reconciled_only_with_its_final_supplied_reply() {
    type Replies = &'static [(&'static str, &'static str)];
    let cases: [(Replies, &str, bool); 6] = [
        (&[("w", "Done.")], "Done.", false),
        (&[("w", "\u{7} Done.\t")], "\rDone.\n", false),
        (
            &[("w", "Done."), ("w", "Done."), ("other", "different")],
            "Done.",
            false,
        ),
        (&[("w", "Done."), ("w", "different")], "Done.", true),
        (&[("other", "Done.")], "Done.", true),
        (&[("w", "different")], "Done.", true),
    ];
    for (replies, reply, is_added) in cases {
        let messages: Vec<_> = (0..)
            .zip(replies)
            .map(|(index, (worker, text))| {
                json!({"source_id": format!("source-{index}"), "worker_id": worker,
                    "turn_id": "recovered", "created_at_ms": 5, "text": text, "incomplete": false})
            })
            .collect();
        let stop = json!({"agent_id": "w", "agent_type": "general-purpose",
            "last_assistant_message": reply, "assistant_messages": messages});
        let mut run = Recorder::new();
        // A replay supplies the final reply too, even though it is no longer new.
        assert!(run.event("SubagentStop", stop.clone()));
        assert!(!run.event("SubagentStop", stop));
        assert_eq!(run.run.entries.len(), replies.len() + usize::from(is_added));
        if is_added {
            assert_eq!(run.ids().pop(), Some(r#"subagent:["s","","w"]"#));
            assert_eq!(
                run.entry(replies.len()),
                ("message", Some("w"), None, "Done.")
            );
        }
    }
}

#[test]
fn worker_replies_with_identical_text_are_kept_for_each_turn() {
    let stop = |fields: Value| {
        let mut stop = json!({"agent_id": "w", "agent_type": "general-purpose",
            "last_assistant_message": "Done."});
        let fields = fields.as_object().unwrap().clone();
        stop.as_object_mut().unwrap().extend(fields);
        stop
    };
    let recovered = json!([{"source_id": "claude:s:w:reply", "turn_id": "three", "worker_id": "w",
        "text": "Done.", "incomplete": false}]);
    let mut run = Recorder::new();
    for fields in [
        json!({"turn_id": "one"}),
        json!({"turn_id": "two"}),
        json!({"turn_id": "three", "assistant_messages": recovered}),
        // Text alone does not identify another report of the same reply.
        json!({}),
    ] {
        assert!(run.event("SubagentStop", stop(fields.clone())));
        assert!(!run.event("SubagentStop", stop(fields)));
    }
    let turns = [Some("one"), Some("two"), Some("three"), None];
    for (index, turn) in turns.into_iter().enumerate() {
        assert_eq!(run.entry(index), ("message", Some("w"), turn, "Done."));
    }

    // An empty agent type marks an internal worker, and an absent one does not.
    let mut run = Recorder::new();
    assert!(!run.event("SubagentStop", stop(json!({"agent_type": ""}))));
    let unnamed = json!({"last_assistant_message": "Done."});
    assert!(run.event("SubagentStop", unnamed));
    assert_eq!(run.ids(), [r#"subagent:["s","","unknown"]"#]);
}

#[test]
fn stream_is_stored_once_when_its_batches_are_whole() {
    let marked = |text: &str| format!("{text}{INCOMPLETE}");
    // Batches in order of arrival, the text once stored, and whether that needs a cut-off.
    type Batches = &'static [(u64, bool, &'static str)];
    let cases: [(&str, Batches, String, bool); 7] = [
        (
            "in order",
            &[(0, false, "a"), (1, true, "b")],
            "ab".into(),
            false,
        ),
        (
            "reordered",
            &[(2, true, "c"), (0, false, "a"), (1, false, "b")],
            "abc".into(),
            false,
        ),
        (
            "repeated",
            &[(0, false, "a"), (0, false, "x"), (1, true, "b")],
            "ab".into(),
            false,
        ),
        (
            "gap",
            &[(0, false, "a"), (2, true, "c")],
            marked("ac"),
            true,
        ),
        ("no end", &[(0, false, "a")], marked("a"), true),
        (
            "changed end",
            &[
                (2, true, "c"),
                (1, true, "b"),
                (0, false, "a"),
                (2, true, ""),
            ],
            marked("abc"),
            false,
        ),
        (
            "end without a successor",
            &[(0, false, "a"), (u64::MAX, true, "z")],
            marked("az"),
            true,
        ),
    ];
    for (case, batches, text, needs_cut_off) in cases {
        let mut run = Recorder::new();
        let stored = batches
            .iter()
            .filter(|(index, is_last, delta)| run.batch(*index, *is_last, delta))
            .count();
        assert_eq!(stored, usize::from(!needs_cut_off), "{case}");
        assert_eq!(run.cut_off(), needs_cut_off, "{case}");
        let turn = (!needs_cut_off).then_some("turn");
        assert_eq!(
            run.entry(0),
            ("message", None, turn, text.as_str()),
            "{case}"
        );
        // Nothing that repeats or continues the message is recorded.
        for (index, is_last, delta) in batches {
            assert!(!run.batch(*index, *is_last, delta), "{case}");
        }
        assert!(run.capture.open().is_empty(), "{case}");
    }

    // The provider can say itself that a message lost something.
    let mut run = Recorder::new();
    let cut = json!({"prompt_id": "turn", "message_id": "m", "index": 0, "final": true,
        "delta": "a", "message_incomplete": true});
    assert!(run.event("MessageDisplay", cut));
    assert_eq!(run.texts(), [marked("a")]);
}

#[test]
fn stream_over_a_limit_is_stored_at_once_with_what_was_kept() {
    // The limit falls inside a character, which is left out whole.
    let mut run = Recorder::new();
    assert!(!run.batch(0, false, &"x".repeat(STREAM_BYTES - 1)));
    assert!(run.batch(1, false, "é"));
    let expected = format!("{}{INCOMPLETE}", "x".repeat(STREAM_BYTES - 1));
    assert!(run.texts() == [expected]);
    assert!(!run.batch(2, true, "more"));

    let mut run = Recorder::new();
    assert!(run.batch(0, true, &"x".repeat(STREAM_BYTES)));
    assert_eq!(run.run.entries[0].text.len(), STREAM_BYTES);

    let mut run = Recorder::new();
    for index in 0..STREAM_BATCHES as u64 {
        assert!(!run.batch(index, false, "x"));
    }
    assert!(!run.batch(0, false, "x"), "a repeated batch needs no room");
    assert!(run.batch(STREAM_BATCHES as u64, true, "x"));
    let expected = format!("{}{INCOMPLETE}", "x".repeat(STREAM_BATCHES));
    assert_eq!(run.texts(), [expected]);
}

#[test]
fn message_without_its_identity_is_not_assembled() {
    let whole = json!({"prompt_id": "turn", "message_id": "m", "index": 0, "final": true,
        "delta": "a"});
    for (key, value) in [
        ("prompt_id", json!("")),
        ("prompt_id", json!(null)),
        ("message_id", json!("")),
        ("message_id", json!(null)),
        ("index", json!(null)),
        ("final", json!(null)),
        ("delta", json!(null)),
    ] {
        let mut fields = whole.clone();
        fields[key] = value;
        let mut run = Recorder::new();
        assert!(!run.event("MessageDisplay", fields), "{key}");
        assert!(run.capture.open().is_empty(), "{key}");
    }
}

#[test]
fn panes_on_one_run_keep_their_own_streams() {
    let mut run = Recorder::new();
    let part = |message: &str, index: u64, is_last: bool| {
        hook(
            json!({"hook_event_name": "MessageDisplay", "session_id": "s", "prompt_id": "turn",
            "message_id": message, "index": index, "final": is_last, "delta": "part"}),
        )
    };
    let tools = BTreeMap::new();
    for (pane, message) in [(7, "a"), (7, "b"), (8, "c"), (9, "d")] {
        run.capture
            .record(pane, &mut run.run, &tools, &part(message, 0, false), 100);
    }
    let on = |pane: u32| (pane, "claude:s".to_owned());
    assert_eq!(run.capture.open(), [on(7), on(8), on(9)]);
    assert!(run.capture.cut_off(7, &mut run.run, 100));
    assert_eq!(run.run.entries.len(), 2);
    run.capture.discard(9);
    assert_eq!(run.capture.open(), [on(8)]);
    assert!(run.capture.is_open("claude:s") && !run.capture.is_open("claude:other"));
    assert!(run
        .capture
        .record(8, &mut run.run, &tools, &part("c", 1, true), 100));
    assert_eq!(run.entry(2), ("message", None, Some("turn"), "partpart"));
}

/// Archives outlive the service that wrote them, so these are the exact ids Scheme writes.
#[test]
fn event_ids_keep_their_spelling() {
    let mut run = Recorder::new();
    let turn = "tür \"1\"\\\n\u{1}";
    let message = json!({"source_id": "claude:s:w:é", "turn_id": turn, "worker_id": "w",
        "text": "recovered", "incomplete": false});
    let events = [
        (
            "UserPromptSubmit",
            json!({"turn_id": turn, "prompt": "ask"}),
            "",
        ),
        (
            "MessageDisplay",
            json!({"turn_id": turn, "message_id": "ü", "index": 0, "final": true, "delta": "m"}),
            r#"message:["tür \"1\"\\\n\u0001","s:ü"]"#,
        ),
        (
            "MessageDisplay",
            json!({"turn_id": "t", "agent_id": "w", "message_id": "m", "index": 0, "final": true,
                "delta": "m"}),
            r#"message:["t","claude:s:w:m"]"#,
        ),
        (
            "SessionEnd",
            json!({"assistant_messages": [message]}),
            r#"message:["tür \"1\"\\\n\u0001","claude:s:w:é"]"#,
        ),
        (
            "Stop",
            json!({"turn_id": turn, "last_assistant_message": " “done” \"ok\"/é\n"}),
            r#"stop:["tür \"1\"\\\n\u0001","“done” \"ok\"/é"]"#,
        ),
        (
            "SubagentStop",
            json!({"turn_id": turn, "agent_id": "wörker", "last_assistant_message": "worked"}),
            r#"subagent:["s","tür \"1\"\\\n\u0001","wörker"]"#,
        ),
        (
            "SessionEnd",
            json!({"messages_omitted": true}),
            r#"omitted:["s",null]"#,
        ),
        (
            "SessionEnd",
            json!({"messages_omitted": true, "turn_id": "t"}),
            r#"omitted:["s","t"]"#,
        ),
    ];
    for (name, fields, id) in events {
        assert!(run.event(name, fields.clone()), "{id}");
        assert_eq!(run.ids().pop(), Some(id));
        if !id.is_empty() {
            assert!(!run.event(name, fields), "{id} is recorded once");
        }
    }
    let omitted = "[earlier assistant content omitted from bounded hook payload]";
    assert_eq!(run.entry(7), ("message", None, None, omitted));

    // Only the parent's own Stop gets an id from its turn and text.
    for (name, fields) in [
        ("Stop", json!({"last_assistant_message": "no turn"})),
        (
            "Stop",
            json!({"turn_id": "", "last_assistant_message": "empty turn"}),
        ),
        (
            "Stop",
            json!({"turn_id": "t", "agent_id": "w", "last_assistant_message": "a worker"}),
        ),
        ("StopFailure", json!({"turn_id": "t"})),
    ] {
        assert!(run.event(name, fields));
        assert_eq!(run.ids().pop(), Some(""));
    }
}

#[test]
fn event_without_an_id_repeats_only_the_entry_before_it() {
    let mut run = Recorder::new();
    let ask =
        |run: &mut Recorder, text: &str| run.event("UserPromptSubmit", json!({"prompt": text}));
    assert!(ask(&mut run, "again"));
    assert!(!ask(&mut run, "again"));
    assert!(ask(&mut run, "other"));
    assert!(ask(&mut run, "again"));
    assert_eq!(run.texts(), ["again", "other", "again"]);
    assert_eq!(run.entry(2).2, Some("prompt-revision:3"));

    // An envelope has an identity, also in a prompt recorded before prompts had ids.
    let envelope =
        "<task-notification>\n<task-id>t1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n\
        <status>completed</status>\n<summary>Done</summary>\n</task-notification>";
    for has_id in [true, false] {
        let mut run = Recorder::new();
        assert!(ask(&mut run, envelope));
        assert!(run.run.entries[0].event_id.is_some());
        if !has_id {
            run.run.entries[0].event_id = None;
        }
        assert!(ask(&mut run, "between"));
        assert!(!ask(&mut run, envelope));
    }
}

fn plan(tool: Value) -> Value {
    json!({"tool_name": "ExitPlanMode", "tool_use_id": "secret-call",
        "tool_input": {"plan": "unsafe plan"}, "tool_capture": tool})
}

fn captured(identity: Option<&str>, arguments: Option<&str>) -> Value {
    let arguments = arguments.map(|text| {
        json!({"text": text, "format": "json", "original_bytes": 1, "truncated": false,
            "redacted": false, "attachments_omitted": false})
    });
    json!({"name": "ExitPlanMode", "call_id": "call", "turn_id": null, "worker_id": "w",
        "parent_call_id": null, "source_event": "PreToolUse", "status": "requested",
        "arguments": arguments, "output": null, "error": null, "duration_ms": null,
        "output_unavailable": false, "metadata_truncated": false, "metadata_redacted": false,
        "identity": identity})
}

#[test]
fn tool_events_are_recorded_once_even_after_their_content_left_memory() {
    let mut run = Recorder::new();
    run.event("UserPromptSubmit", json!({"turn_id": "t", "prompt": "go"}));
    let mut tool = captured(Some("tool:1"), None);
    let call = json!({"tool_name": "Bash", "tool_use_id": "c", "tool_capture": tool.clone()});
    assert!(run.event("PreToolUse", call.clone()));
    assert_eq!(run.ids(), ["", "tool:1"]);
    let entry = &run.run.entries[1];
    assert_eq!(entry.kind, RunEntryKind::ToolCall);
    assert_eq!(entry.worker_id.as_deref(), Some("w"));
    assert_eq!(entry.conversation_turn_id.as_deref(), Some("t"));
    let stored: agent_proto::agents::RunEntry = entry.clone();
    assert_eq!(serde_json::to_value(stored.tool).unwrap(), tool);
    assert!(!run.event("PreToolUse", call.clone()));

    run.run.entries.remove(1);
    run.stored_tools.insert("tool:1".to_owned(), 2);
    let added = run.capture.record(
        7,
        &mut run.run,
        &run.stored_tools,
        &hook(with_name(call)),
        100,
    );
    assert!(!added);

    tool["status"] = json!("succeeded");
    tool["identity"] = json!("tool:2");
    let result = json!({"tool_name": "Bash", "tool_use_id": "c", "tool_capture": tool});
    assert!(run.event("PostToolUse", result));
    assert_eq!(run.entry(1).0, "tool_result");

    // A call without an identity cannot be told from another one.
    let unnamed = json!({"tool_name": "Bash", "tool_capture": captured(None, None)});
    assert!(run.event("PreToolUse", unnamed.clone()));
    assert!(run.event("PreToolUse", unnamed));
}

fn with_name(mut fields: Value) -> Value {
    fields["hook_event_name"] = json!("PreToolUse");
    fields["session_id"] = json!("s");
    fields
}

#[test]
fn plans_and_questions_use_the_captured_arguments_and_identity() {
    let safe = r#"{"plan": "safe plan"}"#;
    for (redacted, truncated) in [(false, false), (true, false), (false, true)] {
        for (arguments, text) in [
            (Some(safe), "safe plan"),
            (Some("cut {\"plan\": \"sa"), "cut {\"plan\": \"sa"),
            (None, "unsafe plan"),
        ] {
            let mut tool = captured(Some("tool:1"), arguments);
            tool["metadata_redacted"] = json!(redacted);
            tool["metadata_truncated"] = json!(truncated);
            let mut run = Recorder::new();
            assert!(run.event("PreToolUse", plan(tool.clone())));
            assert_eq!(run.entry(1), ("plan", None, None, text));
            let id = if redacted || truncated {
                "PreToolUse:tool:1"
            } else {
                "PreToolUse:secret-call"
            };
            assert_eq!(run.ids(), ["tool:1", id]);
            assert!(!run.event("PreToolUse", plan(tool)));
        }
    }

    // A preview that is not JSON stands in for the question too.
    let mut question = plan(captured(Some("tool:1"), Some("which one")));
    question["tool_name"] = json!("AskUserQuestion");
    let mut run = Recorder::new();
    assert!(run.event("PreToolUse", question));
    assert_eq!(run.entry(1), ("question", None, None, "which one"));
}

#[test]
fn text_is_sanitized_and_empty_text_is_dropped() {
    let mut run = Recorder::new();
    assert!(run.batch(0, true, "a\tb\u{7}\r\nc"));
    assert_eq!(run.texts(), ["a    b\nc"]);
    let mut run = Recorder::new();
    assert!(!run.batch(0, true, " \u{7}\n"));
    assert!(run.capture.open().is_empty());
    assert!(!run.event("Stop", json!({"last_assistant_message": " \n"})));
    assert!(run.event("StopFailure", json!({})));
    assert_eq!(run.texts(), ["Turn failed"]);
}

#[test]
fn streamed_backfill_keeps_the_original_message_time() {
    let mut run = Recorder::new();
    run.run.kind = "codex".into();
    for index in [1, 0] {
        run.event(
            "MessageDisplay",
            json!({"archive_only":true,"turn_id":"old","message_id":"m",
                "index":index,"final":index==1,"delta":"words","message_created_at_ms":5}),
        );
    }
    assert_eq!(run.run.entries[0].created_at_ms, Some(5));
}

#[test]
fn codex_live_items_transcript_and_stop_reconcile_in_either_order() {
    let item = |turn: &str, id: &str, text: &str| {
        json!({"archive_only":true, "source":"codex-item", "turn_id":turn,
            "message_id":id, "index":0, "final":true, "delta":text})
    };
    let transcript = json!({"turn_id":"t", "messages_omitted":true, "assistant_messages":[
        {"source_id":"s:offset:1","turn_id":"t","text":"checking"},
        {"source_id":"s:offset:2","turn_id":"t","text":"checking"},
        {"source_id":"s:offset:3","turn_id":"t","text":"done"}
    ]});
    for transcript_first in [true, false] {
        let mut run = Recorder::new();
        run.run.kind = "codex".into();
        if transcript_first {
            assert!(run.event("PostToolUse", transcript.clone()));
        }
        for (id, text) in [("1", "checking"), ("2", "checking"), ("3", "done")] {
            assert_eq!(
                run.event("MessageDisplay", item("t", id, text)),
                !transcript_first
            );
            assert!(!run.event("MessageDisplay", item("t", id, text)));
        }
        assert!(!run.event(
            "Stop",
            json!({"turn_id":"t","last_assistant_message":"done"})
        ));
        assert!(!run.event("PostToolUse", transcript.clone()));
        assert!(run.event("MessageDisplay", item("next", "4", "done")));
        assert_eq!(run.texts(), ["checking", "checking", "done", "done"]);
    }
}

#[test]
fn codex_fast_live_clock_does_not_put_progress_after_failure() {
    let mut run = Recorder::new();
    run.run.kind = "codex".into();
    let progress = json!({"archive_only":true,"source":"codex-item","turn_id":"t",
        "message_id":"item","index":0,"final":true,"delta":"Checking",
        "message_created_at_ms":2900});
    assert!(run.event_at("MessageDisplay", progress.clone(), 1000));
    assert!(run.event_at("StopFailure", json!({"turn_id":"t"}), 1500));
    assert!(!run.event_at("MessageDisplay", progress, 3000));
    run.run
        .entries
        .sort_by_key(|e| (e.created_at_ms, e.revision));
    assert_eq!(run.texts(), ["Checking", "Turn failed"]);
    assert_eq!(run.run.entries[0].created_at_ms, Some(1000));
    assert_eq!(run.run.entries[1].created_at_ms, Some(1500));
}

#[test]
fn codex_stop_prefix_precedes_interleaved_answer_continuation() {
    let head = "a".repeat(STREAM_BYTES);
    let digest = message_sha256(&format!("{head}END"));
    let head_digest = message_sha256(&head);
    let prefix = |run: &mut Recorder, source: &str, id: &str, observed: Option<i64>, now| {
        let chunks = head.as_bytes().chunks(200 * 1024);
        let count = chunks.len();
        for (i, delta) in chunks.enumerate() {
            run.event_at(
                "MessageDisplay",
                json!({"archive_only":true,"source":source,"turn_id":"t","message_id":id,
                    "index":i,"final":i+1 == count,"delta":std::str::from_utf8(delta).unwrap(),
                    "message_created_at_ms":observed,"message_sha256":head_digest}),
                now,
            );
        }
    };
    let tail = |source: &str, id: &str, observed: Option<i64>| {
        json!({"archive_only":true,"source":source,"turn_id":"t",
            "message_id":format!("{id}:part:1"),"index":0,"final":true,"delta":"END",
            "message_created_at_ms":observed})
    };
    for (source, observed) in [("codex-item", 100), ("codex-item", 80), ("transcript", 80)] {
        let mut run = Recorder::new();
        run.run.kind = "codex".into();
        prefix(&mut run, "codex-stop", &digest, None, 100);
        prefix(&mut run, source, "answer", Some(observed), 101);
        let continuation = tail(source, "answer", Some(observed));
        assert!(run.event_at("MessageDisplay", continuation.clone(), 102));
        assert!(!run.event_at("MessageDisplay", tail("codex-stop", &digest, None), 103));
        assert!(!run.event_at("MessageDisplay", continuation, 104));
        // The suffix of a different, delayed item still belongs before the answer.
        assert!(run.event_at(
            "MessageDisplay",
            json!({"archive_only":true,"source":"codex-item","turn_id":"t",
                "message_id":"progress:part:1","index":0,"final":true,"delta":"Checking",
                "message_created_at_ms":105}),
            106,
        ));
        run.run
            .entries
            .sort_by_key(|e| (e.created_at_ms, e.revision));
        let order: Vec<_> = run
            .run
            .entries
            .iter()
            .map(|e| (e.created_at_ms, e.revision))
            .collect();
        assert_eq!(order, [(Some(99), 3), (Some(100), 1), (Some(100), 2)]);
        assert_eq!(run.texts(), ["Checking", head.as_str(), "END"]);
    }
}

#[test]
fn codex_delayed_progress_stays_before_completion_and_replay() {
    for (stop_first, observed, expected) in [(true, 75, 75), (false, 75, 75), (true, 100, 99)] {
        let mut run = Recorder::new();
        run.run.kind = "codex".into();
        let stop = json!({"turn_id":"t", "last_assistant_message":"Done"});
        if stop_first {
            assert!(run.event("Stop", stop.clone()));
        }
        for (i, text) in ["Checking", "Done"].iter().enumerate() {
            let item = json!({"archive_only":true,"source":"codex-item","turn_id":"t",
                "message_id":format!("m{i}"),"index":0,"final":true,"delta":text,
                "message_created_at_ms":if i == 0 { observed } else { 95 }});
            assert_eq!(
                run.event_at("MessageDisplay", item, 200 + i as i64),
                i == 0 || !stop_first
            );
        }
        assert!(!run.event_at("Stop", stop, 250));
        let replay = json!({"archive_only":true,"assistant_messages":[
            {"source_id":"s:offset:1","turn_id":"t","text":"Checking","created_at_ms":70},
            {"source_id":"s:offset:2","turn_id":"t","text":"Done","created_at_ms":90}
        ]});
        assert!(!run.event_at("MessageDisplay", replay, 300));
        run.run
            .entries
            .sort_by_key(|e| (e.created_at_ms, e.revision));
        assert_eq!(run.texts(), ["Checking", "Done"]);
        assert_eq!(run.run.entries[0].created_at_ms, Some(expected));
    }
}

#[test]
fn codex_asymmetric_feeds_pair_each_occurrence_once_across_windows() {
    for transcript_first in [false, true] {
        let mut run = Recorder::new();
        run.run.kind = "codex".into();
        let deliver = |run: &mut Recorder, live: bool, index: usize| {
            let text = ["Checking", "Retrying", "Checking"][index];
            let observed = 210 + index as i64 * 10;
            let fields = if live {
                json!({"archive_only":true, "source":"codex-item", "turn_id":"t",
                    "message_id":format!("item-{index}"), "index":0, "final":true, "delta":text,
                    "message_created_at_ms":observed})
            } else {
                json!({"archive_only":true, "assistant_messages":[
                    {"source_id":format!("s:offset:{index}"), "turn_id":"t", "text":text,
                        "created_at_ms":observed}
                ]})
            };
            run.event_at("MessageDisplay", fields, 240 + index as i64)
        };
        for i in 0..2 {
            assert!(deliver(&mut run, !transcript_first, i));
        }
        for i in 0..3 {
            assert_eq!(deliver(&mut run, transcript_first, i), i == 2);
            assert!(!deliver(&mut run, transcript_first, i));
        }
        assert!(!run.event(
            "Stop",
            json!({"turn_id":"t","last_assistant_message":"Checking"})
        ));
        for i in 0..3 {
            assert!(!deliver(&mut run, false, i));
            assert!(!deliver(&mut run, true, i));
        }
        assert_eq!(run.texts(), ["Checking", "Retrying", "Checking"]);
        assert_eq!(
            run.run
                .entries
                .iter()
                .map(|e| e.created_at_ms.unwrap())
                .collect::<Vec<_>>(),
            [210, 220, 230]
        );
    }
}

#[test]
fn codex_cutoff_keeps_distinct_prose_with_the_same_prefix() {
    let mut run = Recorder::new();
    run.run.kind = "codex".into();
    assert!(run.event(
        "MessageDisplay",
        json!({"archive_only":true,"assistant_messages":[
            {"source_id":"s:offset:1","turn_id":"t","text":"Checking one"}
        ]})
    ));
    assert!(!run.event(
        "MessageDisplay",
        json!({"archive_only":true,"source":"codex-item",
        "turn_id":"t","message_id":"another","index":0,"final":false,"delta":"Checking ",
        "message_sha256":message_sha256("Checking two")})
    ));
    assert!(run.cut_off());
    assert_eq!(run.run.entries[1].text, format!("Checking {INCOMPLETE}"));
}

#[test]
fn codex_clipped_stop_supplies_the_idle_answer_once_in_any_order() {
    let text = "a".repeat(300 * 1024);
    let raw = json!({"session_id":"s","turn_id":"t","hook_event_name":"Stop",
        "last_assistant_message":text})
    .to_string();
    let original = AgentHook::from_json(&raw).unwrap();
    let (bounded, _) = original.broadcast(raw);
    assert_ne!(
        bounded.last_assistant_message(),
        original.last_assistant_message()
    );
    let mut stop = serde_json::to_value(&bounded).unwrap();
    // The Codex reporter marks this change before forwarding.
    stop["message_incomplete"] = json!(true);
    let digest = message_sha256(&text);
    let deliver = |run: &mut Recorder, source: &str, id: &str| {
        for (i, delta) in text.as_bytes().chunks(200 * 1024).enumerate() {
            run.event(
                "MessageDisplay",
                json!({
                    "archive_only":true, "source":source, "turn_id":"t",
                    "message_id":id, "message_sha256":digest, "index":i,
                    "final":i==1, "delta":std::str::from_utf8(delta).unwrap()
                }),
            );
        }
    };
    for first in ["stop", "live", "transcript"] {
        let mut run = Recorder::new();
        run.run.kind = "codex".into();
        match first {
            "live" => deliver(&mut run, "codex-item", "answer"),
            "transcript" => deliver(&mut run, "transcript", "offset:1"),
            _ => {},
        }
        deliver(&mut run, "codex-stop", &digest);
        assert!(!run.event("Stop", stop.clone()));
        // No subsequent hook or transcript flush is needed while idle.
        assert_eq!(run.texts(), [text.as_str()]);
        assert_eq!(
            run.run.entries[0].conversation_turn_id.as_deref(),
            Some("t")
        );
        deliver(&mut run, "codex-item", "answer");
        deliver(&mut run, "transcript", "offset:1");
        deliver(&mut run, "codex-stop", &digest);
        assert!(!run.event("Stop", stop.clone()));
        assert_eq!(run.texts(), [text.as_str()]);
        assert!(run.event(
            "Stop",
            json!({"turn_id":"next","last_assistant_message":"a"})
        ));
    }
}
