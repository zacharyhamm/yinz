use super::*;

#[test]
fn app_pane_ids_have_one_spelling() {
    for value in [0, 0xab, u64::MAX] {
        let app = AppPaneId::new(value);
        assert_eq!(app.to_string().parse(), Ok(app));
        let json = serde_json::to_string(&app).unwrap();
        assert_eq!(serde_json::from_str::<AppPaneId>(&json).unwrap(), app);
    }
    assert_eq!(AppPaneId::new(0xab).to_string(), "app-00000000000000ab");
    for name in [
        "",
        "app-",
        "app-ab",
        "app-00000000000000AB",
        "app-+0000000000000ab",
        "app-00000000000000abc",
        "00000000000000ab",
        "app-00000000000000ab\n",
        "app-0000000000000é",
    ] {
        assert_eq!(name.parse::<AppPaneId>(), Err(InvalidAppPaneId), "{name:?}");
    }
}

#[test]
fn app_pane_programs_are_plain_and_short() {
    let named = |program: &str| {
        AppPane::new(AppPaneId::new(1), program)
            .program()
            .to_owned()
    };
    assert_eq!(named("gimp"), "gimp");
    assert_eq!(named("\u{1b}[31mgimp\r\n\u{202e}x\u{2028}"), "[31mgimpx");
    assert_eq!(named(" \t\u{7f}"), "app");
    assert_eq!(named(&"é".repeat(500)), "é".repeat(MAX_PROGRAM));
    // What another server sends is checked again.
    let json = r#"{"app":"app-0000000000000001","program":"a\u001bb"}"#;
    assert_eq!(
        serde_json::from_str::<AppPane>(json).unwrap().program(),
        "ab"
    );
}
