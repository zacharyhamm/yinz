use super::*;
use yinz_bus::native_update::Transport;
use yinz_types::internal_ids::{TabId, TerminalId};

#[test]
fn attachment_generation_native_update_provisional_ack_requires_full_write() {
    let os = yinz_server_os::get_server_os_input().unwrap();
    let (wake, _) = channels::bounded(1);
    let senders = ThreadSenders::default();
    let measurement = NativeMeasurement {
        revision: 1,
        cols: 80,
        rows: 24,
        window_pixels: None,
        cell_pixels: None,
    };
    for (early_ack, outcome) in [
        (true, WriteResult::Written),
        (false, WriteResult::Written),
        (true, WriteResult::Failed),
    ] {
        let owner = ClientId::for_attachment(1, AttachmentGeneration([42; 16]));
        let grant = NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: uuid::Uuid::new_v4().to_string(),
            source_client: ClientId::new(3),
            claim: update_client::NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation: 1,
                destination: identity(),
            },
        };
        let epoch = ReceiptEpoch::new();
        let tab = TabId::new(2);
        let pane = PaneId::Terminal(TerminalId::new(4));
        let receipt = Receipt {
            epoch: epoch.clone(),
            source_instance: "first-screen".into(),
            mapping: Arc::default(),
            source: grant.source_client,
            tab,
            pane,
        };
        let permit = WritePermit::new(
            epoch,
            owner,
            Instant::now() + ATTEMPT_LIFETIME,
            Some(grant.clone()),
            Transport::new(|| {}),
        )
        .unwrap();
        assert!(permit.measure(1));
        assert!(permit.enqueue((1, 1), || true));
        let nonce = uuid::Uuid::new_v4();
        let output = Completion::new(&wake);
        let mut connection = Connection {
            permit,
            measurement: Some(measurement),
            projection: None,
            writing: Some(Publication {
                slot: (1, 1),
                header: Some(NativeBaselineHeader {
                    grant,
                    measurement,
                    sequence: 1,
                    receipt: nonce,
                    tab,
                    pane,
                }),
                output: output.clone(),
                ack: false,
            }),
            written: None,
            acked: false,
            closing: false,
            sequence: 1,
            observe: Default::default(),
        };
        connection.ack(1, 1, uuid::Uuid::nil());
        assert!(!connection.writing.as_ref().unwrap().ack);
        if early_ack {
            connection.ack(1, 1, nonce);
            assert!(connection.writing.as_ref().unwrap().ack);
        }
        assert!(
            !connection.acked,
            "a pending ACK cannot authorize readiness"
        );
        output.finish(outcome);
        let retained = connection.maintain(&receipt, &senders, &os, &wake);
        assert_eq!(retained, outcome == WriteResult::Written);
        if retained && !early_ack {
            assert!(
                !connection.acked,
                "a complete write requires a matching ACK"
            );
            connection.ack(1, 2, nonce);
            assert!(!connection.acked);
            connection.ack(1, 1, nonce);
        }
        assert_eq!(connection.acked, retained);
    }
}

/// A ticket stands in for the ACK, so promotion never depends on whether the
/// provisional ACK reached the server loop before the ticketed opening.
#[test]
fn native_promotion_ticket_matches_only_the_current_baseline() {
    let (wake, _) = channels::bounded(1);
    let os = yinz_server_os::get_server_os_input().unwrap();
    let senders = ThreadSenders::default();
    let owner = ClientId::for_attachment(1, AttachmentGeneration([43; 16]));
    let grant = NativeGrant {
        revision: NATIVE_RESUME_REVISION,
        operation: uuid::Uuid::new_v4().to_string(),
        source_client: ClientId::new(3),
        claim: update_client::NativeClaim {
            attempt: uuid::Uuid::new_v4(),
            generation: 1,
            destination: identity(),
        },
    };
    let measurement = NativeMeasurement {
        revision: 2,
        cols: 80,
        rows: 24,
        window_pixels: None,
        cell_pixels: None,
    };
    let epoch = ReceiptEpoch::new();
    let header = NativeBaselineHeader {
        grant: grant.clone(),
        measurement,
        sequence: 1,
        receipt: uuid::Uuid::new_v4(),
        tab: TabId::new(2),
        pane: PaneId::Terminal(TerminalId::new(4)),
    };
    let receipt = Receipt {
        epoch: epoch.clone(),
        source_instance: "first-screen".into(),
        mapping: Arc::default(),
        source: grant.source_client,
        tab: header.tab,
        pane: header.pane,
    };
    let permit = WritePermit::new(
        epoch,
        owner,
        Instant::now() + ATTEMPT_LIFETIME,
        Some(grant.clone()),
        Transport::new(|| {}),
    )
    .unwrap();
    assert!(permit.measure(2));
    assert!(permit.enqueue((2, 1), || true));
    let output = Completion::new(&wake);
    let mut connection = Connection {
        permit,
        measurement: Some(measurement),
        projection: None,
        writing: Some(Publication {
            slot: (2, 1),
            header: Some(header.clone()),
            output: output.clone(),
            ack: false,
        }),
        written: None,
        acked: false,
        closing: false,
        sequence: 1,
        observe: Default::default(),
    };
    let ticket = NativePromotion::acknowledging(&header);
    // No ACK was handled and the write completion is still unobserved.
    connection.acknowledged_by(&ticket).unwrap();
    let mut wrong = ticket.clone();
    wrong.receipt = uuid::Uuid::new_v4();
    assert!(
        connection.acknowledged_by(&wrong).is_err(),
        "unsent baseline"
    );
    wrong = ticket.clone();
    wrong.sequence += 1;
    assert!(connection.acknowledged_by(&wrong).is_err());
    wrong = ticket.clone();
    wrong.grant.claim.generation += 1;
    assert!(connection.acknowledged_by(&wrong).is_err());
    output.finish(WriteResult::Written);
    assert!(connection.maintain(&receipt, &senders, &os, &wake));
    assert!(!connection.acked);
    connection.acknowledged_by(&ticket).unwrap();
    // A newer measurement makes the written baseline stale.
    connection.measurement = Some(NativeMeasurement {
        revision: 3,
        ..measurement
    });
    assert!(
        connection.acknowledged_by(&ticket).is_err(),
        "stale measurement"
    );
    connection.measurement = Some(measurement);
    connection.closing = true;
    assert!(
        connection.acknowledged_by(&ticket).is_err(),
        "closing socket"
    );
}

/// Decision order for a promoted successor at each validity point (#257): a removed client is
/// `Detached` whatever it had been authorized, a revoked epoch refuses the next step as
/// `Retired` from readiness observed (V1) and from consume authorized (V2), and a step whose
/// precondition never held stays `Stage`.
#[test]
fn native_transition_decisions_order_detachment_retirement_and_stage() {
    use NativeTransition::{Activate, Consume};
    use NativeTransitionRefusal as R;
    let (wake, _) = channels::bounded(1);
    let attachments = Attachments::new(wake);
    let grant = NativeGrant {
        revision: NATIVE_RESUME_REVISION,
        operation: uuid::Uuid::new_v4().to_string(),
        source_client: ClientId::new(3),
        claim: update_client::NativeClaim {
            attempt: uuid::Uuid::new_v4(),
            generation: 1,
            destination: identity(),
        },
    };
    let request = |transition| NativeTransitionRequest {
        grant: grant.clone(),
        transition,
    };
    // A promoted successor, its readiness at `stage` under a fresh epoch.
    let promoted = |stage: ReadinessStage| {
        let mut state = crate::SessionState::new();
        let client = state.new_client().unwrap();
        state.attach_interactive(client, false);
        let epoch = ReceiptEpoch::new();
        state.native_readiness.insert(
            client,
            NativeReadiness {
                grant: grant.clone(),
                epoch: epoch.clone(),
                stage: ReadinessStage::Promoted,
            },
        );
        if stage != ReadinessStage::Promoted {
            let readiness = state.native_readiness.get_mut(&client).unwrap();
            readiness.observe(&key(&grant));
            readiness.stage = stage;
        }
        (RwLock::new(state), client, epoch)
    };
    let decide = |state: &RwLock<crate::SessionState>, client, transition| {
        attachments.decide(client, &request(transition), state)
    };

    // Readiness is observed only for the successor's own original.
    let (state, client, _) = promoted(ReadinessStage::Promoted);
    assert_eq!(decide(&state, client, Consume), Err(R::Stage));
    state
        .write()
        .unwrap()
        .native_readiness
        .get_mut(&client)
        .unwrap()
        .observe(&(grant.operation.clone(), ClientId::new(4)));
    assert_eq!(decide(&state, client, Consume), Err(R::Stage));

    // Retirement between V1 and V2: the stale consume is refused, activate never had its
    // precondition.
    let (state, client, epoch) = promoted(ReadinessStage::Observed);
    epoch.revoke();
    assert_eq!(decide(&state, client, Consume), Err(R::Retired));
    assert_eq!(decide(&state, client, Activate), Err(R::Stage));
    assert_eq!(
        state.read().unwrap().native_readiness[&client].stage,
        ReadinessStage::Observed,
        "a refused decision records nothing"
    );

    // Retirement between V2 and V3: the stale activate and a consume replay are refused.
    let (state, client, epoch) = promoted(ReadinessStage::Observed);
    assert_eq!(decide(&state, client, Consume), Ok(()));
    epoch.revoke();
    assert_eq!(decide(&state, client, Activate), Err(R::Retired));
    assert_eq!(decide(&state, client, Consume), Err(R::Retired));
    assert_eq!(
        state.read().unwrap().native_readiness[&client].stage,
        ReadinessStage::ConsumeAuthorized
    );

    // Client removal after promotion, at V1 and after V2: detached, under a live epoch.
    for authorized in [false, true] {
        let (state, client, epoch) = promoted(ReadinessStage::Observed);
        if authorized {
            assert_eq!(decide(&state, client, Consume), Ok(()));
        }
        state.write().unwrap().remove_client(client);
        assert!(epoch.live());
        assert!(!state.read().unwrap().native_readiness.contains_key(&client));
        assert_eq!(decide(&state, client, Consume), Err(R::Detached));
        assert_eq!(decide(&state, client, Activate), Err(R::Detached));
    }
}
