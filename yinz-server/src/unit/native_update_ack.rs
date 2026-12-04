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
