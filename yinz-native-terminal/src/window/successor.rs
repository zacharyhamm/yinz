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
    /// A fixture's closed consume gate holds the request back without a decision deadline.
    /// The loop stays live: the authority poll runs and server messages are handled.
    #[cfg(feature = "attachment-test-support")]
    Deferred { transition: NativeTransition },
    /// Retired, or relinquished after a refusal.
    Settled { retired: bool },
}

/// Test-only ordering points and observations of a successor (#428). Compiled only with
/// `attachment-test-support`, which release builds never enable, and armed only by explicit
/// calls from test or fixture code: no environment variable or argument of the shipped binary
/// arms them. Unarmed, every point is a no-op and the production path is unchanged.
#[cfg(feature = "attachment-test-support")]
pub(crate) mod hooks {
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Mutex;
    use yinz_types::update_client::NativeTransition;

    /// Where a blocking hold stops the successor. Nothing of the window runs while it is held,
    /// so a fixture holds only a process it will kill or whose loop it does not need.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HoldPoint {
        /// After the record was consumed, before the Activate request or the retire.
        AfterConsume,
        /// After the leased publisher was adopted, before the retire and lease close.
        AfterActivate,
        /// A source window's: right after it replied `NativePrepared`, before any launch, so a
        /// fixture can interrupt its forward while the restart is held (#260).
        SourceHeld,
        /// A successor's: after the baseline was acknowledged, before the promotion opens, so a
        /// fixture can interrupt its forward between preparation and promotion (#260).
        BeforePromotion,
    }

    /// What a successor did, in order.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Observed {
        /// The promoted attachment's first frame was applied; deciding starts.
        Promoted,
        /// The closed consume gate deferred the Consume request.
        Deferred,
        /// The request for this transition was sent.
        Requested(NativeTransition),
        /// The destination decided: `None` authorized it, otherwise the refusal token.
        Decision {
            transition: NativeTransition,
            refusal: Option<&'static str>,
        },
        /// The record was consumed.
        Consumed,
        /// The consumed record was retired; `complete` when nothing of it was kept.
        Retired { complete: bool },
        /// The successor let go of its input and lease without retiring.
        Relinquished { why: String },
        /// Before promotion: the successor fell back to an ordinary attachment.
        Fallback { error: String },
        /// The surface-free window's visible text changed (#258): its rows, trailing blanks
        /// and blank trailing rows trimmed. Reported by the fixture driver for source windows
        /// and successors alike, never by the production successor itself.
        Screen { text: String },
    }

    const UNARMED: u8 = 0;
    const CLOSED: u8 = 1;
    const OPEN: u8 = 2;
    static GATE: AtomicU8 = AtomicU8::new(UNARMED);
    static HOLD: Mutex<Option<fn(HoldPoint)>> = Mutex::new(None);
    static OBSERVER: Mutex<Option<fn(&Observed)>> = Mutex::new(None);
    static INPUT: Mutex<Vec<Input>> = Mutex::new(Vec::new());

    /// What the surface-free fixture driver gives its window, as a user would.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Input {
        /// Text through the production typed-text path, as an IME commit (#258).
        Text(String),
        /// A press of this key without modifiers.
        Key(winit::keyboard::NamedKey),
        CtrlShiftEnter,
        /// Ctrl+Shift plus a bookmark digit.
        Bookmark(u8),
    }

    /// Defer every later successor's Consume request until [`open_consume_gate`].
    pub fn arm_consume_gate() {
        GATE.store(CLOSED, Ordering::SeqCst);
    }

    /// Let a deferred successor ask to consume on its next tick.
    pub fn open_consume_gate() {
        GATE.store(OPEN, Ordering::SeqCst);
    }

    pub(in crate::window) fn consume_gate_closed() -> bool {
        GATE.load(Ordering::SeqCst) == CLOSED
    }

    /// Call `hold` at each [`HoldPoint`]; it returns when the successor may continue.
    pub fn set_hold(hold: fn(HoldPoint)) {
        *HOLD.lock().unwrap_or_else(|error| error.into_inner()) = Some(hold);
    }

    pub(in crate::window) fn hold(point: HoldPoint) {
        let hold = *HOLD.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(hold) = hold {
            hold(point);
        }
    }

    /// Call `observe` for each [`Observed`] step.
    pub fn set_observer(observe: fn(&Observed)) {
        *OBSERVER.lock().unwrap_or_else(|error| error.into_inner()) = Some(observe);
    }

    pub(in crate::window) fn observe(event: Observed) {
        let observe = *OBSERVER.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(observe) = observe {
            observe(&event);
        }
    }

    /// Whether an observer is installed, so the fixture driver skips work nobody reads.
    pub(in crate::window) fn observed() -> bool {
        OBSERVER
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }

    /// Queue `input` for the surface-free fixture driver, which gives it to its window in order.
    pub fn queue_input(input: Input) {
        INPUT
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
    }

    pub(in crate::window) fn take_input() -> Vec<Input> {
        std::mem::take(&mut *INPUT.lock().unwrap_or_else(|error| error.into_inner()))
    }
}

/// Report a step to an armed fixture observer; nothing in production builds.
macro_rules! observe {
    ($event:expr) => {
        #[cfg(feature = "attachment-test-support")]
        hooks::observe($event);
    };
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

/// A promoted successor's first stage: deciding Consume, unless a test armed the consume
/// deferral (#428).
fn first_stage(now: Instant) -> Stage {
    #[cfg(feature = "attachment-test-support")]
    if hooks::consume_gate_closed() {
        return Stage::Deferred {
            transition: NativeTransition::Consume,
        };
    }
    Stage::Deciding {
        transition: NativeTransition::Consume,
        deadline: now + DECISION_LIMIT,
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
        observe!(hooks::Observed::Promoted);
        let stage = first_stage(now);
        let deciding = matches!(stage, Stage::Deciding { .. });
        self.successor = Some(Successor {
            operation: binding.operation,
            original: binding.source_client,
            grant,
            holder: Holder::Input(input),
            lease,
            stage,
            next_check: now + AUTHORITY_POLL,
        });
        if !deciding {
            observe!(hooks::Observed::Deferred);
            return;
        }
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
        match sent {
            Ok(()) => {
                observe!(hooks::Observed::Requested(transition));
            },
            Err(error) => self.successor_stopped(&format!("{error:#}")),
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
        observe!(hooks::Observed::Decision {
            transition,
            refusal: decision.result.err().map(NativeTransitionRefusal::token),
        });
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
        observe!(hooks::Observed::Consumed);
        #[cfg(feature = "attachment-test-support")]
        hooks::hold(hooks::HoldPoint::AfterConsume);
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
        #[cfg(feature = "attachment-test-support")]
        hooks::hold(hooks::HoldPoint::AfterActivate);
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
            observe!(hooks::Observed::Retired {
                complete: outcome.complete()
            });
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
        self.settle_unretired(reason.token());
    }

    fn successor_stopped(&mut self, why: &str) {
        log::warn!(
            "the native successor stopped deciding: {why}; the record stays for a newer attempt"
        );
        self.settle_unretired(why);
    }

    #[cfg_attr(
        not(feature = "attachment-test-support"),
        expect(unused_variables, reason = "only a fixture observer reads why")
    )]
    fn settle_unretired(&mut self, why: &str) {
        if let Some(successor) = self.successor.as_mut() {
            successor.release();
            successor.stage = Stage::Settled { retired: false };
            observe!(hooks::Observed::Relinquished {
                why: why.to_owned()
            });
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
        let deadline = match successor.stage {
            Stage::Deciding {
                transition,
                deadline,
            } => Some((transition, deadline)),
            #[cfg(feature = "attachment-test-support")]
            Stage::Deferred { transition } if !hooks::consume_gate_closed() => {
                successor.stage = Stage::Deciding {
                    transition,
                    deadline: now + DECISION_LIMIT,
                };
                self.request_transition(transition);
                return;
            },
            #[cfg(feature = "attachment-test-support")]
            Stage::Deferred { .. } => None,
            Stage::Settled { .. } => return,
        };
        if let Some((transition, deadline)) = deadline
            && now >= deadline
        {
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
            #[cfg(feature = "attachment-test-support")]
            Stage::Deferred { .. } => self
                .successor
                .as_ref()
                .map(|successor| successor.next_check),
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

    pub(super) fn awaiting_transition(&self) -> bool {
        self.successor
            .as_ref()
            .is_some_and(|successor| !matches!(successor.stage, Stage::Settled { .. }))
            || self
                .reopen
                .as_ref()
                .and_then(Reopen::bound_identity)
                .is_some()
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
    /// session is probed and never created. A remote successor reattaches to its recorded host
    /// through recovery (#260), never to a same-named local session.
    pub(super) fn successor_fallback(
        &mut self,
        reopen: Reopen,
        error: anyhow::Error,
        exit: impl FnOnce(),
    ) {
        let identity = reopen.bound_identity();
        let original = identity.as_ref().map(|(_, _, original)| *original);
        let name = reopen.name().to_owned();
        let host = reopen.remote_host().map(str::to_owned);
        observe!(hooks::Observed::Fallback {
            error: format!("{error:#}")
        });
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
        if let Some(host) = host {
            self.remote_fallback(&host, &name, original, error);
            return;
        }
        let guidance = format!(
            "could not restore the native window on session {name:?}. {}",
            super::reopen::recorded_guidance(&name, None)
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
                self.switch_notice = Some(fallback_notice(&name, original, None));
                self.pacer.schedule();
            },
            Err(attach) => self.fail_with(attach.context(error).context(guidance), exit),
        }
    }

    /// A remote successor's fallback (#260): reconnect to the recorded host's session through
    /// recovery, which reattaches only to an existing session and stops with that host's
    /// guidance on a permanent failure. The notice explains the update once it lands.
    fn remote_fallback(
        &mut self,
        host: &str,
        name: &str,
        original: Option<ClientId>,
        error: anyhow::Error,
    ) {
        // Whatever the admission forward carried is released with the attempt's state.
        self.release_attachment();
        self.args.session_name = Some(name.to_owned());
        self.endpoint = session::Endpoint::Forwarded(Some(host.to_owned()));
        // The fallback is a participant, as the local fallback's ordinary attachment is: its
        // recovery opens through recovery, never `open_connection`, so it serves updates here.
        if self.remote_participation().participant() {
            let data_dir = self
                .opts
                .data_dir
                .as_deref()
                .unwrap_or(self.paths.data_dir())
                .to_owned();
            self.updates = Some(Updates::new(Some(data_dir)));
        }
        self.adopted_notice = Some(fallback_notice(name, original, Some(host)));
        self.begin_reconnecting(&format!("{error:#}"), Instant::now());
    }
}

/// The notice an ordinary fallback attachment shows until Esc: what happened, how to remove
/// it, and the `--resume-client` recovery this window still supports as CURRENT.
/// A remote successor's recovery runs on its `host` (#260).
pub(super) fn fallback_notice(
    name: &str,
    original: Option<ClientId>,
    host: Option<&str>,
) -> String {
    let session = yinz_runtime::session_checkpoint::shell_argument(name);
    let original = original.map_or_else(|| "ORIGINAL".to_owned(), |id| id.to_string());
    let recovery = super::restart::on_host(
        host,
        &format!("yinz update --resume-client {original} --client CURRENT --session {session}"),
    );
    let list = match host {
        Some(_) => super::restart::on_host(
            host,
            &format!("yinz --session {session} action list-clients"),
        ),
        None => "yinz action list-clients".to_owned(),
    };
    let target = match host {
        Some(host) => format!("{host} / {name}"),
        None => name.to_owned(),
    };
    format!(
        "Reattached to {target} without restoring the update's window state. Esc dismisses.\n\
         Recover the update with `{recovery}`, where CURRENT is this window's ID in `{list}`."
    )
}
