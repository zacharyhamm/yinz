use super::*;

#[test]
fn force_materializes_effective_startup_floating_panes_only() {
    let layout = yinz_config::kdl::layout::from_kdl(r#"layout {
        new_tab_template { pane; floating_panes { pane command="/inherited" start_suspended=true; }; }
        tab name="first" { pane; }
        tab name="second" { pane; floating_panes { pane command="/explicit" start_suspended=true; }; }
    }"#,None,None,None).unwrap();
    let original = layout.clone();
    for (tab, expected) in native_startup_tabs(&layout, true, false)
        .iter()
        .zip(["/inherited", "/explicit"])
    {
        let [pane] = tab.floating.as_slice() else {
            panic!("expected one floating pane")
        };
        let Some(Run::Command(command)) = &pane.run else {
            panic!("expected command");
        };
        assert_eq!(command.command, Path::new(expected));
        assert!(!command.hold_on_start);
    }
    assert_eq!(layout, original);
}
