use super::leaf::{
    identifier, value, value_with_parser, IdentifierMiss, IdentifierProbe, Leaf, LeafError,
    LeafErrorKind, MAX_SOURCE_BYTES, VALUE_PREFIX,
};
use kdl::{KdlDocument, KdlEntry, KdlError, KdlErrorKind, KdlIdentifier, KdlValue};

const PREFIX: &str = "runner \"exec\"\r\n/*界é*/";
const START: usize = 24;

fn identifier_match(source: &str, cursor: usize) -> Leaf<KdlIdentifier> {
    match identifier(source, cursor).unwrap() {
        IdentifierProbe::Match(leaf) => leaf,
        miss => panic!("expected an identifier match, got {miss:?}"),
    }
}

fn assert_identifier(source: &str, start: usize, spelling: &str, decoded: &str) {
    let oracle: KdlIdentifier = spelling.parse().unwrap();
    let leaf = identifier_match(source, start);
    assert_eq!(oracle.value(), decoded);
    assert_eq!(leaf.value, oracle);
    assert_eq!(leaf.value.repr(), Some(spelling));
    assert_eq!(leaf.span, start..start + spelling.len());
    assert_eq!(source.get(leaf.span.clone()), Some(spelling));
    assert_eq!(leaf.value.span().offset(), start);
    assert_eq!(leaf.value.span().len(), spelling.len());
}

fn assert_miss(source: &str, cursor: usize, expected: IdentifierMiss) {
    match identifier(source, cursor).unwrap() {
        IdentifierProbe::Miss { offset, reason } => {
            assert_eq!(offset, cursor);
            assert_eq!(reason, expected);
        },
        other => panic!("expected an identifier miss, got {other:?}"),
    }
}

fn entry_oracle(spelling: &str) -> Result<KdlEntry, KdlError> {
    format!("{VALUE_PREFIX}{spelling}").parse()
}

fn assert_value(source: &str, start: usize, spelling: &str, expected: &KdlValue) {
    let oracle = entry_oracle(spelling).unwrap();
    assert_eq!(oracle.span().offset(), 0);
    assert_eq!(oracle.span().len(), VALUE_PREFIX.len() + spelling.len());
    assert_eq!(oracle.value(), expected, "{spelling:?}");
    let leaf = value(source, start).unwrap();
    assert_eq!(&leaf.value, expected, "{source:?}");
    assert_eq!(leaf.span, start..start + spelling.len(), "{source:?}");
    assert_eq!(source.get(leaf.span), Some(spelling));
}

fn assert_diagnostic(error: &LeafError, oracle: &KdlError, start: usize, prefix: usize) {
    let relative = oracle.span.offset() - prefix;
    assert_eq!(
        error.span,
        start + relative..start + relative + oracle.span.len()
    );
    assert_eq!(
        error.kind,
        LeafErrorKind::Kdl {
            kind: oracle.kind.clone(),
            label: oracle.label,
            help: oracle.help,
        }
    );
}

#[test]
fn property_identifier_probe_preserves_spelling_and_reserved_keyword_fallback() {
    for (keyword, expected) in [
        ("true", KdlValue::Bool(true)),
        ("false", KdlValue::Bool(false)),
        ("null", KdlValue::Null),
    ] {
        let source = format!("{PREFIX}{keyword}");
        assert_miss(&source, START, IdentifierMiss::ReservedKeyword);
        assert_value(&source, START, keyword, &expected);
        let argument: KdlEntry = keyword.parse().unwrap();
        assert!(argument.name().is_none());
        assert_eq!(argument.value(), &expected);
        for spelling in [format!("\"{keyword}\""), format!("r#\"{keyword}\"#")] {
            assert_property_name(&spelling, keyword);
        }
    }
    for name in [
        "trueish",
        "falseValue",
        "nullish",
        "+1",
        "-1",
        "MiXeD",
        "TRUE",
        "Ä界",
        "界",
    ] {
        assert_property_name(name, name);
    }
    for tail in ["", "1name", "٣name", "²name", "=value", "\u{feff}name"] {
        assert_miss(
            &format!("{PREFIX}{tail}"),
            START,
            IdentifierMiss::ExpectedIdentifier,
        );
    }

    let positional = r#""true""#;
    let source = format!("{PREFIX}{positional}");
    assert_identifier(&source, START, positional, "true");
    let argument: KdlEntry = positional.parse().unwrap();
    assert!(argument.name().is_none());
    let expected = KdlValue::String("true".into());
    assert_eq!(argument.value(), &expected);
    assert_value(&source, START, positional, &expected);
}

fn assert_property_name(spelling: &str, decoded: &str) {
    let property = format!("{spelling}=1");
    let source = format!("{PREFIX}{property}");
    assert_identifier(&source, START, spelling, decoded);
    let key_end = START + spelling.len();
    assert_eq!(&source[key_end..], "=1");
    assert_value(&source, key_end + 1, "1", &KdlValue::Base10(1));
    let entry: KdlEntry = property.parse().unwrap();
    let name = entry.name().unwrap();
    assert_eq!(name.value(), decoded);
    assert_eq!(name.span().len(), spelling.len());
    assert_eq!(entry.value(), &KdlValue::Base10(1));
}

#[test]
fn escaped_quotes_and_backslashes_bound_both_leaf_operations() {
    let follower = r#"r"next""#;
    for (spelling, decoded, byte_len) in [
        (r#""q\"//""#, "q\"//", 7),
        (r#""end\\""#, "end\\", 7),
        (r#""co\u{6d}mand""#, "command", 14),
        (
            r#""arg\"/* /- (tag) {} // */\u{e9}""#,
            "arg\"/* /- (tag) {} // */é",
            33,
        ),
    ] {
        let source = format!("{PREFIX}{spelling}{follower}");
        assert_eq!(PREFIX.len(), START);
        assert_eq!(spelling.len(), byte_len);
        assert_identifier(&source, START, spelling, decoded);
        assert_value(&source, START, spelling, &KdlValue::String(decoded.into()));
        assert_eq!(&source[START + byte_len..], follower);
    }
}

#[test]
fn raw_closers_consume_only_the_required_hashes() {
    for (spelling, decoded, suffix) in [
        (r#"r"discarded""#, "discarded", "#=true"),
        (
            r##"r#"/* /- (tag) {} // */"#"##,
            "/* /- (tag) {} // */",
            "##=true",
        ),
        (r###"r##"di"#scarded"##"###, "di\"#scarded", "###=null"),
    ] {
        let source = format!("{PREFIX}{spelling}{suffix}");
        assert_identifier(&source, START, spelling, decoded);
        assert_value(
            &source,
            START,
            spelling,
            &KdlValue::RawString(decoded.into()),
        );
        assert_eq!(&source[START + spelling.len()..], suffix);
        assert_live_argv(&format!(r#"command "demo" /-/-{spelling}{suffix}r"ok""#));
    }
}

#[test]
fn unmatched_raw_closer_recovers_only_the_plain_identifier() {
    let tail = r###"r##"one"#two"#"###;
    let source = format!("{PREFIX}{tail}");
    assert_identifier(&source, START, "r##", "r##");
    let expected = entry_oracle(tail).unwrap_err();
    let error = value(&source, START).unwrap_err();
    assert_diagnostic(&error, &expected, START, VALUE_PREFIX.len());
    assert_eq!(error.span, START..START);
}

#[test]
fn numeric_and_keyword_values_preserve_variant_and_exact_prefix() {
    for (spelling, expected) in [
        ("true", KdlValue::Bool(true)),
        ("false", KdlValue::Bool(false)),
        ("null", KdlValue::Null),
        ("+42", KdlValue::Base10(42)),
        ("-9_12", KdlValue::Base10(-912)),
        ("1.25", KdlValue::Base10Float(1.25)),
        ("-1.2e+3", KdlValue::Base10Float(-1200.0)),
        ("2E-2", KdlValue::Base10Float(0.02)),
        ("-0o17", KdlValue::Base8(-15)),
        ("+0B101", KdlValue::Base2(5)),
        ("0x7fffffffffffffff", KdlValue::Base16(i64::MAX)),
    ] {
        for suffix in ["", "界", r#"r"ok""#, "=true"] {
            assert_value(
                &format!("{PREFIX}{spelling}{suffix}"),
                START,
                spelling,
                &expected,
            );
        }
    }

    for (suffix, candidate) in [
        ("界", "0x8000000000000000界"),
        (r#"r"ok""#, "0x8000000000000000r"),
        ("=truer\"ok\"", "0x8000000000000000"),
    ] {
        let overflow = format!("0x8000000000000000{suffix}");
        let source = format!("{PREFIX}{overflow}");
        let overflow_probe = entry_oracle(candidate).unwrap_err();
        assert_eq!(overflow_probe.kind, KdlErrorKind::Other);
        assert_eq!(overflow_probe.label, None);
        assert_eq!(overflow_probe.help, None);
        assert_eq!(overflow_probe.span.offset(), VALUE_PREFIX.len() + 1);
        assert!(overflow_probe.span.is_empty());
        assert_value(&source, START, "0", &KdlValue::Base10(0));
    }
    assert_value(
        &format!("{PREFIX}0o1000000000000000000000界"),
        START,
        "0",
        &KdlValue::Base10(0),
    );
    assert_live_argv(r#"command "demo" /-/-0x8000000000000000=truer"ok""#);
    assert!(r#"command "demo" /-/-0x7fffffffffffffff=truer"ok""#
        .parse::<KdlDocument>()
        .is_err());
    assert_live_argv(r#"command "demo" /-/-1界=truer"ok""#);
}

fn assert_live_argv(input: &str) {
    let document: KdlDocument = input.parse().unwrap();
    let entries = document.nodes()[0].entries();
    assert_eq!(entries.len(), 2);
    for (entry, expected) in entries.iter().zip(["demo", "ok"]) {
        assert!(entry.name().is_none());
        assert_eq!(entry.value().as_string(), Some(expected));
    }
}

#[test]
fn committed_numeric_errors_do_not_shorten_the_candidate() {
    for (spelling, label, relative) in [
        ("1e", "invalid float", 0..2),
        ("1e+", "invalid float", 0..3),
        ("1.", "invalid float", 0..2),
        ("0b", "invalid binary", 0..2),
        ("0b2", "invalid binary", 0..2),
        ("0o8", "invalid octal", 0..2),
        ("0x", "invalid hexadecimal", 0..2),
        ("-0x", "invalid hexadecimal", 1..3),
        ("+0b2", "invalid binary", 1..3),
        ("-0o8", "invalid octal", 1..3),
        ("-1e", "invalid float", 0..3),
        ("+1.", "invalid float", 0..3),
    ] {
        let oracle = entry_oracle(spelling).unwrap_err();
        assert_eq!(oracle.label, Some(label));
        for suffix in ["", r#"=truer"ok""#] {
            let source = format!("{PREFIX}{spelling}{suffix}");
            let error = value(&source, START).unwrap_err();
            assert_eq!(error.span, START + relative.start..START + relative.end);
            assert_diagnostic(&error, &oracle, START, VALUE_PREFIX.len());
        }
    }
}

#[test]
fn quoted_escape_errors_win_with_and_without_a_closer() {
    for closed in [r#""bad\q""#, r#""é\u{D800}""#] {
        let diagnostics = [closed, &closed[..closed.len() - 1]].map(|spelling| {
            let source = format!("{PREFIX}{spelling}");
            let identifier_oracle = spelling.parse::<KdlIdentifier>().unwrap_err();
            let value_oracle = entry_oracle(spelling).unwrap_err();
            let identifier_error = identifier(&source, START).unwrap_err();
            let value_error = value(&source, START).unwrap_err();
            assert_diagnostic(&identifier_error, &identifier_oracle, START, 0);
            assert_diagnostic(&value_error, &value_oracle, START, VALUE_PREFIX.len());
            (identifier_error, value_error)
        });
        assert_eq!(diagnostics[0], diagnostics[1], "{closed:?}");
        if closed == r#""bad\q""# {
            assert_eq!(diagnostics[0].0.span, START + 5..START + 5);
            assert_eq!(diagnostics[0].1.span, START..START + 5);
        }
    }

    let missing_closer = "\"okay";
    let source = format!("{PREFIX}{missing_closer}");
    let identifier_oracle = missing_closer.parse::<KdlIdentifier>().unwrap_err();
    let value_oracle = entry_oracle(missing_closer).unwrap_err();
    assert_eq!(identifier_oracle.label, Some("string"));
    assert_eq!(value_oracle.label, Some("string"));
    let identifier_error = identifier(&source, START).unwrap_err();
    let value_error = value(&source, START).unwrap_err();
    assert_eq!(identifier_error.span, START + 5..START + 5);
    assert_eq!(value_error.span, identifier_error.span);
    assert_diagnostic(&identifier_error, &identifier_oracle, START, 0);
    assert_diagnostic(&value_error, &value_oracle, START, VALUE_PREFIX.len());

    let closed = r#""okay""#;
    let source = format!("{PREFIX}{closed}");
    assert_identifier(&source, START, closed, "okay");
    assert_value(&source, START, closed, &KdlValue::String("okay".into()));
}

#[test]
fn property_lookahead_propagates_committed_identifier_diagnostics() {
    let prefix = format!("{PREFIX}command \"demo\" ");
    let cursor = 39;
    assert_eq!(prefix.len(), cursor);
    let spelling = r#""bad\q""#;
    let oracle = spelling.parse::<KdlIdentifier>().unwrap_err();
    assert_eq!(oracle.span.offset(), 5);
    assert!(oracle.span.is_empty());
    assert_eq!(oracle.kind, KdlErrorKind::Other);
    assert_eq!((oracle.label, oracle.help), (None, None));

    for tail in [spelling, r#""bad\q"=1"#] {
        let source = format!("{prefix}{tail}");
        let diagnostic = identifier(&source, cursor).unwrap_err();
        assert_eq!(diagnostic.span, 44..44);
        assert_diagnostic(&diagnostic, &oracle, cursor, 0);
        let entry_error = tail.parse::<KdlEntry>().unwrap_err();
        assert_diagnostic(&diagnostic, &entry_error, cursor, 0);

        let value_oracle = entry_oracle(spelling).unwrap_err();
        assert_eq!(value_oracle.label, Some("invalid value"));
        let value_error = value(&source, cursor).unwrap_err();
        assert_eq!(value_error.span, 39..44);
        assert_diagnostic(&value_error, &value_oracle, cursor, VALUE_PREFIX.len());
    }
}

#[test]
fn value_parser_keeps_comments_continuations_and_trivia_in_the_suffix() {
    for (spelling, suffix, expected) in [
        ("true", "/-false", KdlValue::Bool(true)),
        ("true", "/-", KdlValue::Bool(true)),
        ("1", "/*界*/", KdlValue::Base10(1)),
        ("1", "/*", KdlValue::Base10(1)),
        (r#""end\\""#, "/-", KdlValue::String("end\\".into())),
        (r##"r#"ok"#"##, "/*", KdlValue::RawString("ok".into())),
    ] {
        assert_isolated_input(spelling, suffix, &expected);
    }

    let horizontal_space = [
        " ", "\t", "\u{feff}", "\u{a0}", "\u{1680}", "\u{2000}", "\u{2001}", "\u{2002}",
        "\u{2003}", "\u{2004}", "\u{2005}", "\u{2006}", "\u{2007}", "\u{2008}", "\u{2009}",
        "\u{200a}", "\u{202f}", "\u{205f}", "\u{3000}",
    ];
    let newlines = ["\r\n", "\r", "\n", "\u{85}", "\x0c", "\u{2028}", "\u{2029}"];
    let structural = [
        "\\",
        "\\\r\n",
        "\\ \t// continued\r\n",
        "\\ /*界*/\n",
        "\\/*x\r\n*/",
        "\\other",
        "/",
        "// comment",
        "(",
        ")",
        "{",
        "}",
        "<",
        ">",
        "[",
        "]",
        ";",
        "=",
        ",",
        "\"quoted\"",
    ];
    for suffix in horizontal_space
        .into_iter()
        .chain(newlines)
        .chain(structural)
    {
        assert_isolated_input("true", suffix, &KdlValue::Bool(true));
    }
    for control in '\0'..='\u{1f}' {
        assert_isolated_input(
            "true",
            control.encode_utf8(&mut [0; 4]),
            &KdlValue::Bool(true),
        );
    }

    let mut inputs = Vec::new();
    let source = format!("{PREFIX}truenull/*");
    let leaf = value_with_parser(&source, START, |input| {
        inputs.push(input.to_owned());
        input.parse()
    })
    .unwrap();
    assert_eq!(leaf.value, KdlValue::Bool(true));
    assert_eq!(leaf.span, 24..28);
    assert_eq!(&source[28..], "null/*");
    assert_eq!(
        inputs,
        [
            format!("{VALUE_PREFIX}truenull"),
            format!("{VALUE_PREFIX}true")
        ]
    );
}

fn assert_isolated_input(spelling: &str, suffix: &str, expected: &KdlValue) {
    let source = format!("{PREFIX}{spelling}{suffix}");
    let mut inputs = Vec::new();
    let leaf = value_with_parser(&source, START, |input| {
        inputs.push(input.to_owned());
        input.parse()
    })
    .unwrap();
    assert_eq!(&leaf.value, expected);
    assert_eq!(leaf.span, START..START + spelling.len());
    assert_eq!(&source[leaf.span.end..], suffix);
    assert_eq!(inputs, [format!("{VALUE_PREFIX}{spelling}")]);
    assert_value(&source, START, spelling, expected);
}

#[test]
fn full_tail_oracle_can_absorb_or_reject_suffixes_at_the_same_value_boundary() {
    for (spelling, suffix) in [
        ("true", "/-false"),
        ("1", "/*界*/"),
        ("true", "\u{feff}"),
        ("true", "\\\r\n"),
    ] {
        let plain = entry_oracle(spelling).unwrap();
        let full = entry_oracle(&format!("{spelling}{suffix}")).unwrap();
        assert_eq!(full.value(), plain.value());
        assert_eq!(full.span(), plain.span());
        assert_eq!(full.trailing(), Some(suffix));
    }
    for (spelling, suffix, label, relative) in [
        ("true", "/-", "slashdash", 4..6),
        ("1", "/*", "comment", 1..3),
        ("true", "\\", "line escape starts here", 4..5),
    ] {
        let full = entry_oracle(&format!("{spelling}{suffix}")).unwrap_err();
        assert_eq!(full.label, Some(label));
        assert_eq!(full.span.offset(), VALUE_PREFIX.len() + relative.start);
        assert_eq!(full.span.len(), relative.len());
    }
}

#[test]
fn value_rejects_structural_or_trivia_starts_before_calling_kdl() {
    for tail in [
        "",
        "[",
        "]",
        "<",
        ">",
        "(",
        ")",
        "{",
        "}",
        ";",
        "=",
        ",",
        "\t",
        " ",
        "\0",
        "\r\n",
        "\u{feff}",
        "\u{2028}",
        "/-false",
        "// comment",
        "/* comment */",
        "\\\r\n",
        "\\",
    ] {
        let source = format!("{PREFIX}{tail}");
        let error =
            value_with_parser(&source, START, |_| panic!("delegated {tail:?}")).unwrap_err();
        assert_eq!(error.span, START..START);
        assert_eq!(error.kind, LeafErrorKind::ExpectedValue);
    }
}

#[test]
fn source_limit_and_utf8_cursor_are_checked_before_leaf_work() {
    let mut source = format!("1 name /*{}*/", "界".repeat((MAX_SOURCE_BYTES - 11) / 3));
    source.push_str(&" ".repeat(MAX_SOURCE_BYTES - source.len()));
    assert_eq!(source.len(), MAX_SOURCE_BYTES);
    assert_value(&source, 0, "1", &KdlValue::Base10(1));
    assert_identifier(&source, 2, "name", "name");

    let quote = format!("\"{}\"", "x".repeat(MAX_SOURCE_BYTES - 2));
    assert_eq!(identifier_match(&quote, 0).span, 0..MAX_SOURCE_BYTES);
    assert_eq!(value(&quote, 0).unwrap().span, 0..MAX_SOURCE_BYTES);

    source.push(' ');
    assert_eq!(source.len(), MAX_SOURCE_BYTES + 1);
    let error = LeafError {
        span: 0..0,
        kind: LeafErrorKind::SourceTooLong,
    };
    assert_eq!(identifier(&source, 2).unwrap_err(), error);
    assert_eq!(
        value_with_parser(&source, 0, |_| panic!("delegated an over-limit source")).unwrap_err(),
        error
    );

    for cursor in [1, "界".len() + 1, usize::MAX] {
        let error = LeafError {
            span: "界".len().."界".len(),
            kind: LeafErrorKind::InvalidCursor { cursor },
        };
        assert_eq!(identifier("界", cursor).unwrap_err(), error);
        assert_eq!(
            value_with_parser("界", cursor, |_| panic!("delegated an invalid cursor")).unwrap_err(),
            error
        );
    }
}
