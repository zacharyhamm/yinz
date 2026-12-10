use super::*;
use interprocess::os::unix::uds_local_socket::Stream as UdsStream;
use std::os::unix::net::UnixStream;
use yinz_types::{
    data::ClientId,
    internal_ids::{TabId, TerminalId},
    pane_id::PaneId,
    pane_size::Size,
    session_update::ServerIdentity,
    update_client::{NativeClaim, NativeProjectionRefusal},
};

const WAIT: Duration = Duration::from_secs(30);

fn grant() -> NativeGrant {
    NativeGrant {
        revision: NATIVE_RESUME_REVISION,
        operation: uuid::Uuid::new_v4().to_string(),
        source_client: ClientId::new(7),
        claim: NativeClaim {
            attempt: uuid::Uuid::new_v4(),
            generation: 2,
            destination: ServerIdentity {
                server_pid: 11,
                server_instance: "destination".into(),
            },
        },
    }
}

struct Server {
    rx: IpcReceiverWithContext<ClientToServerMsg>,
    tx: IpcSenderWithContext<ServerToClientMsg>,
}

impl Server {
    fn receive(&mut self) -> ClientToServerMsg {
        match self.rx.recv_client_msg() {
            IpcRecv::Msg(message, _) => message,
            _ => panic!("expected a client message"),
        }
    }

    fn send(&mut self, message: ServerToClientMsg) {
        self.tx.send_server_msg(message).unwrap();
    }

    fn control(&mut self) -> NativeControlKind {
        match self.receive() {
            ClientToServerMsg::NativeUpdateControl(control) => control.control,
            other => panic!("expected a native control, got {:?}", <&str>::from(&other)),
        }
    }
}

fn open(
    grant: &NativeGrant,
) -> (
    ProvisionalAttachment,
    IpcReceiverWithContext<ServerToClientMsg>,
    Server,
) {
    let (local, remote) = UnixStream::pair().unwrap();
    let assets = CliAssets {
        terminal_window_size: Size { cols: 90, rows: 30 },
        // Provisional fields are always replaced by the driver.
        native_promotion: None,
        ..Default::default()
    };
    let (driver, receiver) = ProvisionalAttachment::open(
        UdsStream::from(local).into(),
        grant.clone(),
        assets,
        Instant::now() + WAIT,
    )
    .unwrap();
    let rx = IpcReceiverWithContext::<ClientToServerMsg>::new(UdsStream::from(remote).into());
    let tx = rx.get_sender().unwrap();
    (driver, receiver, Server { rx, tx })
}

fn header(
    grant: &NativeGrant,
    measurement: NativeMeasurement,
    sequence: u64,
) -> NativeBaselineHeader {
    NativeBaselineHeader {
        grant: grant.clone(),
        measurement,
        sequence,
        receipt: uuid::Uuid::new_v4(),
        tab: TabId::new(3),
        pane: PaneId::Terminal(TerminalId::new(4)),
    }
}

fn next(
    driver: &mut ProvisionalAttachment,
    receiver: &mut IpcReceiverWithContext<ServerToClientMsg>,
) -> std::result::Result<Progress, Failure> {
    driver.observe(receiver.recv_server_msg_until(Instant::now() + WAIT))
}

#[test]
fn native_attach_drives_grant_measure_baseline_ack_and_ticket() {
    let grant = grant();
    let (mut driver, mut receiver, mut server) = open(&grant);
    let ClientToServerMsg::AttachClient {
        cli_assets,
        tab_number_to_focus,
        pane_to_focus,
    } = server.receive()
    else {
        panic!("the provisional opening must be AttachClient");
    };
    assert_eq!(cli_assets.native_update, Some(NATIVE_RESUME_REVISION));
    assert_eq!(cli_assets.native_resume, Some(grant.claim.clone()));
    assert_eq!(
        cli_assets.update_resume,
        Some((grant.operation.clone(), grant.source_client))
    );
    assert_eq!(cli_assets.native_promotion, None);
    assert_eq!(cli_assets.terminal_window_size, Size { cols: 90, rows: 30 });
    assert_eq!((tab_number_to_focus, pane_to_focus), (None, None));

    assert!(
        driver.measure(90, 30, None, None).is_err(),
        "measure before grant"
    );
    server.send(ServerToClientMsg::NativeUpdateGrant(grant.clone()));
    assert_eq!(next(&mut driver, &mut receiver), Ok(Progress::Granted));
    let first = driver
        .measure(90, 30, Some([900, 600]), Some([10, 20]))
        .unwrap()
        .unwrap();
    assert_eq!(first.revision, 1);
    assert_eq!(server.control(), NativeControlKind::Measure(first));
    assert_eq!(
        driver
            .measure(90, 30, Some([900, 600]), Some([10, 20]))
            .unwrap(),
        None
    );
    let second = driver
        .measure(91, 30, Some([910, 600]), Some([10, 20]))
        .unwrap()
        .unwrap();
    assert_eq!(second.revision, 2);
    assert_eq!(server.control(), NativeControlKind::Measure(second));

    // A baseline for a superseded measurement is ignored, not applied.
    server.send(ServerToClientMsg::NativeUpdateBaseline {
        header: header(&grant, first, 1),
        frame: vec![1],
    });
    assert_eq!(next(&mut driver, &mut receiver), Ok(Progress::Ignored));
    let current = header(&grant, second, 2);
    server.send(ServerToClientMsg::NativeUpdateBaseline {
        header: current.clone(),
        frame: vec![2],
    });
    assert_eq!(
        next(&mut driver, &mut receiver),
        Ok(Progress::Baseline {
            header: current.clone(),
            frame: vec![2]
        })
    );
    let ticket = driver.acknowledge(&current).unwrap();
    assert_eq!(
        server.control(),
        NativeControlKind::Ack {
            measurement: 2,
            sequence: 2,
            receipt: current.receipt,
        }
    );
    assert_eq!(ticket, NativePromotion::acknowledging(&current));
    assert!(
        driver.acknowledge(&current).is_err(),
        "single acknowledgement"
    );
    assert_eq!(
        driver.measure(120, 40, None, None).unwrap(),
        None,
        "no measurement after acknowledgement"
    );
    let promotion = driver
        .promotion_assets(CliAssets {
            native_update: Some(1),
            native_resume: Some(grant.claim.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(promotion.native_update, None);
    assert_eq!(promotion.native_resume, None);
    assert_eq!(promotion.native_promotion, Some(ticket));
    assert_eq!(
        promotion.native_participant,
        Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
        "a promoted successor answers Ready and is a later recovery target"
    );
    assert!(
        promotion.supports_source_update,
        "a promoted successor runs the published image and attests its source identity"
    );
    assert!(!promotion.supports_in_place_update);
    assert_eq!(
        promotion.update_resume,
        Some((grant.operation.clone(), grant.source_client))
    );
    driver.release();
    assert!(server.rx.recv_client_msg().is_eof());
}

#[test]
fn native_attach_refuses_a_different_grant_and_cancels() {
    let grant = grant();
    let (mut driver, mut receiver, mut server) = open(&grant);
    server.receive();
    let mut other = grant.clone();
    other.claim.generation += 1;
    server.send(ServerToClientMsg::NativeUpdateGrant(other));
    assert_eq!(
        next(&mut driver, &mut receiver),
        Err(Failure::Protocol("the grant differs from the claim"))
    );
    assert_eq!(server.control(), NativeControlKind::Cancel);
    assert!(server.rx.recv_client_msg().is_eof());
}

#[test]
fn native_attach_maps_refusal_exit_and_loss() {
    let grant = grant();
    let (mut driver, mut receiver, mut server) = open(&grant);
    server.receive();
    server.send(ServerToClientMsg::NativeUpdateGrant(grant.clone()));
    assert_eq!(next(&mut driver, &mut receiver), Ok(Progress::Granted));
    driver.measure(80, 24, None, None).unwrap();
    server.control();
    // A refusal for an unsent measurement carries no reason for this socket.
    server.send(ServerToClientMsg::NativeUpdateProjectionRefused(
        NativeProjectionRefusal {
            grant: grant.clone(),
            measurement: 9,
            reason: NativeProjectionRefusalReason::PaneTextUnavailable,
        },
    ));
    assert_eq!(next(&mut driver, &mut receiver), Ok(Progress::Ignored));
    server.send(ServerToClientMsg::NativeUpdateProjectionRefused(
        NativeProjectionRefusal {
            grant: grant.clone(),
            measurement: 1,
            reason: NativeProjectionRefusalReason::PaneTextUnavailable,
        },
    ));
    assert_eq!(
        next(&mut driver, &mut receiver),
        Err(Failure::Refused(
            NativeProjectionRefusalReason::PaneTextUnavailable
        ))
    );

    let (mut driver, mut receiver, mut server) = open(&grant);
    server.receive();
    server.send(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error(
            "native resume has no authorized destination attachment".into(),
        ),
    });
    assert_eq!(
        next(&mut driver, &mut receiver),
        Err(Failure::Exit(
            "native resume has no authorized destination attachment".into()
        ))
    );

    let (mut driver, mut receiver, server) = open(&grant);
    drop(server);
    assert_eq!(next(&mut driver, &mut receiver), Err(Failure::Lost));
}

#[test]
fn native_attach_first_baseline_expires_and_cancels() {
    let grant = grant();
    let (mut driver, mut receiver, mut server) = open(&grant);
    server.receive();
    let failure = driver
        .first_baseline(
            &mut receiver,
            Instant::now() + Duration::from_millis(50),
            || unreachable!("no grant arrived"),
        )
        .unwrap_err();
    assert_eq!(failure, Failure::Expired);
    assert_eq!(server.control(), NativeControlKind::Cancel);
}

#[test]
fn native_attach_drop_before_acknowledgement_cancels() {
    let grant = grant();
    let (driver, _receiver, mut server) = open(&grant);
    server.receive();
    drop(driver);
    assert_eq!(server.control(), NativeControlKind::Cancel);
    assert!(server.rx.recv_client_msg().is_eof());
}
