use yinz_plugin_sdk::{
    palette::{Reply, Scope, View},
    testing::Harness,
    types::data::{InputMode, ModeInfo, PaletteColor},
    Actor, Event, Plugin,
};

pub const UNAVAILABLE: &str = "Palette callback is no longer available";

pub fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

pub fn palette_scope(opening: u64, revision: u64) -> Scope {
    Scope {
        registration: "palette:1".into(),
        opening,
        view: 1,
        revision,
    }
}

/// The handle of a named action, of the nested source, or of the form's submission.
pub fn handle(reply: &Reply, id: &str) -> String {
    let (actions, other) = match reply {
        Reply::Actions { actions } => (actions, None),
        Reply::View {
            view: View::Actions {
                actions, source, ..
            },
        } => (actions, source.clone()),
        Reply::View {
            view: View::Form {
                actions, handle, ..
            },
        } => (actions, Some(handle.clone())),
        _ => panic!("no handles in {reply:?}"),
    };
    if id.is_empty() {
        return other.unwrap();
    }
    let found = actions.iter().find(|action| action.id == id);
    found
        .unwrap_or_else(|| panic!("no {id} in {reply:?}"))
        .handle
        .clone()
}

/// The SDK assigns handles to actions before the nested source or submission.
pub fn assign_handles(reply: &mut Reply, next: &mut usize) {
    let (actions, last) = match reply {
        Reply::Actions { actions } => (actions, None),
        Reply::View {
            view: View::Actions {
                actions, source, ..
            },
        } => (actions, source.as_mut()),
        Reply::View {
            view: View::Form {
                actions, handle, ..
            },
        } => (actions, Some(handle)),
        _ => return,
    };
    for handle in actions
        .iter_mut()
        .map(|action| &mut action.handle)
        .chain(last)
    {
        *handle = format!("palette:{next}");
        *next += 1;
    }
}

/// Every command since `start` ran as the acting client, and the script is exhausted.
pub fn verify_commands<P: Plugin>(harness: &Harness<P>, actor: &Actor, start: usize) {
    harness.verify().unwrap();
    for command in &harness.commands()[start..] {
        assert_eq!(command.call.actor, Some(Some(actor.clone())));
    }
}

/// Deliver mode updates and check that only new theme colors redraw what the plugin shows.
/// `deliver` returns whether the event redraws.
pub fn assert_redraws_for_themes(mut deliver: impl FnMut(Event) -> bool) {
    let mode = |shade, mode| {
        let mut info = ModeInfo {
            mode,
            ..Default::default()
        };
        info.style.colors.text_unselected.base = PaletteColor::Rgb((shade, shade, shade));
        Event::ModeUpdate(info)
    };
    assert!(deliver(mode(10, InputMode::Normal)));
    assert!(!deliver(mode(10, InputMode::Normal)));
    assert!(!deliver(mode(10, InputMode::Locked)));
    assert!(deliver(mode(200, InputMode::Locked)));
}
