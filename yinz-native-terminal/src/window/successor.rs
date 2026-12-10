//! A successor admitted from #361's bound record (#257), once its promoted attachment's first
//! frame is applied.
//!
//! The successor consumes its record only after the destination authorizes `Consume`, and
//! activates its provisional lease claim only after it authorizes `Activate`. Each decision
//! is taken under the session's live receipt epoch, so a retired, detached or superseded
//! successor is refused instead. A refusal, a missing decision or a stale attempt relinquishes
//! everything held: the record stays for a newer attempt, the lease returns to released, and
//! the window keeps working as an ordinary participant attachment. Once consumed and (when
//! leased) activated, the record is retired and the lease closed.
use super::reopen::{LeaseAdmission, Reopen};
use super::*;
use yinz_client::update::resume::{Admitted, BoundRecord, NativeInput};
use yinz_types::data::ClientId;
use yinz_types::update_client::{
    ClientReply, NativeGrant, NativeTransition, NativeTransitionDecision, NativeTransitionRefusal,
    NativeTransitionRequest,
};

/// How long a successor waits for each decision before it treats silence as a refusal.
const DECISION_LIMIT: Duration = Duration::from_secs(5);
/// How often a holder checks that its attempt is still current.
const AUTHORITY_POLL: Duration = Duration::from_millis(250);

pub(super) struct Successor {
    operation: uuid::Uuid,
    original: ClientId,
    grant: NativeGrant,
    holder: Holder,
    lease: LeaseAdmission,
    stage: Stage,
    next_check: Instant,
}

enum Holder {
    Input(NativeInput),
    Admitted(Admitted),
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    /// Waiting for the decision on this transition.
    Deciding {
        transition: NativeTransition,
        deadline: Instant,
    },
    /// Retired, or relinquished after a refusal.
    Settled { retired: bool },
}

impl Successor {
    #[cfg(test)]
    pub(super) fn stage(&self) -> Stage {
        self.stage
    }

    fn release(&mut self) {
        match std::mem::replace(&mut self.holder, Holder::Released) {
            Holder::Input(input) => {
                input.relinquish();
            },
            Holder::Admitted(admitted) => {
                admitted.relinquish();
            },
            Holder::Released => {},
        }
        // Dropping a provisional claim returns the lease to released, for a claimant within
        // grace.
        #[cfg(target_os = "linux")]
        {
            self.lease.provisional = None;
        }
    }

    fn authority_current(&self) -> Result<bool> {
        match &self.holder {
            Holder::Input(input) => input.authority_current(),
            Holder::Admitted(admitted) => admitted.authority_current(),
            Holder::Released => Ok(false),
        }
    }

    fn leased(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.lease.provisional.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }
}

/// What each refusal leaves for recovery.
fn recovery(reason: NativeTransitionRefusal) -> &'static str {
    match reason {
        NativeTransitionRefusal::Superseded | NativeTransitionRefusal::Detached => {
            "the session is live, so a newer grant and attempt follow through \
             `yinz update --resume-client`"
        },
        NativeTransitionRefusal::Retired => {
            "no newer grant can follow for this operation; the window stays attached and the \
             record and lease remain for a newer attempt from another destination"
        },
        NativeTransitionRefusal::Stage | NativeTransitionRefusal::Mismatch => {
            "the record stays for a newer attempt"
        },
    }
}

impl App {
    /// Start deciding after the promoted attachment's first frame: ask to consume.
    pub(super) fn start_successor(
        &mut self,
        input: NativeInput,
        grant: NativeGrant,
        lease: LeaseAdmission,
    ) {
        let binding = input.binding();
        let now = Instant::now();
        self.successor = Some(Successor {
            operation: binding.operation,
            original: binding.source_client,
            grant,
            holder: Holder::Input(input),
            lease,
            stage: Stage::Deciding {
                transition: NativeTransition::Consume,
                deadline: now + DECISION_LIMIT,
            },
            next_check: now + AUTHORITY_POLL,
        });
        self.request_transition(NativeTransition::Consume);
    }

    fn request_transition(&mut self, transition: NativeTransition) {
        let Some(successor) = &self.successor else {
            return;
        };
        let message = ClientToServerMsg::NativeTransition(NativeTransitionRequest {
            grant: successor.grant.clone(),
            transition,
        });
        let sent = self
            .sender
            .as_ref()
            .context("missing active sender")
            .and_then(|sender| {
                sender
                    .0
                    .lock()
                    .map_err(|_| anyhow!("native IPC sender lock poisoned"))?
                    .send_client_msg_until(message, Instant::now() + Duration::from_millis(250))
                    .map_err(session::mark_send_failure)
                    .context("send native transition request")
            });
        if let Err(error) = sent {
            self.successor_stopped(&format!("{error:#}"));
        }
    }

    /// Act on the destination's decision for the transition this successor waits on.
    pub(super) fn successor_decision(&mut self, decision: NativeTransitionDecision) {
        let Some(successor) = &self.successor else {
            log::info!("ignoring a native transition decision without a successor");
            return;
        };
        let Stage::Deciding { transition, .. } = successor.stage else {
            log::info!("ignoring a native transition decision after the successor settled");
            return;
        };
        if decision.transition != transition {
            log::warn!(
                "ignoring a {:?} decision while waiting for {transition:?}",
                decision.transition
            );
            return;
        }
        if let Err(reason) = decision.result {
            self.successor_refused(reason);
            return;
        }
        let result = match transition {
            NativeTransition::Consume => self.consume_authorized(),
            NativeTransition::Activate => self.activate_authorized(),
        };
        if let Err(error) = result {
            self.successor_stopped(&format!("{error:#}"));
        }
    }

    fn consume_authorized(&mut self) -> Result<()> {
        let successor = self.successor.as_mut().context("no native successor")?;
        anyhow::ensure!(
            successor.authority_current()?,
            "a newer attempt superseded this successor before it consumed"
        );
        let Holder::Input(input) = std::mem::replace(&mut successor.holder, Holder::Released)
        else {
            bail!("the native successor holds no input to consume");
        };
        successor.holder = Holder::Admitted(input.consume()?);
        if successor.leased() {
            successor.stage = Stage::Deciding {
                transition: NativeTransition::Activate,
                deadline: Instant::now() + DECISION_LIMIT,
            };
            self.request_transition(NativeTransition::Activate);
            return Ok(());
        }
        self.retire_successor();
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn activate_authorized(&mut self) -> Result<()> {
        let successor = self.successor.as_mut().context("no native successor")?;
        anyhow::ensure!(
            successor.authority_current()?,
            "a newer attempt superseded this successor before it activated"
        );
        let provisional = successor
            .lease
            .provisional
            .take()
            .context("the native successor holds no lease claim")?;
        let mut clipboard = self
            .clipboard
            .lock()
            .map_err(|_| anyhow!("clipboard lock poisoned"))?;
        let desktop = clipboard
            .desktop_identity()
            .context("the window has no desktop identity")?;
        // The publisher rechecks the attempt in the same turn and refuses a stale one.
        let handle = provisional.activate(desktop.context.clone())?;
        clipboard.adopt(handle, desktop.context);
        drop(clipboard);
        self.retire_successor();
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn activate_authorized(&mut self) -> Result<()> {
        bail!("only Linux successors hold a clipboard lease")
    }

    /// Remove the consumed record's backup, marker, attempt and directory, then end the
    /// adopted lease so ordinary Idle and Shutdown resume.
    fn retire_successor(&mut self) {
        let Some(successor) = self.successor.as_mut() else {
            return;
        };
        if let Holder::Admitted(admitted) =
            std::mem::replace(&mut successor.holder, Holder::Released)
        {
            let outcome = admitted.retire();
            if outcome.complete() {
                log::info!("retired the native resume record");
            } else {
                log::warn!("kept part of the retired native resume record: {outcome:?}");
            }
        }
        successor.stage = Stage::Settled { retired: true };
        #[cfg(target_os = "linux")]
        if let Ok(clipboard) = self.clipboard.lock()
            && let Some(control) = clipboard.lease_control()
        {
            control
                .and_then(|control| control.close_recovery(Instant::now() + DECISION_LIMIT))
                .context("close the adopted clipboard publisher lease")
                .non_fatal();
        }
    }

    fn successor_refused(&mut self, reason: NativeTransitionRefusal) {
        log::warn!(
            "the destination refused the native successor ({}): {}",
            reason.token(),
            recovery(reason)
        );
        self.settle_unretired();
    }

    fn successor_stopped(&mut self, why: &str) {
        log::warn!(
            "the native successor stopped deciding: {why}; the record stays for a newer attempt"
        );
        self.settle_unretired();
    }

    fn settle_unretired(&mut self) {
        if let Some(successor) = self.successor.as_mut() {
            successor.release();
            successor.stage = Stage::Settled { retired: false };
        }
        #[cfg(target_os = "linux")]
        if let Ok(mut clipboard) = self.clipboard.lock() {
            clipboard.abandon_adoption();
        }
    }

    /// Treat a missing decision as a refusal, and relinquish once a newer attempt exists.
    pub(super) fn successor_tick(&mut self, now: Instant) {
        let Some(successor) = self.successor.as_mut() else {
            return;
        };
        let Stage::Deciding {
            transition,
            deadline,
        } = successor.stage
        else {
            return;
        };
        if now >= deadline {
            self.successor_stopped(&format!("no {transition:?} decision arrived in time"));
            return;
        }
        if now >= successor.next_check {
            successor.next_check = now + AUTHORITY_POLL;
            match successor.authority_current() {
                Ok(true) => {},
                Ok(false) => self.successor_stopped("a newer attempt superseded it"),
                Err(error) => self.successor_stopped(&format!("{error:#}")),
            }
        }
    }

    pub(super) fn successor_wake(&self) -> Option<Instant> {
        match self.successor.as_ref()?.stage {
            Stage::Deciding { deadline, .. } => self
                .successor
                .as_ref()
                .map(|successor| deadline.min(successor.next_check)),
            Stage::Settled { .. } => None,
        }
    }

    /// Answer a restarted client's readiness: pending until the promoted first frame was
    /// applied, then resumed. Only this successor's operation and original are answered.
    pub(super) fn successor_readiness(
        &self,
        operation: &str,
        original: ClientId,
    ) -> std::result::Result<ClientReply, String> {
        let identity = self
            .successor
            .as_ref()
            .map(|successor| (successor.operation, successor.original));
        let pending = self.reopen.as_ref().and_then(Reopen::bound_identity);
        let parsed = uuid::Uuid::parse_str(operation).ok();
        match (identity, pending) {
            (Some((id, client)), _) if Some(id) == parsed && client == original => {
                Ok(ClientReply::Resumed {
                    operation: operation.to_owned(),
                    source_client: original,
                })
            },
            (None, Some((_, id, client))) if Some(id) == parsed && client == original => {
                Ok(ClientReply::Pending)
            },
            _ => Err("readiness names another restarted client".into()),
        }
    }

    /// Whether readiness requests belong to this window.
    pub(super) fn answers_readiness(&self) -> bool {
        self.successor.is_some()
            || self
                .reopen
                .as_ref()
                .is_some_and(|reopen| reopen.bound_identity().is_some())
    }

    /// Before promotion: withdraw the attempt and attach to the recorded session ordinarily,
    /// as a participant, keeping launcher ownership of the record for a newer attempt. The
    /// session is probed and never created.
    pub(super) fn successor_fallback(
        &mut self,
        reopen: Reopen,
        error: anyhow::Error,
        exit: impl FnOnce(),
    ) {
        let identity = reopen.bound_identity();
        let original = identity.as_ref().map(|(_, _, original)| *original);
        let name = reopen.name().to_owned();
        reopen.abandon();
        #[cfg(target_os = "linux")]
        if let Ok(mut clipboard) = self.clipboard.lock() {
            clipboard.abandon_adoption();
        }
        log::warn!("the native successor falls back to an ordinary attachment: {error:#}");
        if let Some((path, operation, original)) = identity {
            self.native_record = BoundRecord::adopt(&path, operation, original)
                .context("keep launcher ownership of the native resume record")
                .to_log()
                .ok();
        }
        let guidance = format!(
            "could not restore the native window on session {name:?}. {}",
            super::reopen::reattach_guidance(&name)
        );
        let session = yinz_types::internal_ids::SessionName::new(&name);
        let attached = match yinz_session::sessions::session_status(&self.paths, &session) {
            Ok(yinz_ipc::probe::SessionProbe::Alive) => {
                self.args.session_name = Some(name.clone());
                self.open_connection(None, Host::YinzCli)
            },
            Ok(_) => Err(anyhow!("session {name:?} is not available")),
            Err(kind) => Err(anyhow!("session {name:?} cannot be probed ({kind})")),
        };
        match attached {
            Ok(()) => {
                self.connection_geometry.first_frame_deadline =
                    Instant::now() + FIRST_FRAME_TIMEOUT;
                self.switch_notice = Some(fallback_notice(&name, original));
                self.pacer.schedule();
            },
            Err(attach) => self.fail_with(attach.context(error).context(guidance), exit),
        }
    }
}

/// The notice an ordinary fallback attachment shows until Esc: what happened, how to remove
/// it, and the `--resume-client` recovery this window still supports as CURRENT.
pub(super) fn fallback_notice(name: &str, original: Option<ClientId>) -> String {
    let session = yinz_runtime::session_checkpoint::shell_argument(name);
    let original = original.map_or_else(|| "ORIGINAL".to_owned(), |id| id.to_string());
    format!(
        "Reattached to {name} without restoring the update's window state. Esc dismisses.\n\
         Recover the update with `yinz update --resume-client {original} --client CURRENT \
         --session {session}`, where CURRENT is this window's ID in `yinz action list-clients`."
    )
}
