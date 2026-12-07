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

fn grant(attempt: u128, generation: u32, pid: u32, instance: &str) -> NativeClaim {
    NativeClaim {
        attempt: uuid::Uuid::from_u128(attempt),
        generation,
        destination: crate::session_update::ServerIdentity {
            server_pid: pid,
            server_instance: instance.into(),
        },
    }
}

#[test]
fn native_input_grant_fingerprint_is_stable_and_covers_every_field() {
    let base = grant(7, 3, 40, "instance-a");
    let fingerprint = base.fingerprint();
    assert_eq!(fingerprint, grant(7, 3, 40, "instance-a").fingerprint());
    assert_eq!(fingerprint.len(), 64);
    assert!(fingerprint
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    for changed in [
        grant(8, 3, 40, "instance-a"),
        grant(7, 4, 40, "instance-a"),
        grant(7, 3, 41, "instance-a"),
        grant(7, 3, 40, "instance-b"),
    ] {
        assert_ne!(changed.fingerprint(), fingerprint, "{changed:?}");
    }
    // The length prefix keeps the pid/instance boundary unambiguous.
    assert_ne!(
        grant(7, 3, 40, "").fingerprint(),
        grant(7, 3, 0, "").fingerprint()
    );
}

#[test]
fn native_input_grant_fingerprint_never_reveals_the_attempt_in_debug() {
    let claim = grant(0xfeed_beef, 3, 40, "instance-a");
    let debug = format!("{claim:?}");
    assert!(!debug.contains(&claim.attempt.to_string()));
    assert!(!debug.contains(&claim.attempt.simple().to_string()));
    assert!(!debug.contains(&claim.fingerprint()));
}
