use super::*;

#[test]
fn rollback_omits_a_false_unconfirmed_preparation_for_peers_without_the_field() {
    let legacy = serde_json::json!({"Rollback": {"operation": "op"}});
    let strict = ParticipantRequest::Rollback {
        operation: "op".into(),
        prepare_unconfirmed: false,
    };
    assert_eq!(serde_json::to_value(&strict).unwrap(), legacy);
    assert_eq!(
        serde_json::from_value::<ParticipantRequest>(legacy).unwrap(),
        strict
    );
    let unconfirmed = ParticipantRequest::Rollback {
        operation: "op".into(),
        prepare_unconfirmed: true,
    };
    let encoded = serde_json::to_value(&unconfirmed).unwrap();
    assert_eq!(encoded["Rollback"]["prepare_unconfirmed"], true);
    assert_eq!(
        serde_json::from_value::<ParticipantRequest>(encoded).unwrap(),
        unconfirmed
    );
}

#[test]
fn native_promotion_debug_redacts_the_attempt_and_receipt() {
    let attempt = uuid::Uuid::new_v4();
    let receipt = uuid::Uuid::new_v4();
    let ticket = NativePromotion {
        grant: NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: "op".into(),
            source_client: crate::data::ClientId::new(3),
            claim: NativeClaim {
                attempt,
                generation: 2,
                destination: crate::session_update::ServerIdentity {
                    server_pid: 9,
                    server_instance: "dest".into(),
                },
            },
        },
        measurement: 4,
        sequence: 1,
        receipt,
    };
    let text = format!("{ticket:?}");
    assert!(!text.contains(&attempt.to_string()), "{text}");
    assert!(!text.contains(&receipt.to_string()), "{text}");
    assert!(text.contains("generation: 2"), "{text}");
    let encoded = serde_json::to_string(&ticket).unwrap();
    assert_eq!(
        serde_json::from_str::<NativePromotion>(&encoded).unwrap(),
        ticket
    );
}
