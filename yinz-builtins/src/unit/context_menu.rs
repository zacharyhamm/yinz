use super::*;

#[test]
fn context_menu_shortening_preserves_scheme_whitespace_and_codepoints() {
    assert_eq!(shorten("\u{feff} hello\u{a0}\tworld \n"), "hello world");
    assert_eq!(shorten("\u{85}a"), "\u{85}a");
    assert_eq!(shorten(&"界".repeat(24)), "界".repeat(24));
    assert_eq!(shorten(&"界".repeat(25)), format!("{}…", "界".repeat(24)));
}

#[test]
fn context_menu_copy_preserves_metadata_and_cleans_separators() {
    let mut copy = ContextMenuItem::new("Copy", vec![]);
    copy.context.insert("custom".into(), "retained".into());
    let close = ContextMenuItem::new("Close", vec![]);
    let items = vec![
        ContextMenuItem::separator(),
        copy.clone(),
        ContextMenuItem::separator(),
        ContextMenuItem::separator(),
        close.clone(),
        ContextMenuItem::separator(),
    ];
    assert_eq!(configured_items(items.clone(), None), vec![close]);
    let result = configured_items(items, Some(" selected "));
    copy.label = "Copy \"selected\"".into();
    assert_eq!(result[0], copy);
    assert_eq!(result.len(), 3);
}
