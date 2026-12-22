//! The registry is process-wide and `cargo test` shares it between threads, so every test here
//! uses its own generations, plugin IDs and name prefix.
use crate::{internal_ids::PluginId, plugin_commands::*};

fn info(name: &str, description: &str) -> CommandInfo {
    CommandInfo {
        name: name.into(),
        description: description.into(),
    }
}

fn names(plugin: PluginId) -> Vec<String> {
    commands_of(plugin).into_iter().map(|c| c.name).collect()
}

#[test]
fn names_need_two_plain_parts_and_fit_the_limit() {
    let plugin = PluginId::new(100);
    let longest = format!("rule.{}", "a".repeat(MAX_NAME_BYTES - 5));
    for name in ["rule.open", "rule.a-b_c.9", "0.-", longest.as_str()] {
        set(vec![info(name, "")], 100, plugin).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(owner(name), Some(plugin));
    }
    let too_long = format!("{longest}a");
    for name in [
        "",
        "rule",
        ".",
        "rule.",
        ".open",
        "rule..open",
        "Rule.open",
        "rule.op en",
        "rule.é",
        "rule/open",
        "rule.open\n",
        too_long.as_str(),
    ] {
        let error = set(vec![info(name, "")], 100, plugin).unwrap_err();
        assert!(error.contains(&format!("{name:?}")), "{error}");
        assert_eq!(owner(name), None);
    }
    assert_eq!(names(plugin), [longest], "a refused name changed the list");
    assert!(unregister_owner(100));
}

#[test]
fn descriptions_and_list_length_are_limited() {
    let plugin = PluginId::new(110);
    let longest = "é".repeat(MAX_DESCRIPTION_BYTES / 2);
    let accepted = vec![
        info("text.a", ""),
        info("text.b", "one\n\ttwo"),
        info("text.c", &longest),
    ];
    set(accepted.clone(), 110, plugin).unwrap();
    assert_eq!(commands_of(plugin), accepted);
    for description in [format!("{longest}a"), "\u{1b}[31m".into(), "a\rb".into()] {
        let error = set(vec![info("text.d", &description)], 110, plugin).unwrap_err();
        assert!(
            error.contains("\"text.d\"") && error.contains("plain text"),
            "{error}"
        );
    }
    let list = |count| {
        (0..count)
            .map(|n| info(&format!("text.n{n}"), ""))
            .collect()
    };
    assert!(set(list(MAX_COMMANDS + 1), 110, plugin)
        .unwrap_err()
        .contains("at most 64"));
    assert_eq!(
        commands_of(plugin),
        accepted,
        "a refused list changed the commands"
    );
    set(list(MAX_COMMANDS), 110, plugin).unwrap();
    assert_eq!(commands_of(plugin).len(), MAX_COMMANDS);
    // The limit counts the new list, not the one it replaces.
    set(list(MAX_COMMANDS), 110, plugin).unwrap();
    assert!(unregister_owner(110));
}

#[test]
fn a_list_replaces_the_previous_one_and_an_empty_list_clears_it() {
    let plugin = PluginId::new(120);
    set(vec![info("swap.b", "old"), info("swap.a", "")], 120, plugin).unwrap();
    assert_eq!(names(plugin), ["swap.a", "swap.b"]);
    set(vec![info("swap.c", ""), info("swap.b", "new")], 120, plugin).unwrap();
    assert_eq!(
        commands_of(plugin),
        [info("swap.b", "new"), info("swap.c", "")]
    );
    assert_eq!(owner("swap.a"), None);
    let error = set(vec![info("swap.d", "1"), info("swap.d", "2")], 120, plugin).unwrap_err();
    assert!(
        error.contains("\"swap.d\"") && error.contains("more than once"),
        "{error}"
    );
    assert_eq!(names(plugin), ["swap.b", "swap.c"]);
    set(vec![], 120, plugin).unwrap();
    assert!(names(plugin).is_empty());
    assert!(!unregister_owner(120));
}

#[test]
fn a_collision_names_the_owner_and_changes_nothing() {
    let (first, second) = (PluginId::new(130), PluginId::new(131));
    set(vec![info("clash.taken", "mine")], 130, first).unwrap();
    set(vec![info("clash.kept", "")], 131, second).unwrap();
    // The free name comes first, so a partial replacement would show.
    let list = vec![info("clash.free", ""), info("clash.taken", "theirs")];
    let error = set(list.clone(), 131, second).unwrap_err();
    assert!(
        error.contains("\"clash.taken\"") && error.contains("plugin_130"),
        "{error}"
    );
    assert_eq!(names(second), ["clash.kept"]);
    assert_eq!(owner("clash.free"), None);
    assert_eq!(commands_of(first), [info("clash.taken", "mine")]);
    // Ownership belongs to the generation: a replacement of the same plugin waits for disposal.
    assert!(set(vec![info("clash.taken", "")], 132, first).is_err());
    assert!(unregister_owner(130));
    set(list, 131, second).unwrap();
    assert_eq!(names(second), ["clash.free", "clash.taken"]);
    assert!(unregister_owner(131));
}

#[test]
fn removal_is_by_generation() {
    let plugin = PluginId::new(140);
    set(vec![info("gone.old", "")], 140, plugin).unwrap();
    set(vec![info("gone.new", "")], 141, plugin).unwrap();
    assert!(unregister_owner(140));
    assert!(!unregister_owner(140));
    assert_eq!(names(plugin), ["gone.new"]);
    assert!(unregister_owner(141));
}

#[test]
fn a_pipe_message_carries_a_call_only_when_it_has_one() {
    use crate::data::{PipeMessage, PipeSource};
    let mut message = PipeMessage::new(
        PipeSource::Cli("pipe".into()),
        "pr.open",
        &None,
        &None,
        true,
    );
    // What a host without calls sends, and what an ordinary message still looks like.
    let plain = serde_json::to_value(&message).unwrap();
    assert!(plain.get("call").is_none(), "{plain}");
    assert_eq!(
        serde_json::from_value::<PipeMessage>(plain).unwrap(),
        message
    );
    message.call = Some("7".into());
    let call = serde_json::to_value(&message).unwrap();
    assert_eq!(call["call"], "7");
    assert_eq!(
        serde_json::from_value::<PipeMessage>(call).unwrap(),
        message
    );
}
