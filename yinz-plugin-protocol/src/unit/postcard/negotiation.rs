use super::*;

fn handshake() -> Handshake {
    let mut ready = v1::Ready::fixture();
    assert!(Handshake::after_ready(&ready).is_none());
    ready.capabilities.push(CAPABILITY.into());
    assert!(!ready.supports(CAPABILITY));
    Handshake::after_ready(&ready).unwrap()
}

// Model a peer that supports only this revision of the message under test.
pub(in crate::postcard) fn negotiate_revision(id: u16, revision: u16) -> Negotiated {
    let host = handshake();
    let mut peer = host.host_offer().inventory().clone();
    peer.revisions
        .retain(|r| r.id != id || r.revision == revision);
    let offer = Control::Offer(peer).frame().unwrap();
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
    for id in [2, 3] {
        extra(&mut host, id, 2);
        extra(&mut runner, id, 2);
    }
    extra(&mut runner, 2, 3);
    extra(&mut host, 3, 4);
    extra(&mut host, 13, 6);
    runner
        .revisions
        .iter_mut()
        .find(|r| (r.id, r.revision) == (3, 2))
        .unwrap()
        .identity = "a".repeat(64);
    runner.revisions.retain(|r| r.id != 14);
    runner.revisions.reverse();
    let chosen = select(&host, &runner).unwrap().unwrap();
    assert!(chosen.contains(&(2, 2)));
    assert!(chosen.contains(&(3, 1)));
    assert!(chosen.contains(&(4, 1)));
    assert!(chosen.contains(&(13, 1)));
    assert!(!chosen.iter().any(|&(id, _)| id == 14));
    assert_eq!(chosen, select(&runner, &host).unwrap().unwrap());
}

#[test]
fn retired_peer_ids_are_unmatched_in_either_role() {
    let id = u16::MAX;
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

    let offer = Control::Offer(older.clone()).frame().unwrap();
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
    let offer = Control::Offer(older.clone()).frame().unwrap();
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
        let offer = Control::Offer(peer).frame().unwrap();
        assert!(handshake().respond(&offer).is_err());
    }
}

#[test]
fn missing_command_reply_or_completion_and_incompatible_envelope_decline() {
    for id in [2, 3, 4, 0] {
        let mut peer = Inventory::local();
        if id == 0 {
            peer.envelope += 1;
        } else {
            peer.revisions.retain(|r| r.id != id);
        }
        let offer = Control::Offer(peer.clone()).frame().unwrap();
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
        (20, "workers"),
    ] {
        let mut peer = Inventory::local();
        peer.revisions.retain(|r| r.id != id);
        let mut limited = session.clone();
        let (_, selected) = handshake()
            .respond(&Control::Offer(peer).frame().unwrap())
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
    negotiate_revision(20, 1).restrict_capabilities(&mut bare);
    assert!(bare.ready().capabilities.is_empty());
}

#[test]
fn unsupported_optional_messages_are_unavailable_in_both_directions() {
    let mut peer = Inventory::local();
    for r in peer.revisions.iter_mut().filter(|r| r.id == 13) {
        r.identity = "0".repeat(64);
    }
    let (_, negotiated) = handshake()
        .respond(&Control::Offer(peer).frame().unwrap())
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
            2 => selected.retain(|&(id, _)| id != 2),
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
    for revision in 2..=MAX_REVISIONS as u16 + 1 {
        extra(&mut peer, 1, revision);
    }
    assert!(handshake()
        .respond(&Control::Offer(peer).frame().unwrap())
        .is_err());
    let mut offer = handshake().offer().unwrap();
    assert!(handshake().accept(&offer).is_err());
    offer.push(0);
    assert!(handshake().respond(&offer).is_err());
    let oversized = (MAX_CONTROL as u32 + 1).to_be_bytes();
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
        let frame = CONTROL
            .encode_json(&serde_json::json!({"PostcardDecline":invalid}))
            .unwrap();
        assert!(handshake().accept(&frame).is_err());
    }
}

#[test]
fn oversized_offer_never_reads_past_the_control_budget() {
    for tag in [r#"{"PostcardOffer""#, r#" {  "\u0050ostcardOffer""#] {
        let mut input = (v1::MAX_FRAME as u32).to_be_bytes().to_vec();
        input.extend(tag.as_bytes());
        input.resize(MAX_CONTROL + 1024, b' ');
        let mut input = input.as_slice();
        assert!(Startup::read(&mut input, Some(handshake())).is_err());
        assert!(input.len() >= 1024);
    }
    let offer = handshake().offer().unwrap();
    for offset in [0, 1] {
        // Pad before the object or between the opening brace and its key.
        let mut payload = offer[4..].to_vec();
        payload.splice(offset..offset, std::iter::repeat_n(b' ', MAX_CONTROL * 2));
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend(&payload);
        let mut input = frame.as_slice();
        assert!(Startup::read(&mut input, Some(handshake())).is_err());
        assert!(payload.len() - input.len() <= MAX_CONTROL);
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
    let padding = MAX_CONTROL - br#"{"Initialize""#.len();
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
fn postcard_inventory_nested_changes_invalidate_only_enclosing_revisions() {
    // Even if the two updated implementations agree, a shipped peer must
    // refuse an in-place change to a nested tag or field name.
    let published = Inventory::local();
    let mut changed = published.clone();
    for (row, entry) in changed.revisions.iter_mut().zip(REGISTRY.iter()) {
        let layout = entry.layout.replace(
            "SkipConfirm:@ActionV1(max=8)",
            "SkipConfirm:@ActionV1(max=9)",
        );
        row.identity = crate::postcard::identity(
            entry.id,
            entry.name,
            entry.direction,
            entry.revision,
            &layout,
        );
    }
    let expected = select(&published, &published)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|(id, revision)| match id {
            2 => (id, 2),
            6 | 20 => (id, 4),
            _ => (id, revision),
        })
        .collect::<Vec<_>>();
    for (a, b) in [(&published, &changed), (&changed, &published)] {
        assert_eq!(select(a, b).unwrap().unwrap(), expected);
    }

    // A field rename is positional but still changes the contract. With no
    // other Update in common, even identical payload bytes cannot authorize it.
    let mut renamed = published.clone();
    renamed.revisions.retain(|r| r.id != 6 || r.revision == 3);
    let row = renamed.revisions.iter_mut().find(|r| r.id == 6).unwrap();
    let entry = REGISTRY
        .iter()
        .find(|e| e.id == 6 && e.revision == 3)
        .unwrap();
    let layout = entry
        .layout
        .replace("name:len+utf8,metadata:", "title:len+utf8,metadata:");
    assert_ne!(layout, entry.layout);
    row.identity = crate::postcard::identity(
        entry.id,
        entry.name,
        entry.direction,
        entry.revision,
        &layout,
    );
    assert!(select(&published, &renamed).unwrap().is_none());
    assert!(select(&renamed, &published).unwrap().is_none());
}

fn current() -> Handshake {
    let mut ready = v1::Ready::fixture();
    ready
        .capabilities
        .extend([CAPABILITY, MESSAGE_CAPABILITY].map(String::from));
    Handshake::after_ready(&ready).unwrap()
}

#[test]
fn postcard_inventory_full_offer_is_bounded_and_legacy_controls_stay_small() -> Result<()> {
    let legacy = handshake().offer()?;
    let (reply, selection) = current().respond(&legacy)?;
    assert!(selection.unwrap().has(6, 7));
    assert!(reply.len() <= MAX_CONTROL + 4);
    assert!(handshake().accept(&reply)?.unwrap().has(2, 5));
    let offer = current().offer()?;
    assert!(offer.len() > MAX_CONTROL + 4);
    assert!(handshake().respond(&offer).is_err());
    let Startup::Response(response, runner) =
        Startup::read(&mut offer.as_slice(), Some(current()))?
    else {
        panic!()
    };
    assert!(response.len() <= MESSAGE_CONTROL + 4);
    assert_eq!(current().accept(&response)?.unwrap().0, runner.unwrap().0);
    assert!(handshake().accept(&response).is_err());
    let mut excess = Inventory::messages();
    for revision in 2..=MESSAGE_REVISIONS as u16 {
        extra(&mut excess, 1, revision);
    }
    assert!(excess.validate().is_err());
    assert!(current()
        .respond(&((MESSAGE_CONTROL + 1) as u32).to_be_bytes())
        .is_err());
    Ok(())
}

#[test]
fn postcard_inventory_independent_selection_rejects_forgery_and_nested_drift() -> Result<()> {
    use crate::postcard::{identity, MESSAGES};
    let full = Inventory::messages();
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
    let (frame, runner) = current().respond(&Control::Messages(peer.clone()).frame()?)?;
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
        current().accept(&choice(runner.0.clone())?)?.unwrap().0,
        runner.0
    );
    assert!(current().accept(&frame).is_err());
    let mut forged = runner.0;
    forged.iter_mut().find(|(id, _)| *id == 305).unwrap().1 = 1;
    assert!(current().accept(&choice(forged)?).is_err());
    assert!(current().accept(&Control::Decline(full).frame()?).is_err());
    Ok(())
}
