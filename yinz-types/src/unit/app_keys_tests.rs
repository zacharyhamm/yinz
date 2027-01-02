use super::*;
use crate::structured_render::{
    decode, DecodeError, FrameBuilder, GRAPHICS_MEDIUM_INLINE, RECORD_KIND_APP_KEYS,
};

fn key(name: &str) -> KeyWithModifier {
    name.parse().unwrap()
}

fn keys<const N: usize>(names: [&str; N]) -> BTreeSet<KeyWithModifier> {
    names.map(key).into()
}

/// A report for an app that has the focus.
fn report(keys: KeySet) -> AppKeys {
    AppKeys {
        handled: 3,
        quoted: 2,
        keys: Some(keys),
        focus: Some(AppPaneId::new(7)),
        ..AppKeys::default()
    }
}

fn frame(reports: &[AppKeys]) -> Vec<u8> {
    let mut builder = FrameBuilder::new(4, 1, 1);
    for report in reports {
        builder.push_app_keys(report);
    }
    builder.finish()
}

#[test]
fn a_report_arrives_as_it_was_sent() {
    let full = AppKeys {
        unsettled: true,
        plugin: true,
        menu: Some(MenuKeys::Ready),
        hover: true,
        ..report(KeySet {
            moving: keys(["Ctrl g", "Alt Right"]),
            steady: keys(["Alt ="]),
            others: OtherKeys::Text,
            text: true,
            pair: true,
        })
    };
    let same = AppKeys {
        same_keys: true,
        handled: 9,
        ..AppKeys::default()
    };
    for sent in [full, same, AppKeys::default()] {
        let bytes = frame(std::slice::from_ref(&sent));
        assert_eq!(decode(&bytes).unwrap().app_keys, Some(sent));
    }
    assert_eq!(decode(&frame(&[])).unwrap().app_keys, None);
}

#[test]
fn a_malformed_report_is_rejected() {
    let good = frame(&[AppKeys::default()]);
    let mut old = good;
    old[0] = 3;
    let record = |payload: &[u8]| {
        let mut builder = FrameBuilder::new(4, 1, 1);
        builder.push_record(RECORD_KIND_APP_KEYS, GRAPHICS_MEDIUM_INLINE, |out| {
            out.extend_from_slice(payload)
        });
        builder.finish()
    };
    let both = AppKeys {
        same_keys: true,
        ..report(KeySet::default())
    };
    for (what, bytes) in [
        ("older frame", old),
        (
            "two records",
            frame(&[AppKeys::default(), AppKeys::default()]),
        ),
        ("no report", record(b"{}")),
        ("not JSON", record(b"\xff")),
        (
            "quoted before handled",
            record(br#"{"handled":1,"quoted":2}"#),
        ),
        ("the last keys and others", frame(&[both])),
    ] {
        assert_eq!(
            decode(&bytes).err(),
            Some(DecodeError::BadGraphicsRecord),
            "{what}"
        );
    }
}

#[test]
fn too_many_keybindings_leave_only_the_rest_of_the_report() {
    let moving = ('\u{4e00}'..='\u{9fff}')
        .map(|letter| KeyWithModifier::new(BareKey::Char(letter)))
        .collect();
    let sent = report(KeySet {
        moving,
        ..KeySet::default()
    });
    let bytes = frame(std::slice::from_ref(&sent));
    let expected = AppKeys { keys: None, ..sent };
    assert_eq!(decode(&bytes).unwrap().app_keys, Some(expected));
}

#[test]
fn a_report_can_leave_the_keys_as_they_were() {
    let first = report(KeySet {
        moving: keys(["Ctrl g"]),
        ..KeySet::default()
    });
    let same = || AppKeys {
        handled: 4,
        same_keys: true,
        ..AppKeys::default()
    };
    let mut next = same();
    next.follow(Some(first.clone()));
    assert_eq!((next.handled, next.same_keys), (4, false));
    assert_eq!(next.keys, first.keys);
    // Without one before, there are none.
    let mut alone = same();
    alone.follow(None);
    assert_eq!(alone.keys, None);
    let mut other = report(KeySet::default());
    other.follow(Some(first));
    assert_eq!(other, report(KeySet::default()));
}

#[test]
fn only_what_yinz_does_not_take_is_for_the_pane() {
    use KeyUse::*;
    let bound = |others| {
        report(KeySet {
            moving: keys(["Ctrl g", "Enter", "q"]),
            steady: keys(["Alt ="]),
            others,
            ..KeySet::default()
        })
    };
    let uses = |report: &AppKeys| {
        [
            "Ctrl g",
            "Alt =",
            "q",
            "x",
            "X",
            "Backspace",
            "Alt x",
            "Left",
        ]
        .map(|name| report.use_of(&key(name)))
    };
    assert_eq!(
        uses(&bound(OtherKeys::Pane)),
        [Moving, Steady, Moving, Pane, Pane, Pane, Pane, Pane]
    );
    assert_eq!(
        uses(&bound(OtherKeys::Text)),
        [Moving, Steady, Moving, Steady, Steady, Moving, Moving, Moving]
    );
    assert_eq!(
        uses(&bound(OtherKeys::Yinz)),
        [Moving, Steady, Moving, Moving, Moving, Moving, Moving, Moving]
    );
    // Without the keys everything takes its usual way.
    assert_eq!(uses(&AppKeys::default()), [Pane; 8]);
}

#[test]
fn an_open_menu_takes_the_keys_that_it_uses() {
    use KeyUse::*;
    let uses = |menu| {
        let report = AppKeys {
            menu,
            ..report(KeySet {
                steady: keys(["Alt ="]),
                ..KeySet::default()
            })
        };
        [
            "Esc",
            "Shift Esc",
            "j",
            "Up",
            "Enter",
            "Ctrl j",
            "Alt Enter",
            "x",
            "Alt =",
        ]
        .map(|name| report.use_of(&key(name)))
    };
    let ready = [
        Moving, Moving, Moving, Moving, Moving, Pane, Pane, Pane, Moving,
    ];
    assert_eq!(uses(Some(MenuKeys::Ready)), ready);
    let waiting = [Moving, Moving, Pane, Pane, Pane, Pane, Pane, Pane, Moving];
    assert_eq!(uses(Some(MenuKeys::Waiting)), waiting);
    let closed = [Pane, Pane, Pane, Pane, Pane, Pane, Pane, Pane, Steady];
    assert_eq!(uses(None), closed);
}
