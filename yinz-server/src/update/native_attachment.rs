//! Destination-only admission. The server loop owns every grant and writer slot.
use super::*;
use std::sync::Arc;
use yinz_bus::native_update::{
    Baseline, Completion, ProjectionFailure, Receipt, ReceiptEpoch, Request, ScreenWork,
    WritePermit, WriteResult, WriteWork,
};
use yinz_ipc::session_ownership::SessionOwnership;
use yinz_types::update_client::{
    NativeBaselineHeader, NativeControlKind, NativeGrant, NativeMeasurement,
    NativeProjectionRefusal, NativePromotion, NativeTransition, NativeTransitionRefusal,
    NativeTransitionRequest, NATIVE_RESUME_REVISION,
};

/// A promoted native successor's validity points (#257). Readiness observed (V1) is the server
/// recording `resumed(operation, original)` for it; consume authorized (V2) and activate
/// authorized (V3) are later decisions, each taken under the migration's receipt epoch, so a
/// decision is either recorded before the session retires or refused.
#[derive(Clone, Debug)]
pub(crate) struct NativeReadiness {
    pub grant: NativeGrant,
    pub epoch: Arc<ReceiptEpoch>,
    pub stage: ReadinessStage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadinessStage {
    Promoted,
    Observed,
    ConsumeAuthorized,
    ActivateAuthorized,
}

impl NativeReadiness {
    /// V1: the server recorded `resumed` for this client.
    pub fn observe(&mut self, resumed: &(String, ClientId)) {
        if self.stage == ReadinessStage::Promoted && *resumed == key(&self.grant) {
            self.stage = ReadinessStage::Observed;
        }
    }
}

pub(crate) const ATTEMPT_LIFETIME: Duration = Duration::from_secs(30);
pub(crate) const ISSUE_TIMEOUT: Duration = Duration::from_secs(5);
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(1);
pub(crate) const REFUSAL: &str = "native resume has no authorized destination attachment";

type Key = (String, ClientId);
type Projection = (
    NativeMeasurement,
    Arc<Completion<Result<Baseline, ProjectionFailure>>>,
);

#[cfg(test)]
#[derive(Clone)]
pub(crate) enum TestEvent {
    BeforeCancel,
    BeforeJournalProof,
    JournalProofReaped,
    Measured(u64),
    ProjectionReady(u64),
    Queued(NativeBaselineHeader),
    RefusalQueued(NativeProjectionRefusal),
    IgnoredClosingControl(NativeControlKind),
    Written(u64, bool),
    Ack(u64, bool, bool),
}

#[cfg(test)]
pub(crate) type TestObserver = Arc<std::sync::OnceLock<Box<dyn Fn(TestEvent) + Send + Sync>>>;

struct Issue {
    receipt: Arc<Completion<Result<Receipt, String>>>,
    reply: yinz_bus::migration::Reply<NativeGrant>,
    deadline: Instant,
}

struct JournalProof {
    request: Arc<Completion<Result<Receipt, String>>>,
    receipt: Receipt,
    endpoint: PathBuf,
    destination: yinz_types::session_update::ServerIdentity,
    result: Arc<Completion<Result<(), String>>>,
}

struct Publication {
    slot: (u64, u64),
    header: Option<NativeBaselineHeader>,
    output: Arc<Completion<WriteResult>>,
    ack: bool,
}

#[derive(Default)]
struct GrantSlot {
    generation: u32,
    epoch: std::sync::Weak<ReceiptEpoch>,
    current: Option<Attempt>,
    issue: Option<Issue>,
}

struct Attempt {
    grant: NativeGrant,
    receipt: Receipt,
    endpoint: PathBuf,
    deadline: Instant,
    connection: Option<Connection>,
}

struct Connection {
    permit: Arc<WritePermit>,
    measurement: Option<NativeMeasurement>,
    projection: Option<Projection>,
    writing: Option<Publication>,
    written: Option<NativeBaselineHeader>,
    acked: bool,
    closing: bool,
    sequence: u64,
    #[cfg(test)]
    observe: TestObserver,
}

pub(crate) struct Attachments {
    grants: HashMap<Key, GrantSlot>,
    wake: channels::Sender<()>,
    journal_proof: Option<JournalProof>,
    #[cfg(test)]
    pub(crate) observe: TestObserver,
}

fn key(grant: &NativeGrant) -> Key {
    (grant.operation.clone(), grant.source_client)
}

fn send_screen(senders: &ThreadSenders, work: ScreenWork) -> Result<()> {
    senders
        .send_to_screen(ScreenInstruction::SessionMigration(
            yinz_bus::migration::ScreenRequest::NativeUpdate(work),
        ))
        .context("queue native update Screen work")
}

pub(crate) fn initialized(
    operation: &str,
    state: &RwLock<SessionState>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<ThreadSenders> {
    anyhow::ensure!(
        state
            .read()
            .to_anyhow()
            .context("read destination startup identity")?
            .update_startup_assets
            .as_ref()
            .and_then(|assets| assets.update_target.as_deref())
            == Some(operation),
        "session was not initialized for this operation"
    );
    let senders = data
        .read()
        .to_anyhow()
        .context("read destination session")?
        .as_ref()
        .context("destination has not initialized")?
        .senders
        .clone();
    anyhow::ensure!(
        !senders.session_update_quiesced.load(Ordering::Acquire),
        "destination migration has not finished"
    );
    Ok(senders)
}

impl Attempt {
    fn live(&self, ownership: &SessionOwnership) -> bool {
        self.receipt.epoch.live()
            && self.grant.claim.destination == identity()
            && self.endpoint == ownership.socket_path()
            && Instant::now() < self.deadline
            && self
                .connection
                .as_ref()
                .is_none_or(|connection| connection.permit.live())
    }

    fn retire(self) {
        if let Some(connection) = self.connection {
            connection.permit.abort();
        }
    }
}

impl Connection {
    fn write(
        &mut self,
        os: &dyn ServerOsApi,
        wake: &channels::Sender<()>,
        slot: (u64, u64),
        message: ServerToClientMsg,
    ) -> bool {
        let header = match &message {
            ServerToClientMsg::NativeUpdateBaseline { header, .. } => Some(header.clone()),
            _ => None,
        };
        let close_after = matches!(
            &message,
            ServerToClientMsg::NativeUpdateProjectionRefused(_)
        );
        #[cfg(test)]
        let event = match &message {
            ServerToClientMsg::NativeUpdateBaseline { header, .. } => {
                Some(TestEvent::Queued(header.clone()))
            },
            ServerToClientMsg::NativeUpdateProjectionRefused(refusal) => {
                Some(TestEvent::RefusalQueued(refusal.clone()))
            },
            _ => None,
        };
        let output = Completion::new(wake);
        let written = os.write_provisional(WriteWork {
            permit: self.permit.clone(),
            slot,
            message,
            completion: output.clone(),
            close_after,
        });
        if written {
            self.writing = Some(Publication {
                slot,
                header,
                output,
                ack: false,
            });
            if close_after {
                self.closing = true;
                self.written = None;
                self.acked = false;
            }
            #[cfg(test)]
            if let Some(observe) = self.observe.get()
                && let Some(event) = event
            {
                observe(event);
            }
        }
        written
    }

    fn maintain(
        &mut self,
        receipt: &Receipt,
        senders: &ThreadSenders,
        os: &dyn ServerOsApi,
        wake: &channels::Sender<()>,
    ) -> bool {
        if let Some(writing) = &self.writing
            && let Some(result) = writing.output.take()
        {
            self.permit.release(writing.slot);
            if result == WriteResult::Failed {
                return false;
            }
            if result == WriteResult::Written
                && let Some(header) = &writing.header
                && Some(header.measurement) == self.measurement
            {
                self.written = Some(header.clone());
                self.acked = writing.ack;
                #[cfg(test)]
                if let Some(observe) = self.observe.get() {
                    observe(TestEvent::Written(header.measurement.revision, self.acked));
                }
            }
            self.writing = None;
        }
        if self.closing {
            return self.writing.is_some();
        }
        if let Some((measurement, projection)) = &self.projection
            && let Some(result) = projection.take()
        {
            let measurement = *measurement;
            #[cfg(test)]
            if let Some(observe) = self.observe.get() {
                observe(TestEvent::ProjectionReady(measurement.revision));
            }
            self.projection = None;
            if Some(measurement) == self.measurement {
                let Some(seq) = self.sequence.checked_add(1) else {
                    return false;
                };
                let Some(grant) = &self.permit.grant else {
                    return false;
                };
                self.sequence = seq;
                let message = match result {
                    Ok(baseline) => ServerToClientMsg::NativeUpdateBaseline {
                        header: NativeBaselineHeader {
                            grant: grant.clone(),
                            measurement,
                            sequence: seq,
                            receipt: uuid::Uuid::new_v4(),
                            tab: baseline.tab,
                            pane: baseline.pane,
                        },
                        frame: baseline.frame,
                    },
                    Err(ProjectionFailure::Refused(reason)) => {
                        ServerToClientMsg::NativeUpdateProjectionRefused(NativeProjectionRefusal {
                            grant: grant.clone(),
                            measurement: measurement.revision,
                            reason,
                        })
                    },
                    Err(ProjectionFailure::Failed) => return false,
                };
                if !self.write(os, wake, (measurement.revision, seq), message) {
                    return false;
                }
            }
        }
        if let Some(measurement) = self.measurement
            && self.writing.is_none()
            && self.projection.is_none()
            && self
                .written
                .as_ref()
                .is_none_or(|written| written.measurement != measurement)
        {
            let result = Completion::new(wake);
            if send_screen(
                senders,
                ScreenWork::Project {
                    permit: self.permit.clone(),
                    receipt: receipt.clone(),
                    measurement,
                    result: result.clone(),
                },
            )
            .is_err()
            {
                return false;
            }
            self.projection = Some((measurement, result));
        }
        true
    }

    /// Whether `ticket` acknowledges this socket's current baseline. Only this socket
    /// received the baseline's receipt, and IPC frames decode only when complete, so a
    /// matching ticket proves delivery even before the write completion is observed.
    fn acknowledged_by(&self, ticket: &NativePromotion) -> Result<()> {
        anyhow::ensure!(!self.closing, "the provisional attachment is closing");
        anyhow::ensure!(
            self.measurement
                .is_some_and(|current| current.revision == ticket.measurement),
            "the ticket's measurement is not the latest one"
        );
        let acknowledged = |header: &NativeBaselineHeader| {
            header.grant == ticket.grant
                && header.measurement.revision == ticket.measurement
                && header.sequence == ticket.sequence
                && header.receipt == ticket.receipt
        };
        anyhow::ensure!(
            self.written.as_ref().is_some_and(acknowledged)
                || self
                    .writing
                    .as_ref()
                    .and_then(|writing| writing.header.as_ref())
                    .is_some_and(acknowledged),
            "the ticket does not acknowledge the current baseline"
        );
        Ok(())
    }

    fn ack(&mut self, measurement: u64, sequence: u64, receipt: uuid::Uuid) {
        if self
            .measurement
            .is_none_or(|current| current.revision != measurement)
        {
            return;
        }
        let matches = |header: &NativeBaselineHeader| {
            header.measurement.revision == measurement
                && header.sequence == sequence
                && header.receipt == receipt
        };
        if self.written.as_ref().is_some_and(matches) {
            self.acked = true;
        } else if let Some(writing) = &mut self.writing
            && writing.header.as_ref().is_some_and(matches)
        {
            writing.ack = true;
        }
    }
}

impl Attachments {
    pub fn new(wake: channels::Sender<()>) -> Self {
        Self {
            grants: HashMap::new(),
            wake,
            journal_proof: None,
            #[cfg(test)]
            observe: Default::default(),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.grants
            .values()
            .flat_map(|slot| {
                [
                    slot.issue.as_ref().map(|issue| issue.deadline),
                    slot.current.as_ref().map(|attempt| attempt.deadline),
                ]
            })
            .flatten()
            .min()
    }

    fn start_journal_proof(
        wake: &channels::Sender<()>,
        issue: &Issue,
        operation: &str,
        receipt: Receipt,
        senders: &ThreadSenders,
        ownership: &SessionOwnership,
        #[cfg(test)] observer: TestObserver,
    ) -> Result<JournalProof> {
        let endpoint = ownership.socket_path();
        let destination = identity();
        let data_dir = senders.context()?.paths.data_dir().to_owned();
        let operation = operation.to_owned();
        let result = Completion::new(wake);
        let proof = JournalProof {
            request: issue.receipt.clone(),
            receipt: receipt.clone(),
            endpoint: endpoint.clone(),
            destination: destination.clone(),
            result: result.clone(),
        };
        thread::Builder::new()
            .name("native-update-journal-proof".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(observe) = observer.get() {
                    observe(TestEvent::BeforeJournalProof);
                }
                result.finish(
                    Self::prove(&operation, &receipt, &data_dir, &endpoint, &destination)
                        .map_err(|error| error.to_string()),
                );
            })
            .context("start native update journal proof")?;
        Ok(proof)
    }

    fn prove(
        operation: &str,
        receipt: &Receipt,
        data_dir: &Path,
        endpoint: &Path,
        destination: &yinz_types::session_update::ServerIdentity,
    ) -> Result<()> {
        let canonical = yinz_runtime::session_update::canonical_socket(endpoint)?;
        let evidence = yinz_runtime::session_update::ForwardUpdateEvidence::read(
            data_dir,
            operation,
            destination,
            &receipt.source_instance,
        )?;
        anyhow::ensure!(
            evidence.handoff_committed
                && evidence.public_socket() == canonical
                && evidence.mapping.as_ref() == Some(receipt.mapping.as_ref()),
            "destination does not hold the committed migration receipt"
        );
        Ok(())
    }

    pub fn maintain(
        &mut self,
        ownership: &SessionOwnership,
        os: &mut Box<dyn ServerOsApi>,
        state: &RwLock<SessionState>,
        data: &Arc<RwLock<Option<SessionMetaData>>>,
    ) -> Result<()> {
        // Keep one filesystem worker even if its issuer times out while the
        // read is blocked. A late result owns only the original request slot.
        let mut finished = self
            .journal_proof
            .as_ref()
            .and_then(|proof| proof.result.take())
            .and_then(|result| self.journal_proof.take().map(|proof| (proof, result)));
        #[cfg(test)]
        let reaped_proof = finished.is_some();
        for ((operation, source), slot) in &mut self.grants {
            if let Some(issue) = &slot.issue {
                if issue.deadline <= Instant::now() {
                    let _ = issue
                        .reply
                        .try_send(Err("native receipt request expired".into()));
                    slot.issue = None;
                } else if let Some((proof, proof_result)) =
                    finished.take_if(|(proof, _)| Arc::ptr_eq(&proof.request, &issue.receipt))
                {
                    let result = proof_result.and_then(|()| {
                        Self::complete_issue(
                            operation, *source, slot, proof, ownership, state, data,
                        )
                        .map_err(|error| error.to_string())
                    });
                    if let Some(issue) = slot.issue.take()
                        && let Err(error) = result
                    {
                        let _ = issue.reply.try_send(Err(error));
                    }
                } else if self.journal_proof.is_none()
                    && let Some(receipt) = issue.receipt.take()
                {
                    let result = (|| {
                        let receipt = receipt.map_err(|error| anyhow!("{error}"))?;
                        anyhow::ensure!(receipt.source == *source, "original client changed");
                        let senders = initialized(operation, state, data)?;
                        Self::start_journal_proof(
                            &self.wake,
                            issue,
                            operation,
                            receipt,
                            &senders,
                            ownership,
                            #[cfg(test)]
                            self.observe.clone(),
                        )
                    })();
                    match result {
                        Ok(proof) => self.journal_proof = Some(proof),
                        Err(error) => {
                            let _ = issue.reply.try_send(Err(error.to_string()));
                            slot.issue = None;
                        },
                    }
                }
            }

            if let Some(attempt) = &mut slot.current {
                let live = attempt.live(ownership)
                    && initialized(operation, state, data).is_ok_and(|senders| {
                        attempt.connection.as_mut().is_none_or(|connection| {
                            connection.maintain(&attempt.receipt, &senders, &**os, &self.wake)
                        })
                    });
                if !live && let Some(attempt) = slot.current.take() {
                    attempt.retire();
                }
            }
        }
        #[cfg(test)]
        if reaped_proof && let Some(observe) = self.observe.get() {
            observe(TestEvent::JournalProofReaped);
        }

        self.grants.retain(|_, slot| {
            slot.issue.is_some()
                || slot.current.is_some()
                || slot.epoch.upgrade().is_some_and(|epoch| epoch.live())
        });
        let mut state = state
            .write()
            .to_anyhow()
            .context("reap provisional transports")?;
        let closed: Vec<_> = state
            .provisional
            .iter()
            .filter(|(_, transport)| transport.closed())
            .map(|(owner, _)| *owner)
            .collect();
        for owner in closed {
            state.provisional.remove(&owner);
            state.attachments.retire_attachment(owner);
            os.remove_client(owner)
                .context("remove provisional writer entry")?;
        }
        Ok(())
    }

    fn complete_issue(
        operation: &str,
        source: ClientId,
        slot: &mut GrantSlot,
        proof: JournalProof,
        ownership: &SessionOwnership,
        state: &RwLock<SessionState>,
        data: &Arc<RwLock<Option<SessionMetaData>>>,
    ) -> Result<()> {
        let issue = slot
            .issue
            .as_ref()
            .context("native receipt request disappeared")?;
        initialized(operation, state, data)?;
        anyhow::ensure!(
            proof.destination == identity() && proof.endpoint == ownership.socket_path(),
            "destination does not hold the committed migration receipt"
        );
        let generation = slot
            .generation
            .checked_add(1)
            .context("native generation exhausted")?;
        let grant = NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: operation.to_owned(),
            source_client: source,
            claim: update_client::NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation,
                destination: proof.destination,
            },
        };
        // The reply can race a new socket opening, but only this Server loop
        // handles the opening. Retire the predecessor before dispatch resumes.
        let reply = grant.clone();
        let now = proof
            .receipt
            .epoch
            .while_live(|| -> Result<Instant> {
                let now = Instant::now();
                anyhow::ensure!(now < issue.deadline, "native receipt request expired");
                issue
                    .reply
                    .try_send(Ok(reply))
                    .context("publish native update grant")?;
                Ok(now)
            })
            .context("native update receipt was revoked")??;
        if let Some(previous) = slot.current.take() {
            previous.retire();
        }
        state
            .write()
            .to_anyhow()
            .context("re-arm the native original's restored state")?
            .rearm_native_restore(&(operation.to_owned(), source));
        slot.generation = generation;
        slot.epoch = Arc::downgrade(&proof.receipt.epoch);
        slot.current = Some(Attempt {
            grant,
            receipt: proof.receipt,
            endpoint: proof.endpoint,
            deadline: now + ATTEMPT_LIFETIME,
            connection: None,
        });
        Ok(())
    }

    pub fn handle(
        &mut self,
        request: Request,
        ownership: &SessionOwnership,
        os: &dyn ServerOsApi,
        state: &RwLock<SessionState>,
        data: &Arc<RwLock<Option<SessionMetaData>>>,
    ) -> Result<()> {
        match request {
            Request::Issue {
                operation,
                source,
                reply,
            } => {
                let deadline = Instant::now() + ISSUE_TIMEOUT;
                let result = Completion::new(&self.wake);
                if let Err(error) = initialized(&operation, state, data).and_then(|senders| {
                    send_screen(
                        &senders,
                        ScreenWork::Receipt {
                            operation: operation.clone(),
                            source,
                            result: result.clone(),
                        },
                    )
                }) {
                    let _ = reply.try_send(Err(error.to_string()));
                    return Ok(());
                }
                let old = self
                    .grants
                    .entry((operation, source))
                    .or_default()
                    .issue
                    .replace(Issue {
                        receipt: result,
                        reply,
                        deadline,
                    });
                if let Some(old) = old {
                    let _ = old
                        .reply
                        .try_send(Err("native receipt request superseded".into()));
                }
            },
            Request::Open { owner, grant } => {
                let registered = state
                    .read()
                    .to_anyhow()
                    .context("check provisional connection owner")?;
                let Some(transport) = registered.provisional.get(&owner).cloned() else {
                    return Ok(());
                };
                if !registered.attachments.owns_attachment(owner) || transport.closed() {
                    return Ok(());
                }
                drop(registered);
                let granted = grant.as_ref().and_then(|grant| {
                    let attempt = self.grants.get_mut(&key(grant))?.current.as_mut()?;
                    (attempt.grant == *grant
                        && attempt.connection.is_none()
                        && attempt.live(ownership)
                        && initialized(&grant.operation, state, data).is_ok())
                    .then_some(attempt)
                });
                if let Some(attempt) = granted {
                    if let Some(permit) = WritePermit::new(
                        attempt.receipt.epoch.clone(),
                        owner,
                        attempt.deadline,
                        grant,
                        transport.clone(),
                    ) {
                        let mut connection = Connection {
                            permit,
                            measurement: None,
                            projection: None,
                            writing: None,
                            written: None,
                            acked: false,
                            closing: false,
                            sequence: 0,
                            #[cfg(test)]
                            observe: self.observe.clone(),
                        };
                        if !connection.write(
                            os,
                            &self.wake,
                            (0, 0),
                            ServerToClientMsg::NativeUpdateGrant(attempt.grant.clone()),
                        ) {
                            connection.permit.abort();
                        }
                        // Even if enqueue fails, retire the consumed grant before any retry.
                        attempt.connection = Some(connection);
                    } else {
                        transport.abort();
                    }
                } else if let Some(permit) = WritePermit::new(
                    ReceiptEpoch::new(),
                    owner,
                    Instant::now() + REFUSAL_TIMEOUT,
                    None,
                    transport.clone(),
                ) && !os.write_provisional(WriteWork {
                    permit,
                    slot: (0, 0),
                    close_after: true,
                    completion: Completion::new(&self.wake),
                    message: ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Error(REFUSAL.into()),
                    },
                }) {
                    transport.abort();
                }
            },
            Request::Cancel { grant } => {
                if let Some(slot) = self.grants.get_mut(&key(&grant))
                    && slot
                        .current
                        .as_ref()
                        .is_some_and(|attempt| attempt.grant == grant)
                    && let Some(attempt) = slot.current.take()
                {
                    #[cfg(test)]
                    if let Some(observe) = self.observe.get() {
                        observe(TestEvent::BeforeCancel);
                    }
                    attempt.retire();
                }
            },
            Request::Control { owner, request } => {
                let Some(attempt) = self
                    .grants
                    .get_mut(&key(&request.grant))
                    .and_then(|slot| slot.current.as_mut())
                    .filter(|attempt| attempt.grant == request.grant && attempt.live(ownership))
                else {
                    return Ok(());
                };
                let Some(connection) = attempt
                    .connection
                    .as_mut()
                    .filter(|c| c.permit.owner == owner)
                else {
                    return Ok(());
                };
                if connection.closing && request.control != NativeControlKind::Cancel {
                    #[cfg(test)]
                    if let Some(observe) = self.observe.get() {
                        observe(TestEvent::IgnoredClosingControl(request.control));
                    }
                    return Ok(());
                }
                match request.control {
                    NativeControlKind::Measure(measurement) => {
                        if connection
                            .measurement
                            .is_some_and(|current| current.revision >= measurement.revision)
                        {
                            return Ok(());
                        }
                        if !measurement.is_valid() {
                            connection.permit.abort();
                        } else if connection.permit.measure(measurement.revision) {
                            connection.measurement = Some(measurement);
                            connection.written = None;
                            connection.acked = false;
                            #[cfg(test)]
                            if let Some(observe) = self.observe.get() {
                                observe(TestEvent::Measured(measurement.revision));
                            }
                        }
                    },
                    NativeControlKind::Ack {
                        measurement,
                        sequence,
                        receipt,
                    } => {
                        // ACK opens no routing. Promotion (`Attachments::promote`) rechecks
                        // the correlation and epoch on a ticketed ordinary attachment.
                        connection.ack(measurement, sequence, receipt);
                        #[cfg(test)]
                        if let Some(observe) = self.observe.get() {
                            observe(TestEvent::Ack(
                                measurement,
                                connection.writing.as_ref().is_some_and(|work| work.ack),
                                connection.acked,
                            ));
                        }
                    },
                    NativeControlKind::Cancel => connection.permit.abort(),
                }
            },
        }
        Ok(())
    }

    /// Whether this destination issued a native claim for the original client. Its restored
    /// state then belongs only to a ticketed promotion.
    pub fn native_original(&self, update_resume: &(String, ClientId)) -> bool {
        self.grants.contains_key(update_resume)
    }

    /// Promote an acknowledged provisional attachment through a ticketed ordinary opening.
    /// The ticket repeats the baseline acknowledgement (measurement, sequence and receipt),
    /// and only the provisional socket received that receipt. Accepting a ticket for the
    /// written or still-completing baseline therefore needs no ordering between the
    /// provisional ACK and this opening, which reach the server loop on separate sockets.
    /// Success retires the attempt, closing the provisional socket and spending the ticket.
    pub fn promote(
        &mut self,
        ticket: &NativePromotion,
        update_resume: Option<&(String, ClientId)>,
        ownership: &SessionOwnership,
        os: &mut Box<dyn ServerOsApi>,
        state: &RwLock<SessionState>,
        data: &Arc<RwLock<Option<SessionMetaData>>>,
    ) -> Result<NativeReadiness> {
        anyhow::ensure!(
            update_resume == Some(&key(&ticket.grant)),
            "promotion names a different original client"
        );
        // Observe finished writes and expiry before checking the attempt.
        self.maintain(ownership, os, state, data)?;
        let slot = self
            .grants
            .get_mut(&key(&ticket.grant))
            .context("no native claim was issued for this client")?;
        let attempt = slot
            .current
            .as_ref()
            .filter(|attempt| attempt.grant == ticket.grant)
            .context("the native claim is no longer current")?;
        anyhow::ensure!(attempt.live(ownership), "the native claim expired");
        initialized(&ticket.grant.operation, state, data)?;
        attempt
            .connection
            .as_ref()
            .context("the native claim has no open provisional attachment")?
            .acknowledged_by(ticket)?;
        let readiness = NativeReadiness {
            grant: attempt.grant.clone(),
            epoch: attempt.receipt.epoch.clone(),
            stage: ReadinessStage::Promoted,
        };
        if let Some(attempt) = slot.current.take() {
            attempt.retire();
        }
        let _ = self.wake.try_send(());
        Ok(readiness)
    }

    /// Decide one transition for a promoted successor (V2 consume, V3 activate). Pure and
    /// in memory: the stage advances inside the receipt epoch's critical section, so the
    /// decision is recorded before any revocation or refused as `Retired`. A replay of an
    /// already authorized step is answered again while the epoch lives.
    pub fn decide(
        &self,
        client: ClientId,
        request: &NativeTransitionRequest,
        state: &RwLock<SessionState>,
    ) -> std::result::Result<(), NativeTransitionRefusal> {
        use NativeTransitionRefusal as Refusal;
        let mut state = state.write().map_err(|_| Refusal::Detached)?;
        if !state.is_interactive(&client) {
            return Err(Refusal::Detached);
        }
        let readiness = state
            .native_readiness
            .get_mut(&client)
            .ok_or(Refusal::Detached)?;
        if readiness.grant != request.grant {
            return Err(Refusal::Mismatch);
        }
        let next = match (request.transition, readiness.stage) {
            (
                NativeTransition::Consume,
                ReadinessStage::Observed | ReadinessStage::ConsumeAuthorized,
            ) => ReadinessStage::ConsumeAuthorized,
            (
                NativeTransition::Activate,
                ReadinessStage::ConsumeAuthorized | ReadinessStage::ActivateAuthorized,
            ) => ReadinessStage::ActivateAuthorized,
            _ => return Err(Refusal::Stage),
        };
        // A revoked epoch dominates: no newer grant can follow for this operation.
        if !readiness.epoch.live() {
            return Err(Refusal::Retired);
        }
        if self
            .grants
            .get(&key(&readiness.grant))
            .is_some_and(|slot| slot.generation > readiness.grant.claim.generation)
        {
            return Err(Refusal::Superseded);
        }
        let epoch = readiness.epoch.clone();
        epoch
            .while_live(|| readiness.stage = next)
            .ok_or(Refusal::Retired)
    }

    pub fn abort_peers(state: &RwLock<SessionState>) -> Result<()> {
        let transports: Vec<_> = state
            .read()
            .to_anyhow()
            .context("list provisional transports")?
            .provisional
            .values()
            .cloned()
            .collect();
        for transport in transports {
            transport.abort();
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../unit/native_update_ack.rs"]
mod tests;
