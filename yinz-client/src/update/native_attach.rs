//! Window-free client side of a provisional native attachment (#332), used by a
//! reopened graphical window (#256). It never reads stdin, termios or client OS input:
//! the reopened process runs in a new session without a controlling terminal.
//!
//! The exchange is: send only `AttachClient` with the claim; verify the exact grant;
//! measure; accept a baseline only for the latest measurement; acknowledge it; then
//! present the acknowledgement as a [`NativePromotion`] ticket on a second, ordinary
//! attachment. Nothing here sends `FirstClientConnected`.
use interprocess::local_socket::Stream;
use std::time::{Duration, Instant};
use yinz_ipc::ipc::{
    ClientToServerMsg, ExitReason, IpcReceiverWithContext, IpcRecv, IpcSenderWithContext,
    ServerToClientMsg,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    input::cli_assets::CliAssets,
    update_client::{
        NativeBaselineHeader, NativeControl, NativeControlKind, NativeGrant, NativeMeasurement,
        NativeProjectionRefusalReason, NativePromotion, NATIVE_RESUME_REVISION,
    },
};

/// A provisional message that advances the attachment.
#[derive(Debug, PartialEq, Eq)]
pub enum Progress {
    /// The destination admitted the exact grant; measure next.
    Granted,
    /// A fresh baseline for the latest measurement. Reset the decoder before applying it.
    Baseline {
        header: NativeBaselineHeader,
        frame: Vec<u8>,
    },
    /// Nothing to act on: a stale baseline, an idle read or unrelated traffic.
    Ignored,
}

/// Why a provisional attachment ended. Only a complete reply for the exact grant and a
/// measurement sent on this socket carries a reason; EOF or a partial reply carries none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Refused(NativeProjectionRefusalReason),
    Exit(String),
    Lost,
    Expired,
    Protocol(&'static str),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "the session refused the native baseline: {reason}"),
            Self::Exit(text) => write!(f, "the session refused the native reopening: {text}"),
            Self::Lost => f.write_str("the session closed the native reopening before it finished"),
            Self::Expired => f.write_str("the session did not answer the native reopening in time"),
            Self::Protocol(what) => write!(f, "invalid native reopening reply: {what}"),
        }
    }
}

impl std::error::Error for Failure {}

pub struct ProvisionalAttachment {
    sender: IpcSenderWithContext<ClientToServerMsg>,
    grant: NativeGrant,
    granted: bool,
    revision: u64,
    measured: Option<NativeMeasurement>,
    acknowledged: Option<NativePromotion>,
    closed: bool,
}

/// How long a control write may block before the attachment counts as lost.
const CONTROL_WRITE: Duration = Duration::from_secs(2);

impl ProvisionalAttachment {
    /// Send the provisional opening. `assets` are the window's ordinary assets, including
    /// its measured `terminal_window_size`; native and resume fields are replaced here.
    pub fn open(
        stream: Stream,
        grant: NativeGrant,
        assets: CliAssets,
        deadline: Instant,
    ) -> Result<(Self, IpcReceiverWithContext<ServerToClientMsg>)> {
        anyhow::ensure!(
            grant.revision == NATIVE_RESUME_REVISION,
            "unsupported native resume revision"
        );
        let mut sender = IpcSenderWithContext::new(stream);
        let receiver = sender
            .get_receiver()
            .context("clone provisional attachment receiver")?;
        let cli_assets = CliAssets {
            native_update: Some(grant.revision),
            native_resume: Some(grant.claim.clone()),
            update_resume: Some((grant.operation.clone(), grant.source_client)),
            native_promotion: None,
            ..assets
        };
        sender
            .send_client_msg_until(
                ClientToServerMsg::AttachClient {
                    cli_assets,
                    tab_number_to_focus: None,
                    pane_to_focus: None,
                },
                deadline,
            )
            .context("open provisional native attachment")?;
        Ok((
            Self {
                sender,
                grant,
                granted: false,
                revision: 0,
                measured: None,
                acknowledged: None,
                closed: false,
            },
            receiver,
        ))
    }

    pub fn grant(&self) -> &NativeGrant {
        &self.grant
    }

    pub fn granted(&self) -> bool {
        self.granted
    }

    pub fn measured(&self) -> Option<NativeMeasurement> {
        self.measured
    }

    pub fn acknowledged(&self) -> bool {
        self.acknowledged.is_some()
    }

    /// Classify one read from the provisional socket.
    pub fn observe(
        &mut self,
        received: IpcRecv<ServerToClientMsg>,
    ) -> std::result::Result<Progress, Failure> {
        match received {
            IpcRecv::Msg(message, _) => self.observe_message(message),
            IpcRecv::Idle => Ok(Progress::Ignored),
            IpcRecv::Eof | IpcRecv::Malformed => Err(Failure::Lost),
        }
    }

    /// Classify one complete message, as read by a separate reader thread.
    pub fn observe_message(
        &mut self,
        message: ServerToClientMsg,
    ) -> std::result::Result<Progress, Failure> {
        match message {
            ServerToClientMsg::NativeUpdateGrant(grant) => {
                if self.granted {
                    return Err(self.fail(Failure::Protocol("duplicate grant")));
                }
                if grant != self.grant {
                    return Err(self.fail(Failure::Protocol("the grant differs from the claim")));
                }
                self.granted = true;
                Ok(Progress::Granted)
            },
            ServerToClientMsg::NativeUpdateBaseline { header, frame } => {
                if !self.granted || header.grant != self.grant {
                    return Err(self.fail(Failure::Protocol("baseline for another grant")));
                }
                if self.acknowledged.is_some() || Some(header.measurement) != self.measured {
                    return Ok(Progress::Ignored);
                }
                Ok(Progress::Baseline { header, frame })
            },
            ServerToClientMsg::NativeUpdateProjectionRefused(refusal)
                if self.granted
                    && refusal.grant == self.grant
                    && (1..=self.revision).contains(&refusal.measurement) =>
            {
                self.closed = true;
                Err(Failure::Refused(refusal.reason))
            },
            ServerToClientMsg::Exit { exit_reason } => {
                self.closed = true;
                Err(Failure::Exit(match exit_reason {
                    ExitReason::Error(text) => text,
                    other => other.to_string(),
                }))
            },
            _ => Ok(Progress::Ignored),
        }
    }

    /// Send a measurement with a strictly newer revision. Unchanged geometry sends nothing.
    /// No measurement follows an acknowledgement: it would invalidate the ticket.
    pub fn measure(
        &mut self,
        cols: u32,
        rows: u32,
        window_pixels: Option<[u32; 2]>,
        cell_pixels: Option<[u32; 2]>,
    ) -> Result<Option<NativeMeasurement>> {
        anyhow::ensure!(
            self.granted && !self.closed,
            "measure before the destination granted the claim"
        );
        if self.acknowledged.is_some() {
            return Ok(None);
        }
        if self.measured.is_some_and(|current| {
            (
                current.cols,
                current.rows,
                current.window_pixels,
                current.cell_pixels,
            ) == (cols, rows, window_pixels, cell_pixels)
        }) {
            return Ok(None);
        }
        let measurement = NativeMeasurement {
            revision: self
                .revision
                .checked_add(1)
                .context("native measurement revision exhausted")?,
            cols,
            rows,
            window_pixels,
            cell_pixels,
        };
        anyhow::ensure!(
            measurement.is_valid(),
            "the restored window has no valid native measurement"
        );
        self.control(NativeControlKind::Measure(measurement))?;
        self.revision = measurement.revision;
        self.measured = Some(measurement);
        Ok(Some(measurement))
    }

    /// Acknowledge the applied baseline and return the promotion ticket for it.
    pub fn acknowledge(&mut self, header: &NativeBaselineHeader) -> Result<NativePromotion> {
        anyhow::ensure!(
            self.acknowledged.is_none()
                && header.grant == self.grant
                && Some(header.measurement) == self.measured,
            "acknowledged baseline is not the latest one"
        );
        self.control(NativeControlKind::Ack {
            measurement: header.measurement.revision,
            sequence: header.sequence,
            receipt: header.receipt,
        })?;
        let ticket = NativePromotion::acknowledging(header);
        self.acknowledged = Some(ticket.clone());
        Ok(ticket)
    }

    /// The ordinary opening that promotes this attachment. It carries no claim or revision,
    /// so the destination's router can never classify it as provisional.
    pub fn promotion_assets(&self, assets: CliAssets) -> Result<CliAssets> {
        let ticket = self
            .acknowledged
            .clone()
            .context("promotion requires an acknowledged baseline")?;
        Ok(CliAssets {
            native_update: None,
            native_resume: None,
            update_resume: Some((self.grant.operation.clone(), self.grant.source_client)),
            native_promotion: Some(ticket),
            // A promoted successor answers Ready and is a later recovery target (#257). It runs
            // the published image, which attests its source identity at readiness (#259).
            native_participant: Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
            supports_source_update: true,
            ..assets
        })
    }

    /// Withdraw the claim and close the socket. Idempotent and best effort.
    pub fn cancel(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        let _ = self.sender.send_client_msg_until(
            ClientToServerMsg::NativeUpdateControl(NativeControl {
                grant: self.grant.clone(),
                control: NativeControlKind::Cancel,
            }),
            Instant::now() + Duration::from_millis(100),
        );
        let _ = self.sender.shutdown();
    }

    /// Release the socket after promotion. The destination already retired the attempt.
    pub fn release(mut self) {
        self.closed = true;
        let _ = self.sender.shutdown();
    }

    fn fail(&mut self, failure: Failure) -> Failure {
        self.cancel();
        failure
    }

    fn control(&mut self, control: NativeControlKind) -> Result<()> {
        self.sender
            .send_client_msg_until(
                ClientToServerMsg::NativeUpdateControl(NativeControl {
                    grant: self.grant.clone(),
                    control,
                }),
                Instant::now() + CONTROL_WRITE,
            )
            .context("send provisional native control")
    }

    /// Drive the exchange to the first baseline on the calling thread. `measure` gives the
    /// grid and pixel extents to report once the grant arrives.
    pub fn first_baseline(
        &mut self,
        receiver: &mut IpcReceiverWithContext<ServerToClientMsg>,
        deadline: Instant,
        mut measure: impl FnMut() -> (u32, u32, Option<[u32; 2]>, Option<[u32; 2]>),
    ) -> std::result::Result<(NativeBaselineHeader, Vec<u8>), Failure> {
        loop {
            if Instant::now() >= deadline {
                self.cancel();
                return Err(Failure::Expired);
            }
            match self.observe(receiver.recv_server_msg_until(deadline))? {
                Progress::Granted => {
                    let (cols, rows, window, cell) = measure();
                    if self.measure(cols, rows, window, cell).is_err() {
                        return Err(self.fail(Failure::Protocol("invalid local measurement")));
                    }
                },
                Progress::Baseline { header, frame } => return Ok((header, frame)),
                Progress::Ignored => {},
            }
        }
    }
}

impl Drop for ProvisionalAttachment {
    fn drop(&mut self) {
        if self.acknowledged.is_none() {
            self.cancel();
        }
    }
}

#[cfg(test)]
#[path = "../unit/native_attach.rs"]
mod tests;
