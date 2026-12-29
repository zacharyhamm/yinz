use super::*;

#[test]
fn standard_context_whitelists_title_and_uses_page_assets() {
    let longest = "🦀".repeat(64);
    for (title, expected) in [
        (json!(longest), longest.as_str()),
        (json!("🦀".repeat(65)), "yinz"),
        (json!("é".repeat(65)), "yinz"),
        (json!("\u{00a0}\u{2003}"), "yinz"),
        (json!("a\u{0085}b"), "yinz"),
        (json!("a\u{007f}"), "yinz"),
        (json!(12), "yinz"),
    ] {
        let context = standard_context("login", &json!({"title": title, "poll": null}), &[]);
        assert_eq!(context["title"], expected);
        assert_eq!(context["config"]["title"], expected);
        assert_eq!(context["config"]["poll"]["list_ms"], 3000);
        assert_eq!(context["styles"], json!(["/static/app.css"]));
        assert_eq!(context["scripts"], json!(["/static/login.js"]));
        assert!(document(&context)
            .unwrap()
            .as_str()
            .contains("id=\"login-form\""));
    }
}

#[test]
fn bootstrap_has_deterministic_script_data_and_rejects_unsafe_assets() {
    let mut context = standard_context("app", &Value::Null, &[]);
    let special = "</script>&\u{2028}\u{2029}";
    context["config"] = json!({"b": [2, 1], "a": {"b": special, "a": 1}});
    let rendered = shell(&context).unwrap();
    assert!(rendered.as_str().contains(
        r#"{"a":{"a":1,"b":"\u003c/script\u003e\u0026\u2028\u2029"},"b":[2,1]}</script>"#
    ));
    context["config"] = json!({"a": {"a": 1, "b": special}, "b": [2, 1]});
    assert_eq!(rendered, shell(&context).unwrap());
    for url in [
        "//elsewhere",
        "/a%2fb",
        "/a%5cb",
        "/a%00b",
        "/a b",
        "/a\\b",
        "https://host/",
    ] {
        context["scripts"] = json!([url]);
        context["styles"] = json!([url]);
        assert!(head(&context).is_err(), "{url:?}");
        assert!(shell(&context).is_err(), "{url:?}");
        assert!(login(&context).is_err(), "{url:?}");
    }
}

#[test]
fn bootstrap_preflight_and_emission_caps_are_independent() {
    let mut context = standard_context("app", &Value::Null, &[]);
    let numbers = vec![0; 50_000];
    let exact = MAX_HTML - (32 + 32 + 50_000 * 32 + 3 + 3 + 2);
    context["config"] = json!({"n": numbers, "s": "a".repeat(exact)});
    assert!(shell(&context).is_ok());
    assert!(login(&context).is_ok());
    context["config"]["s"] = json!("a".repeat(exact + 1));
    assert!(serde_json::to_vec(&context["config"]).unwrap().len() < MAX_HTML);
    assert!(shell(&context).is_err());
    assert!(login(&context).is_err());

    context["config"] = json!("&".repeat(MAX_HTML / 6));
    assert!(shell(&context).is_err());
}

#[test]
fn document_composes_bounded_caller_fragments() {
    let context = standard_context("app", &Value::Null, &[]);
    let composed = document_with(
        &context,
        |_| Html::from_trusted("<title>replacement</title>".into()),
        |_| Html::from_trusted("<p>body</p>".into()),
        |_| panic!("app selects shell"),
    )
    .unwrap();
    assert_eq!(
        composed.as_str(),
        "<!doctype html><html lang=\"en\"><head><title>replacement</title></head><body><p>body</p></body></html>"
    );
    assert!(document_with(
        &context,
        |_| Html::from_trusted("x".repeat(MAX_HTML)),
        shell,
        login
    )
    .is_err());
}

#[test]
fn json_cost_and_markdown_fit_include_escapes_and_tags() {
    let input = json!({"markdown": "**a**\\ 🦀\n\u{0000}"});
    let rich = event(&input, None, false).unwrap();
    assert!(rich.used_markdown);
    let encoded = serde_json::to_string(rich.html.as_str()).unwrap();
    let cost = encoded.len() - 2;
    assert!(cost > rich.html.as_str().len());
    assert_eq!(json_cost(rich.html.as_str()), cost);
    assert!(event(&input, Some(cost), false).unwrap().used_markdown);
    assert!(!event(&input, Some(cost - 1), false).unwrap().used_markdown);
    assert_eq!(
        json_cost("\"\\\u{0008}\u{000c}\n\r\t\u{001f}🦀"),
        serde_json::to_string("\"\\\u{0008}\u{000c}\n\r\t\u{001f}🦀")
            .unwrap()
            .len()
            - 2
    );
}

#[test]
fn callback_failure_propagates_through_history_and_reader() {
    let fail =
        |_: &Value, _: Option<usize>, _: bool| -> Result<Rendered> { bail!("fixture hook failed") };
    assert_eq!(
        enrich_history(
            &json!({"events": [{}]}),
            Html::default(),
            Html::default(),
            fail
        )
        .unwrap_err()
        .to_string(),
        "fixture hook failed"
    );
    assert_eq!(
        enrich_reader(&json!({"header": "", "tool": "", "markdown": ""}), fail)
            .unwrap_err()
            .to_string(),
        "fixture hook failed"
    );
}

#[test]
fn timeline_display_never_displaces_rich_history() {
    let render = |display: Value| {
        let mut page = json!({"events":[{"markdown":"body"}]});
        if !display.is_null() {
            page["plugin_timeline"] = display;
        }
        enrich_history(
            &page,
            Html::default(),
            Html::default(),
            |event, budget, plain| {
                assert_eq!(event, &json!({"markdown":"body"}));
                assert!(!plain && budget.unwrap() > MAX_RESPONSE - 200);
                Ok(Rendered {
                    html: Html::from_trusted("x".repeat(MAX_RESPONSE - 200))?,
                    used_markdown: true,
                })
            },
        )
        .unwrap()
    };
    let bare = render(Value::Null);
    assert_eq!(render(json!({"text":"y".repeat(300)})), bare);
    let small = render(json!({"run":"r"}));
    assert_eq!(small["plugin_timeline"]["run"], "r");
    assert_eq!(small["events"], bare["events"]);
}
