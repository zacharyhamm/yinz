use super::*;
use crate::hook_wire::{flat::FlatHook, HookEvent};
use serde_json::json;

#[test]
fn capture_redacts_before_bounding_and_preserves_unknown_outcomes() {
    let event = HookEvent {
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("exec_command".into()),
        tool_use_id: Some("call-1".into()),
        agent_id: Some("worker".into()),
        tool_input: Some(
            json!({"nested": {"api_key": "sensitive", "api_token":"token-value", "auth_token":"auth-value"}, "command": "PASSWORD=hidden echo ok"}),
        ),
        tool_response: Some(
            json!({"content": [{"type": "image", "data": "attachment"}], "text": "雪\n".repeat(100000)}),
        ),
        ..Default::default()
    };
    let capture = prepare("codex", &event.model()).unwrap();
    let stored = serde_json::to_string(&capture).unwrap();
    assert!(!stored.contains("sensitive"));
    assert!(!stored.contains("token-value"));
    assert!(!stored.contains("auth-value"));
    assert!(!stored.contains("hidden"));
    assert!(!stored.contains("\"data\":\"attachment\""));
    assert_eq!(capture.status, "completed");
    assert!(capture.output.as_ref().unwrap().truncated);
    assert!(capture.output.as_ref().unwrap().attachments_omitted);
    assert!(stored.len() <= 96 * 1024);
    assert!(stored.len() + serde_json::to_string(&capture.text()).unwrap().len() <= 192 * 1024);
    assert!(capture.event_id().unwrap().starts_with("tool:"));
}

#[test]
fn identity_outcome_and_unavailable_output_are_truthful() {
    let mut hook = HookEvent {
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("shell".into()),
        ..Default::default()
    };
    let capture = prepare("custom", &hook.model()).unwrap();
    assert!(capture.event_id().is_none());
    assert!(capture.output_unavailable);
    hook.tool_response = Some(json!({"exit_code": 1, "text": "fine"}));
    assert_eq!(prepare("codex", &hook.model()).unwrap().status, "failed");
    hook.hook_event_name = "PermissionRequest".into();
    assert!(prepare("claude", &hook.model()).is_none());
    hook.hook_event_name = "PostToolUseFailure".into();
    hook.is_interrupt = Some(true);
    assert_eq!(
        prepare("claude", &hook.model()).unwrap().status,
        "cancelled"
    );
    assert!(
        !redact_secrets("-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----")
            .contains("secret")
    );
}

#[test]
fn all_payloads_and_escaped_metadata_respect_serialized_ceilings() {
    let value =
        json!({"text":"\"\\雪\t".repeat(30000), "nested":[{"authorization":"Bearer hidden"}]});
    let hook = HookEvent {
        hook_event_name: "PostToolUseFailure".into(),
        tool_name: Some("\"\\".repeat(10000)),
        tool_use_id: Some("\"\\".repeat(10000)),
        agent_id: Some("\"\\".repeat(10000)),
        turn_id: Some("\"\\".repeat(10000)),
        parent_tool_use_id: Some("\"\\".repeat(10000)),
        tool_input: Some(value.clone()),
        tool_response: Some(value.clone()),
        error: Some(value),
        ..Default::default()
    };
    let capture = prepare("custom", &hook.model()).unwrap();
    for (payload, cap) in [
        (&capture.arguments, 16 * 1024),
        (&capture.output, 64 * 1024),
        (&capture.error, 8 * 1024),
    ] {
        let payload = payload.as_ref().unwrap();
        assert!(payload.truncated && payload.redacted);
        assert!(serde_json::to_vec(payload).unwrap().len() <= cap);
    }
    let bytes = serde_json::to_vec(&capture).unwrap();
    assert!(bytes.len() <= 96 * 1024);
    assert!(bytes.len() + serde_json::to_vec(&capture.text()).unwrap().len() <= 192 * 1024);
    assert!(capture.metadata_truncated);
    assert!(capture.event_id().is_some());
}

#[test]
fn textual_credentials_are_removed_without_erasing_paths_or_commit_hashes() {
    let input = "PASSWORD=hidden Bearer credential== postgres://person:pass@database/path sk-abcdefghijklmnopqrstuvwxyz -----BEGIN PRIVATE KEY-----\nprivate\n-----END PRIVATE KEY-----\n/home/me/repo abcdef0123456789abcdef0123456789abcdef0123";
    let safe = redact_secrets(input);
    for secret in [
        "hidden",
        "credential",
        "person:pass",
        "sk-abcdef",
        "\nprivate\n",
    ] {
        assert!(!safe.contains(secret));
    }
    assert!(safe.contains("database/path"));
    assert!(safe.contains("/home/me/repo"));
    assert!(safe.contains("abcdef0123456789abcdef0123456789abcdef0123"));
}

#[test]
fn multi_part_credentials_are_removed_with_the_text_around_them_kept() {
    let cases = [
        (
            r#"curl -H "Authorization: Basic dXNlcjpodW50ZXIy=" https://host/path"#,
            r#"curl -H "[REDACTED]" https://host/path"#,
        ),
        (
            r#"curl -H "Authorization: Basic $(echo -n "me:hunter2" | base64)" https://host/path"#,
            r#"curl -H "[REDACTED]" https://host/path"#,
        ),
        (
            "> Proxy-Authorization: Basic dXNlcjpodW50ZXIy\n> Accept: */*",
            "> Proxy-[REDACTED]\n> Accept: */*",
        ),
        ("HTTP_AUTHORIZATION=Token hunter2 /home/me", "[REDACTED] /home/me"),
        (
            r#"curl -H 'Authorization: Digest username="me", realm="a b", qop=auth, response="hunter2"' https://host/path"#,
            "curl -H '[REDACTED]' https://host/path",
        ),
        (
            r#"{"Authorization": "Digest username=\"A\\me\", response=\"hunter2\"", "Accept": "*/*"}"#,
            r#"{"[REDACTED]", "Accept": "*/*"}"#,
        ),
        (
            "Authorization: AWS4-HMAC-SHA256 Credential=me/20130524/s3/aws4_request, SignedHeaders=host;range,Signature=hunter2\nHost: s3",
            "[REDACTED]\nHost: s3",
        ),
        (
            r#"Authorization: Token token="hunter2", nonce="hunter2""#,
            "[REDACTED]",
        ),
        (
            r#"curl -H "Authorization: Digest username=CORP\\me, opaque=, response=hunter2" https://host/path"#,
            r#"curl -H "[REDACTED]" https://host/path"#,
        ),
        // A quoted value goes as a whole, also where its parameters are not a plain list.
        (
            r#"AUTHORIZATION="Token token=$(echo hunter2)" run"#,
            r#"[REDACTED]" run"#,
        ),
        (
            r#"{'Authorization': 'Digest username=CORP\me, opaque=, response="hunter2"', 'Accept': '*/*'}"#,
            "{'[REDACTED]', 'Accept': '*/*'}",
        ),
        (
            r#"{"Authorization": "Digest username=\"J Smith\" response=\"hunter2\"", "Accept": "*/*"}"#,
            r#"{"[REDACTED]", "Accept": "*/*"}"#,
        ),
        (
            r#"curl -H "Cookie: a=b; sid=hunter2" https://host/path"#,
            r#"curl -H "[REDACTED]" https://host/path"#,
        ),
        (
            r#"curl -H 'Cookie: a="b"; c=d; sid="hunter2"' https://host/path"#,
            "curl -H '[REDACTED]' https://host/path",
        ),
        (
            "< Set-Cookie: sid=hunter2; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/\n< Vary: *",
            "< Set-[REDACTED]\n< Vary: *",
        ),
        // A JSON string inside a command keeps its escapes.
        (
            r#"\"Authorization: Basic hunter2\" \"Cookie: a=b; sid=hunter2\" https://host"#,
            r#"\"[REDACTED]\" \"[REDACTED]\" https://host"#,
        ),
        (
            r#"-d "{\"Authorization\": \"Basic hunter2\", \"Cookie\": \"a=b; sid=hunter2\"}""#,
            r#"-d "{\"[REDACTED]\", \"[REDACTED]\"}""#,
        ),
        (
            "DB_PASSWORD_2=hunter2 S3_SECRET1=hunter2 DB2_PASSWORD=hunter2 AUTH0_CLIENT_SECRET='hunter 2' run",
            "[REDACTED] [REDACTED] [REDACTED] [REDACTED] run",
        ),
        // Spaces end a cookie, so shell commands and code after it stay.
        (
            "curl -H Cookie:sid=abc https://host; make test; cargo build -p foo",
            "curl -H [REDACTED] https://host; make test; cargo build -p foo",
        ),
        (
            r"curl -H Cookie:a=b\;sid=hunter2 https://host",
            "curl -H [REDACTED] https://host",
        ),
        ("Cookie: a=b;;sid=hunter2 ok", "[REDACTED] ok"),
        ("COOKIE_SECRET=[ab]cdefhunter2 run", "[REDACTED] run"),
        (
            "const cookie: Cookie=parse(x); let y = 2; return y;",
            "const [REDACTED] let y = 2; return y;",
        ),
        (
            "Set-Cookie: a=b; Secure; Expires=Wed, 21-Oct-2026 07:28:00 GMT; HttpOnly; sid=hunter2 seen; ok",
            "Set-[REDACTED] seen; ok",
        ),
        // Header dumps print a value as a list or a byte string.
        (
            "map[Accept:[*/*] Authorization:[Basic dXNlcjpodW50ZXIy] User-Agent:[x]]",
            "map[Accept:[*/*] [REDACTED] User-Agent:[x]]",
        ),
        (
            "map[Authorization:[Bearer hunter2] Set-Cookie:[a=b; Path=/ sid=hunter2; Path=/] Vary:[*]]",
            "map[[REDACTED] Set-[REDACTED] Vary:[*]]",
        ),
        (
            r#"{"Authorization": ["Basic dXNlcjpodW50ZXIy"], "Accept": ["*/*"]}"#,
            r#"{"[REDACTED], "Accept": ["*/*"]}"#,
        ),
        (
            r#"{\"Authorization\": [\"Basic hunter2\"], \"Accept\": [\"*/*\"]}"#,
            r#"{\"[REDACTED], \"Accept\": [\"*/*\"]}"#,
        ),
        (
            "{\"Set-Cookie\": [\n  \"a=[b]; Path=/\",\n  \"sid=hunter2\"\n],\n\"Vary\": [\"*\"]}",
            "{\"Set-[REDACTED],\n\"Vary\": [\"*\"]}",
        ),
        (
            "{'Authorization': b'Basic dXNlcjpodW50ZXIy', 'Accept': b'*/*'}",
            "{'[REDACTED], 'Accept': b'*/*'}",
        ),
        (
            r#"{\"token\": \"hunter2\", \"Cookie\": TOKEN=hunter2, \"a\": \"b\"}"#,
            r#"{\"[REDACTED], \"[REDACTED] \"a\": \"b\"}"#,
        ),
        // A command substitution can hold another one.
        (
            r#"curl -H "Authorization: Basic $(echo -n "$(id -un):hunter2" | base64)" x"#,
            r#"curl -H "[REDACTED]" x"#,
        ),
        (
            "PASSWORD:hunter2 PASSWORD : hunter2 PASSWORD=:hunter2 PASSWORD: :hunter2 run",
            "[REDACTED] [REDACTED] [REDACTED] [REDACTED] run",
        ),
    ];
    for (input, expected) in cases {
        let safe = redact_secrets(input);
        assert_eq!(safe, expected, "{input}");
        // Stored captures are redacted again on every hop.
        for (next, _) in cases {
            let joined = redact_secrets(&format!("{input} {next}"));
            assert_eq!(redact_secrets(&joined), joined, "{input} {next}");
        }
    }
}

// The hook that redacts a tool response has one second for its report. A rule that scans the rest
// of the line from every match makes this test exceed the runner's time limit.
#[test]
fn a_long_line_of_cookies_is_scanned_once() {
    let count = 2 * 1024 * 1024 / "cookie:a=b ".len();
    assert_eq!(
        redact_secrets(&"cookie:a=b ".repeat(count)),
        "[REDACTED] ".repeat(count)
    );
}

#[test]
fn text_about_credentials_is_unchanged() {
    for text in [
        "Basic authorization needs a header, and a cookie holds name=value pairs.",
        "The authorization header takes Basic, Digest or Token; see docs/auth2/basic.md.",
        "Delete cookies; then set a=b in /home/me/auth0/config and check 2 tokens.",
        "commit 0a1b2c3d4e5f60718293a4b5c6d7e8f901234567 in src/token2/cookie.rs:12:4",
        "use oauth2::basic::BasicClient;",
        "test auth::login::works ... ok",
    ] {
        assert_eq!(redact_secrets(text), text);
    }
}

#[test]
fn status_uses_structured_evidence_and_never_output_words() {
    for (response, expected) in [
        (json!({"text":"error failed denied"}), "completed"),
        (json!({"isError":false}), "succeeded"),
        (json!({"exit_code":0}), "succeeded"),
        (json!({"exit_code":3}), "failed"),
    ] {
        let hook = HookEvent {
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("shell".into()),
            tool_response: Some(response),
            ..Default::default()
        };
        assert_eq!(prepare("codex", &hook.model()).unwrap().status, expected);
    }
}

#[test]
fn attachments_keep_nested_mime_metadata_and_omit_the_body() {
    let hook = HookEvent {
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("read_image".into()),
        tool_response: Some(
            json!({"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":"unretained-image-body"}}),
        ),
        ..Default::default()
    };
    let capture = prepare("claude", &hook.model()).unwrap();
    let output = capture.output.unwrap();
    assert!(output.attachments_omitted);
    assert!(output.text.contains("image/png"));
    assert!(!output.text.contains("unretained-image-body"));
}

#[test]
fn supplied_small_payloads_are_sanitized_even_with_preexisting_flags() {
    for (format, text, attachments) in [
        (
            "text",
            "PASS\x1b[31mWORD=hidden\x1b[0m\n雪\tresult\x07".into(),
            false,
        ),
        (
            "json",
            r#"{"password":"hidden", "unfinished":"value"#.into(),
            false,
        ),
        ("unknown", "PASSWORD=hidden".into(), false),
        (
            "json",
            json!({"nested":{"api_key":"hidden"},
            "content":[{"type":"image", "data":"image-body"}],
            "text":"\x1b]0;window-title\x07雪\tresult\x1b[31m"})
            .to_string(),
            true,
        ),
    ] {
        let hook = HookEvent {
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("PASS\nWORD=metadata-hidden\x1b[31m".into()),
            tool_use_id: Some("call".into()),
            ..Default::default()
        };
        let mut capture = prepare("codex", &hook.model()).unwrap();
        let identity = capture.identity.clone();
        capture.output = Some(Payload {
            text,
            format: format.into(),
            original_bytes: 1234,
            redacted: true,
            truncated: true,
            attachments_omitted: false,
        });
        capture.normalize().unwrap();
        assert_eq!(capture.identity, identity);
        assert_eq!(capture.status, "completed");
        assert!(!capture.name.contains("metadata-hidden"));
        assert!(capture.metadata_redacted);
        let output = capture.output.as_ref().unwrap();
        assert_eq!(output.original_bytes, 1234);
        assert!(output.redacted && output.truncated);
        assert_eq!(output.attachments_omitted, attachments);
        assert!(matches!(output.format.as_str(), "json" | "text"));
        for forbidden in ["hidden", "image-body", "\x1b", "window-title", "[31m"] {
            assert!(!output.text.contains(forbidden), "{format}: {forbidden}");
        }
        let normalized = capture.clone();
        capture.normalize().unwrap();
        assert_eq!(capture, normalized);
    }
}

#[test]
fn normalization_preserves_redacted_payload_at_serialized_limit() {
    let hook = HookEvent {
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("shell".into()),
        tool_response: Some(json!(format!("PASSWORD=a {}", "x".repeat(65_413)))),
        ..Default::default()
    };
    let mut capture = prepare("codex", &hook.model()).unwrap();
    let output = capture.output.as_ref().unwrap();
    assert!(output.redacted);
    assert!(!output.truncated);
    assert_eq!(output.text.len(), 65_424);
    assert_eq!(serde_json::to_vec(output).unwrap().len(), OUTPUT_BYTES);
    let original = capture.clone();
    for _ in 0..2 {
        capture.normalize().unwrap();
        assert_eq!(capture.output.as_ref().unwrap().text.len(), 65_424);
        assert_eq!(capture, original);
    }
}

#[test]
fn prepared_capture_normalization_preserves_outcomes_provenance_and_omissions() {
    let hook = HookEvent {
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("shell".into()),
        tool_use_id: Some("call".into()),
        tool_response: Some(json!({"password":"x", "text":"雪".repeat(30000)})),
        tool_input: Some(json!({"password":"x"})),
        duration_ms: Some(123),
        ..Default::default()
    };
    for status in [
        "requested",
        "cancelled",
        "failed",
        "denied",
        "succeeded",
        "completed",
    ] {
        for omitted in [false, true] {
            let mut capture = prepare("codex", &hook.model()).unwrap();
            capture.status = status.into();
            capture.metadata_redacted = true;
            capture.metadata_truncated = true;
            if omitted {
                capture.identity = None;
                capture.omit_payload();
            }
            let original = capture.clone();
            for _ in 0..2 {
                capture.normalize().unwrap();
                assert_eq!(capture, original);
            }
        }
    }
}

#[test]
fn malformed_prepared_identities_are_rejected_without_rewriting_them() {
    let hook = HookEvent {
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("shell".into()),
        ..Default::default()
    };
    for identity in [
        String::new(),
        format!("tool:{}", "a".repeat(63)),
        format!("tool:{}", "a".repeat(65)),
        format!("tool:{}", "g".repeat(64)),
        format!("other:{}", "a".repeat(64)),
    ] {
        let mut capture = prepare("codex", &hook.model()).unwrap();
        capture.identity = Some(identity);
        let original = capture.clone();
        assert!(capture.normalize().is_err());
        assert_eq!(capture, original);
    }
}
