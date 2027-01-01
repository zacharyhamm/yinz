use super::*;

use crate::postcard::tests::handshake;

#[test]
fn postcard_requires_both_capabilities_or_stays_on_json() -> Result<()> {
    for caps in [
        vec![],
        vec![CAPABILITY],
        vec![MESSAGE_CAPABILITY],
        vec![CAPABILITY, MESSAGE_CAPABILITY],
    ] {
        let mut ready = v1::Ready::fixture();
        ready
            .capabilities
            .extend(caps.iter().copied().map(String::from));
        let session = v1::Session::negotiate(&v1::Hello::default(), ready)?;
        let selection = if let Some(host) = Handshake::after_ready(session.ready()) {
            let offer = host.offer()?;
            assert!(matches!(Control::read(&offer)?, Control::Messages(_)));
            let (reply, runner) = host.respond(&offer)?;
            assert!(runner.unwrap().has(105, 2));
            host.accept(&reply)?
        } else {
            None
        };
        assert_eq!(
            matches!(
                crate::postcard::Codec::from(selection),
                crate::postcard::Codec::Json
            ),
            caps.len() < 2
        );
    }
    Ok(())
}

// Model a peer that supports only this revision of the message under test.
pub(in crate::postcard) fn negotiate_revision(id: u16, revision: u16) -> Negotiated {
    let host = handshake();
    let mut peer = HOST_OFFER.inventory().clone();
    peer.revisions
        .retain(|r| r.id != id || r.revision == revision);
    let offer = Control::Messages(peer).frame().unwrap();
    host.respond(&offer).unwrap().1.unwrap()
}

fn extra(inventory: &mut Inventory, id: u16, revision: u16) {
    let old = inventory.revisions.iter().find(|r| r.id == id).unwrap();
    inventory.revisions.push(Revision {
        revision,
        identity: format!("{revision:064x}"),
        ..old.clone()
    });
}

#[test]
fn unequal_sets_pick_highest_matching_identity_per_message() {
    let mut host = Inventory::local();
    // Start from the original revisions before simulating independent upgrades.
    host.revisions.retain(|r| r.revision == 1);
    let mut runner = host.clone();
    for id in [5, 14] {
        extra(&mut host, id, 2);
        extra(&mut runner, id, 2);
    }
    extra(&mut runner, 5, 3);
    extra(&mut host, 14, 4);
    extra(&mut host, 13, 6);
    runner
        .revisions
        .iter_mut()
        .find(|r| (r.id, r.revision) == (14, 2))
        .unwrap()
        .identity = "a".repeat(64);
    runner.revisions.retain(|r| r.id != 15);
    runner.revisions.reverse();
    let chosen = select(&host, &runner).unwrap().unwrap();
    assert!(chosen.contains(&(5, 2)));
    assert!(chosen.contains(&(14, 1)));
    assert!(chosen.contains(&(30, 1)));
    assert!(chosen.contains(&(13, 1)));
    assert!(!chosen.iter().any(|&(id, _)| id == 15));
    assert_eq!(chosen, select(&runner, &host).unwrap().unwrap());
}

#[test]
fn retired_peer_ids_are_unmatched_in_either_role() {
    let id = 2;
    assert!(crate::postcard::check_ids(&[id]).is_err());
    let local = Inventory::local();
    let expected = select(&local, &local).unwrap().unwrap();
    let mut older = local.clone();
    older.revisions.push(Revision {
        id,
        revision: 1,
        identity: "a".repeat(64),
        required: false,
    });

    let offer = Control::Messages(older.clone()).frame().unwrap();
    let (_, runner) = handshake().respond(&offer).unwrap();
    assert_eq!(runner.unwrap().0, expected);
    let reply = Control::Selection(Selection {
        runner: older.clone(),
        selected: expected.clone(),
    })
    .frame()
    .unwrap();
    assert_eq!(handshake().accept(&reply).unwrap().unwrap().0, expected);

    older.revisions.last_mut().unwrap().required = true;
    let offer = Control::Messages(older.clone()).frame().unwrap();
    let (reply, runner) = handshake().respond(&offer).unwrap();
    assert!(runner.is_none());
    assert!(matches!(
        Control::read(&reply).unwrap(),
        Control::Decline(_)
    ));
    let decline = Control::Decline(older).frame().unwrap();
    assert!(handshake().accept(&decline).unwrap().is_none());
}

#[test]
fn zero_id_or_revision_is_invalid_even_for_an_optional_peer_message() {
    for (id, revision) in [(0, 1), (u16::MAX, 0)] {
        let mut peer = Inventory::local();
        peer.revisions.push(Revision {
            id,
            revision,
            identity: "a".repeat(64),
            required: false,
        });
        let offer = Control::Messages(peer).frame().unwrap();
        assert!(handshake().respond(&offer).is_err());
    }
}

#[test]
fn missing_required_messages_and_incompatible_envelope_decline() {
    for id in [1, 30, 33, 36, 0] {
        let mut peer = Inventory::local();
        if id == 0 {
            peer.envelope += 1;
        } else {
            peer.revisions.retain(|r| r.id != id);
        }
        let offer = Control::Messages(peer.clone()).frame().unwrap();
        let (reply, negotiated) = handshake().respond(&offer).unwrap();
        assert!(negotiated.is_none());
        assert!(matches!(
            Control::read(&reply).unwrap(),
            Control::Decline(_)
        ));
        let decline = Control::Decline(peer).frame().unwrap();
        assert!(handshake().accept(&decline).unwrap().is_none());
    }
}

#[test]
fn negotiated_messages_can_only_narrow_ready_capabilities() {
    let mut ready = v1::Ready::fixture();
    ready
        .capabilities
        .extend(["describe", "describe-names"].map(String::from));
    let session = v1::Session::negotiate(&v1::Hello::default(), ready).unwrap();
    for (id, cap) in [
        (13, "render"),
        (14, "pipe"),
        (15, "palette"),
        (16, "web"),
        (17, "describe"),
        (18, "describe-names"),
        (19, "workers"),
        (31, "render"),
        (32, "render"),
        (34, "describe"),
        (35, "describe-names"),
    ] {
        let mut peer = Inventory::local();
        peer.revisions.retain(|r| r.id != id);
        let mut limited = session.clone();
        let (_, selected) = handshake()
            .respond(&Control::Messages(peer).frame().unwrap())
            .unwrap();
        selected.unwrap().restrict_capabilities(&mut limited);
        for other in &session.ready().capabilities {
            assert_eq!(
                limited.ready().supports(other),
                other != cap,
                "ID {id}, {other}"
            );
        }
        // A shared first revision is sufficient even when a newer one exists.
        let mut legacy = session.clone();
        negotiate_revision(id, 1).restrict_capabilities(&mut legacy);
        assert_eq!(legacy.ready(), session.ready());
    }
    let mut minimal = v1::Ready::fixture();
    minimal.capabilities.clear();
    let mut bare = v1::Session::negotiate(&v1::Hello::default(), minimal).unwrap();
    negotiate_revision(19, 1).restrict_capabilities(&mut bare);
    assert!(bare.ready().capabilities.is_empty());
}

#[test]
fn unsupported_optional_messages_are_unavailable_in_both_directions() {
    let mut peer = Inventory::local();
    for r in peer.revisions.iter_mut().filter(|r| r.id == 13) {
        r.identity = "0".repeat(64);
    }
    let (_, negotiated) = handshake()
        .respond(&Control::Messages(peer).frame().unwrap())
        .unwrap();
    let negotiated = negotiated.unwrap();
    assert!(!negotiated.entries().any(|e| e.id == 13));
    let full = negotiate_revision(13, 1);
    let packet = crate::postcard::Packet::Render(crate::postcard::Render {
        call: crate::postcard::Call {
            exchange_id: 3,
            generation: 1,
            actor: None,
            restore: false,
            continued: false,
        },
        rows: 2,
        columns: 3,
    });
    let dir = crate::postcard::Direction::HostToRunner;
    assert!(negotiated.encode(dir, &packet).is_err());
    assert!(negotiated
        .decode(dir, &full.encode(dir, &packet).unwrap())
        .is_err());
}

#[test]
fn false_decline_wrong_grant_duplicate_forged_or_incomplete_selection_is_fatal() {
    let local = Inventory::local();
    assert!(handshake()
        .accept(&Control::Decline(local.clone()).frame().unwrap())
        .is_err());
    let chosen = select(&local, &local).unwrap().unwrap();
    for change in 0..9 {
        let mut runner = local.clone();
        let mut selected = chosen.clone();
        match change {
            0 => selected[0].1 += 1,
            1 => selected.push(selected[0]),
            2 => selected.retain(|&(id, _)| id != 30),
            3 => runner.revisions[0].identity = "b".repeat(64),
            4 => runner.exchange_id += 1,
            5 => runner.revisions.push(runner.revisions[0].clone()),
            6 => selected.push((60000, 1)),
            7 => runner.revisions[0].id = 0,
            _ => runner.revisions[0].identity = "z".repeat(64),
        }
        let frame = Control::Selection(Selection { runner, selected })
            .frame()
            .unwrap();
        assert!(handshake().accept(&frame).is_err(), "case {change}");
    }
}

#[test]
fn bounded_control_rejects_excess_revisions_trailing_input_and_wrong_message() {
    let mut peer = Inventory::local();
    for revision in 2..=(MESSAGE_REVISIONS - peer.revisions.len() + 2) as u16 {
        extra(&mut peer, 1, revision);
    }
    assert!(handshake()
        .respond(&Control::Messages(peer).frame().unwrap())
        .is_err());
    let mut offer = handshake().offer().unwrap();
    assert!(handshake().accept(&offer).is_err());
    offer.push(0);
    assert!(handshake().respond(&offer).is_err());
    let oversized = (MESSAGE_CONTROL as u32 + 1).to_be_bytes();
    assert!(handshake().respond(&oversized).is_err());
    assert!(handshake().accept(&oversized).is_err());
    assert!(handshake().respond(&[0, 0, 0, 1, b'{']).is_err());
}

#[test]
fn positional_records_cannot_trigger_a_decline() {
    let r = Inventory::local().revisions.remove(0);
    let positional = serde_json::json!([r.id, r.revision, r.required, r.identity]);
    let inventory = serde_json::json!({"exchange_id":1,"envelope":1,"revisions":[positional]});
    for invalid in [inventory, serde_json::json!([1, 1, [r]])] {
        let frame = FrameCodec::new(MESSAGE_CONTROL)
            .encode_json(&serde_json::json!({"PostcardDecline":invalid}))
            .unwrap();
        assert!(handshake().accept(&frame).is_err());
    }
}

#[test]
fn oversized_offer_never_reads_past_the_control_budget() {
    for tag in [r#"{"PostcardMessages""#, r#" {  "\u0050ostcardMessages""#] {
        let mut input = (v1::MAX_FRAME as u32).to_be_bytes().to_vec();
        input.extend(tag.as_bytes());
        input.resize(STARTUP_KEY_LIMIT + 1024, b' ');
        let mut input = input.as_slice();
        assert!(Startup::read(&mut input, Some(handshake())).is_err());
        assert!(input.len() >= 1024);
    }
    let offer = handshake().offer().unwrap();
    for offset in [0, 1] {
        // Pad before the object or between the opening brace and its key.
        let mut payload = offer[4..].to_vec();
        payload.splice(
            offset..offset,
            std::iter::repeat_n(b' ', STARTUP_KEY_LIMIT * 2),
        );
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend(&payload);
        let mut input = frame.as_slice();
        assert!(Startup::read(&mut input, Some(handshake())).is_err());
        assert!(payload.len() - input.len() <= STARTUP_KEY_LIMIT);
    }
}

#[test]
fn large_legacy_initialize_can_use_the_whole_tag_budget() {
    let mut messages: Vec<v1::HostMessage> =
        serde_json::from_str(include_str!("../v1/host.json")).unwrap();
    let v1::HostMessage::Initialize(init) = &mut messages[1] else {
        panic!()
    };
    init.runner = v1::Json::String("x".repeat(70_000));
    let mut body = serde_json::to_vec(&messages[1]).unwrap();
    let padding = STARTUP_KEY_LIMIT - br#"{"Initialize""#.len();
    body.splice(1..1, std::iter::repeat_n(b' ', padding));
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend(body);
    frame.push(42);
    let mut input = frame.as_slice();
    let Startup::Initialize(init) = Startup::read(&mut input, Some(handshake())).unwrap() else {
        panic!()
    };
    assert_eq!(v1::HostMessage::Initialize(init), messages[1]);
    assert_eq!(input, [42]);
}

#[test]
fn postcard_inventory_full_offer_is_bounded() -> Result<()> {
    let offer = handshake().offer()?;
    assert!(offer.len() > STARTUP_KEY_LIMIT + 4);
    assert!(Startup::read(&mut offer.as_slice(), None).is_err());
    let Startup::Response(response, runner) =
        Startup::read(&mut offer.as_slice(), Some(handshake()))?
    else {
        panic!()
    };
    assert!(response.len() <= MESSAGE_CONTROL + 4);
    assert_eq!(handshake().accept(&response)?.unwrap().0, runner.unwrap().0);
    let mut excess = Inventory::local();
    for revision in 2..=MESSAGE_REVISIONS as u16 {
        extra(&mut excess, 1, revision);
    }
    assert!(excess.validate().is_err());
    assert!(handshake()
        .respond(&((MESSAGE_CONTROL + 1) as u32).to_be_bytes())
        .is_err());
    Ok(())
}

#[test]
fn postcard_inventory_independent_selection_rejects_forgery_and_nested_drift() -> Result<()> {
    use crate::postcard::{identity, MESSAGES};
    let full = Inventory::local();
    let mut peer = full.clone();
    // Drift in the nested pane adapter only changes the enclosing revision.
    for (id, rev, from, to) in [
        (105, 2, "metadata:len+opaque-json-utf8", "metadata:base64"),
        (109, 1, "finite-f64-bits", "seconds"),
        (2012, 1, "height:var-u64", "height:var-u32"),
        // Only the interpretation changes. Keep the primitive tuple intact.
        (2000, 1, "lower:finite-f64-bits", "upper:finite-f64-bits"),
        (2001, 1, "upper:finite-f64-bits", "lower:finite-f64-bits"),
        (120, 1, "subsec-nanoseconds", "subsec-microseconds"),
        (2247, 1, "subsec-nanoseconds", "subsec-microseconds"),
    ] {
        let entry = MESSAGES
            .iter()
            .find(|e| (e.id, e.revision) == (id, rev))
            .unwrap();
        let layout = entry.layout.replace(from, to);
        assert_ne!(layout, entry.layout);
        let row = peer
            .revisions
            .iter_mut()
            .find(|r| (r.id, r.revision) == (id, rev))
            .unwrap();
        row.identity = identity(id, entry.name, entry.direction, rev, &layout);
    }
    let (frame, runner) = handshake().respond(&Control::Messages(peer.clone()).frame()?)?;
    let runner = runner.unwrap();
    assert!(runner.has(105, 1) && runner.has(305, 2) && runner.has(309, 1));
    assert!(runner.revision(109).is_none() && runner.revision(2012).is_none());
    assert!(runner.has(1012, 1) && runner.has(3012, 1));
    for id in [2000, 2001, 120, 2247] {
        assert!(runner.revision(id).is_none(), "{id}");
    }
    assert!(runner.has(320, 1) && runner.has(1000, 1) && runner.has(3001, 1));
    // Reverse host and runner. Selection must be symmetric.
    let choice = |selected| {
        Control::Selection(Selection {
            runner: peer.clone(),
            selected,
        })
        .frame()
    };
    assert_eq!(
        handshake().accept(&choice(runner.0.clone())?)?.unwrap().0,
        runner.0
    );
    assert!(handshake().accept(&frame).is_err());
    let mut forged = runner.0;
    forged.iter_mut().find(|(id, _)| *id == 305).unwrap().1 = 1;
    assert!(handshake().accept(&choice(forged)?).is_err());
    assert!(handshake()
        .accept(&Control::Decline(full).frame()?)
        .is_err());
    Ok(())
}
