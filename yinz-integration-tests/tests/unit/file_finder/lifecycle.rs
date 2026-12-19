use super::*;

const CHOSEN: &str = "/tmp/finder-detach.txt";

/// The editor must be the one that the original finder's selection opened.
fn expect_editor(yinz: &TestSession, editor: &Viewer, finder: &Finder) -> TerminalId {
    let (pane, _, arguments) = editor.started(yinz, finder);
    assert_eq!(arguments, [CHOSEN]);
    pane
}

fn detach_with_owned_pane(editor_open: bool, another_client: bool) {
    let (mut yinz, shell, editor) = start();
    let finder = open_finder(&yinz);
    let marker = if editor_open {
        choose(&yinz, &finder, CHOSEN);
        expect_editor(&yinz, &editor, &finder);
        VIEWER_READY
    } else {
        FINDER_READY
    };
    yinz.wait_until("the owned pane is ready before detach", |grid| {
        grid.contains(marker)
    });
    let other = another_client.then(|| {
        let client = yinz.attach_client(TERMINAL_SIZE);
        client.wait_until("the second client sees the existing pane", |grid| {
            grid.contains(marker)
        });
        client
    });
    yinz.detach_main_client();
    // A reattaching sole client gets a new ID and the departed client's focus; an already
    // attached client takes over with its own ID.
    let client = other.unwrap_or_else(|| yinz.attach_client(TERMINAL_SIZE));
    client.wait_until("the owned pane survives its owner's detach", |grid| {
        grid.contains(marker)
    });
    if !editor_open {
        choose(&yinz, &finder, CHOSEN);
    }
    let pane = expect_editor(&yinz, &editor, &finder);
    wait_for("the editor is focused", || {
        is_focused(&yinz, pane).then_some(())
    });
    client.wait_until("the same editor is shown after detach", |grid| {
        grid.contains(VIEWER_READY) && !grid.contains(FINDER_TITLE)
    });
    client.send_stdin(b"say:detached\r");
    client.wait_until("input still reaches the original editor", |grid| {
        grid.contains("VIEWER HEARD <detached>")
    });
    client.send_stdin(b"\r");
    client.wait_until(
        "the driver closes its editor and restores the shell",
        |grid| {
            grid.contains("$ ")
                && grid.status_bar_appears()
                && !grid.contains(VIEWER_READY)
                && !grid.contains(FINDER_TITLE)
        },
    );
    assert_retired(&yinz, &finder);
    assert_eq!(
        terminals(&yinz).iter().map(terminal_id).collect::<Vec<_>>(),
        [shell]
    );
    client.send_stdin(b"SHELL AFTER EDITOR");
    client.wait_until("the shell takes input again", |grid| {
        grid.contains("SHELL AFTER EDITOR")
    });
    client.quit();
    yinz.quit();
}

#[test]
fn finder_survives_last_client_detach_and_reconnect() {
    detach_with_owned_pane(false, false);
}

#[test]
fn editor_survives_last_client_detach_and_reconnect() {
    detach_with_owned_pane(true, false);
}

#[test]
fn finder_survives_owner_detach_with_another_client() {
    detach_with_owned_pane(false, true);
}

#[test]
fn editor_survives_owner_detach_with_another_client() {
    detach_with_owned_pane(true, true);
}

/// Every pane a `PaneUpdate` stream reported, as (is_plugin, id, plugin_url).
fn reported_panes(events: &[(String, String)]) -> Vec<(bool, u64, String)> {
    let mut reported = vec![];
    for (event_type, json) in events {
        if event_type != "PaneUpdate" {
            continue;
        }
        let event: serde_json::Value = serde_json::from_str(json).unwrap();
        for panes in event["PaneUpdate"]["panes"].as_object().unwrap().values() {
            for pane in panes.as_array().unwrap() {
                reported.push((
                    pane["is_plugin"].as_bool().unwrap(),
                    pane["id"].as_u64().unwrap(),
                    pane["plugin_url"].as_str().unwrap_or_default().to_owned(),
                ));
            }
        }
    }
    reported
}

/// The finder's driver declares no pane: from the first `Alt e` on, no pane report ever lists
/// it, and pressing `Alt e` again finds the running driver rather than starting a second one.
#[test]
fn the_driver_never_has_a_pane_and_a_second_press_keeps_one_instance() {
    let (mut yinz, _shell, _editor) = start();
    let events = yinz.stream_events(&["pane_update"]);
    events.wait_for_event("PaneUpdate");
    let finder = open_finder(&yinz);
    let finder_id = u64::from(finder.id.get());
    let lists_finder = |json: &str| {
        reported_panes(&[("PaneUpdate".into(), json.into())])
            .iter()
            .any(|(is_plugin, id, _)| !is_plugin && *id == finder_id)
    };
    // The stream carried the finder's own pane, so it was live while the driver ran.
    events.wait_for_event_matching("PaneUpdate", lists_finder);

    yinz.send_stdin(&keys::alt('e'));
    // The client sends nothing more until the second launch has been answered, so a line that
    // reaches the finder proves that launch was handled.
    yinz.send_stdin(b"say:handled\r");
    yinz.wait_until("typing after the second press reaches the finder", |grid| {
        grid.contains("FZF HEARD <handled>")
    });
    let drivers = drivers(&yinz);
    assert_eq!(drivers.len(), 1, "{drivers:#?}");
    assert_eq!(drivers[0].pane, Some(false), "{drivers:#?}");

    cancel(&yinz, &finder);
    yinz.wait_until("the overlay is dismissed", |grid| {
        !grid.contains(FINDER_TITLE) && grid.status_bar_appears()
    });
    // Wait for the report that drops the finder's pane, so the stream has caught up with
    // everything the driver did.
    wait_for("a pane report after the finder's exit", || {
        events
            .streamed_events()
            .iter()
            .rfind(|(event_type, _)| event_type == "PaneUpdate")
            .filter(|(_, json)| !lists_finder(json))
            .map(|_| ())
    });
    let reported = reported_panes(&events.streamed_events());
    let driver_panes: Vec<_> = reported
        .iter()
        .filter(|(is_plugin, _, url)| *is_plugin && url.contains("file-finder"))
        .collect();
    assert!(
        driver_panes.is_empty(),
        "a pane report listed the finder's driver: {driver_panes:?}"
    );
    yinz.quit();
}

fn expect_focus(yinz: &TestSession, pane: TerminalId, what: &str) {
    wait_for(what, || is_focused(yinz, pane).then_some(()));
}

/// Focuses `shell`, which takes the keyboard from `away_from`.
fn focus_shell(yinz: &TestSession, shell: TerminalId, away_from: TerminalId) {
    assert_eq!(
        yinz.run_cli_action(CliAction::FocusPaneId {
            pane_id: PaneId::Terminal(shell).to_string(),
        }),
        0
    );
    wait_for("focus moves to the shell", || {
        (is_focused(yinz, shell) && !is_focused(yinz, away_from)).then_some(())
    });
}

/// The driver has no pane, so a second `Alt e` finds nothing to focus. Once the user has moved
/// away, it still brings back what the driver shows: the finder, and later the editor that
/// replaced it, rather than being swallowed.
#[test]
fn a_second_press_after_moving_away_refocuses_the_finder_and_then_its_editor() {
    let (mut yinz, shell, editor) = start();
    let finder = open_finder(&yinz);
    expect_focus(&yinz, finder.id, "the finder is focused");

    focus_shell(&yinz, shell, finder.id);
    yinz.send_stdin(&keys::alt('e'));
    expect_focus(&yinz, finder.id, "the second press refocuses the finder");
    yinz.send_stdin(b"say:finder\r");
    yinz.wait_until("typing reaches the refocused finder", |grid| {
        grid.contains("FZF HEARD <finder>")
    });

    choose(&yinz, &finder, CHOSEN);
    let pane = expect_editor(&yinz, &editor, &finder);
    expect_focus(&yinz, pane, "the editor is focused");
    focus_shell(&yinz, shell, pane);
    yinz.send_stdin(&keys::alt('e'));
    expect_focus(&yinz, pane, "the second press refocuses the editor");
    yinz.send_stdin(b"say:editor\r");
    yinz.wait_until("typing reaches the refocused editor", |grid| {
        grid.contains("VIEWER HEARD <editor>")
    });

    yinz.send_stdin(b"\r");
    yinz.wait_until("the editor closes", |grid| {
        !grid.contains(VIEWER_READY) && grid.status_bar_appears()
    });
    assert_retired(&yinz, &finder);
    yinz.quit();
}
