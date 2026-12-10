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

fn native_grant() -> NativeGrant {
    NativeGrant {
        revision: NATIVE_RESUME_REVISION,
        operation: "op".into(),
        source_client: crate::data::ClientId::new(3),
        claim: grant(7, 2, 9, "dest"),
    }
}

#[test]
fn ansi_restart_omits_the_native_phase_for_peers_without_it() {
    let restart = ClientRequest::Restart {
        operation: "op".into(),
        source_client: crate::data::ClientId::new(3),
        executable: "/bin/yinz".into(),
        target: Default::default(),
        native: None,
    };
    let encoded = serde_json::to_value(&restart).unwrap();
    assert!(encoded["Restart"].get("native").is_none(), "{encoded}");
    let mut legacy = encoded.clone();
    legacy["Restart"].as_object_mut().unwrap().remove("native");
    assert_eq!(
        serde_json::from_value::<ClientRequest>(legacy).unwrap(),
        restart
    );
    let native = ClientRequest::Restart {
        operation: "op".into(),
        source_client: crate::data::ClientId::new(3),
        executable: "/bin/yinz".into(),
        target: Default::default(),
        native: Some(NativeRestart {
            record: Some("/tmp/.yr-x/.yinz-client-resume-native".into()),
        }),
    };
    let encoded = serde_json::to_value(&native).unwrap();
    assert_eq!(
        encoded["Restart"]["native"]["record"],
        "/tmp/.yr-x/.yinz-client-resume-native"
    );
    assert_eq!(
        serde_json::from_value::<ClientRequest>(encoded).unwrap(),
        native
    );
    let fresh = serde_json::json!({"Restart": {"operation": "op", "source_client": 3,
        "executable": "/bin/yinz", "target": serde_json::to_value(SessionConnection::default()).unwrap(),
        "native": {}}});
    assert!(matches!(
        serde_json::from_value::<ClientRequest>(fresh).unwrap(),
        ClientRequest::Restart {
            native: Some(NativeRestart { record: None }),
            ..
        }
    ));
}

#[test]
fn native_launch_and_prepared_round_trip() {
    let launch = ClientRequest::NativeLaunch {
        operation: "op".into(),
        source_client: crate::data::ClientId::new(3),
        grant: native_grant(),
    };
    let encoded = serde_json::to_string(&launch).unwrap();
    assert_eq!(
        serde_json::from_str::<ClientRequest>(&encoded).unwrap(),
        launch
    );
    let prepared = ClientReply::NativePrepared {
        record: "/tmp/record".into(),
    };
    let encoded = serde_json::to_string(&prepared).unwrap();
    assert_eq!(
        serde_json::from_str::<ClientReply>(&encoded).unwrap(),
        prepared
    );
}

#[test]
fn native_transition_refusals_have_stable_tokens() {
    let all = [
        (NativeTransitionRefusal::Retired, "retired"),
        (NativeTransitionRefusal::Detached, "detached"),
        (NativeTransitionRefusal::Superseded, "superseded"),
        (NativeTransitionRefusal::Stage, "stage"),
        (NativeTransitionRefusal::Mismatch, "mismatch"),
    ];
    for (refusal, token) in all {
        assert_eq!(refusal.token(), token);
        assert_eq!(serde_json::to_value(refusal).unwrap(), token);
        assert!(refusal.to_string().contains(token));
    }
    for transition in [NativeTransition::Consume, NativeTransition::Activate] {
        let decision = NativeTransitionDecision {
            transition,
            result: Err(NativeTransitionRefusal::Retired),
        };
        let encoded = serde_json::to_string(&decision).unwrap();
        assert_eq!(
            serde_json::from_str::<NativeTransitionDecision>(&encoded).unwrap(),
            decision
        );
    }
    let request = NativeTransitionRequest {
        grant: native_grant(),
        transition: NativeTransition::Consume,
    };
    let text = format!("{request:?}");
    assert!(
        !text.contains(&uuid::Uuid::from_u128(7).to_string()),
        "{text}"
    );
    let encoded = serde_json::to_string(&request).unwrap();
    assert_eq!(
        serde_json::from_str::<NativeTransitionRequest>(&encoded).unwrap(),
        request
    );
}

#[test]
fn native_participant_and_client_flags_default_for_older_peers() {
    let assets = crate::input::cli_assets::CliAssets::default();
    let encoded = serde_json::to_value(&assets).unwrap();
    assert!(encoded.get("native_participant").is_none(), "{encoded}");
    let participant = crate::input::cli_assets::CliAssets {
        native_participant: Some(NATIVE_PARTICIPANT_REVISION),
        ..Default::default()
    };
    let encoded = serde_json::to_value(&participant).unwrap();
    assert_eq!(encoded["native_participant"], NATIVE_PARTICIPANT_REVISION);
    let client = serde_json::json!({"id": 4, "supports_update": true, "resumed": null,
        "configuration": "", "mode": "Normal"});
    let client: crate::session_update::Client = serde_json::from_value(client).unwrap();
    assert!(!client.native_update);
}
