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
    NativeProjectionRefusal, NATIVE_RESUME_REVISION,
};

const ATTEMPT_LIFETIME: Duration = Duration::from_secs(30);
const ISSUE_TIMEOUT: Duration = Duration::from_secs(5);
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
    result: Arc<Completion<Result<Receipt, String>>>,
    reply: yinz_bus::migration::Reply<NativeGrant>,
    deadline: Instant,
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

fn initialized(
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

    fn prove(
        operation: &str,
        receipt: &Receipt,
        senders: &ThreadSenders,
        ownership: &SessionOwnership,
    ) -> Result<PathBuf> {
        let endpoint = ownership.socket_path();
        let canonical = yinz_runtime::session_update::canonical_socket(&endpoint)?;
        let context = senders.context()?;
        let evidence = yinz_runtime::session_update::ForwardUpdateEvidence::read(
            context.paths.data_dir(),
            operation,
            &identity(),
            &receipt.source_instance,
        )?;
        anyhow::ensure!(
            evidence.handoff_committed
                && evidence.source_socket == canonical
                && evidence.mapping.as_ref() == Some(receipt.mapping.as_ref())
                && receipt.epoch.live()
                && endpoint == ownership.socket_path(),
            "destination does not hold the committed migration receipt"
        );
        Ok(endpoint)
    }

    pub fn maintain(
        &mut self,
        ownership: &SessionOwnership,
        os: &mut Box<dyn ServerOsApi>,
        state: &RwLock<SessionState>,
        data: &Arc<RwLock<Option<SessionMetaData>>>,
    ) -> Result<()> {
        for ((operation, source), slot) in &mut self.grants {
            if let Some(issue) = &slot.issue
                && let Some(result) = if issue.deadline <= Instant::now() {
                    Some(Err("native receipt request expired".into()))
                } else {
                    issue.result.take()
                }
            {
                let result = (|| {
                    let receipt = result.map_err(|error| anyhow!("{error}"))?;
                    anyhow::ensure!(receipt.source == *source, "original client changed");
                    let senders = initialized(operation, state, data)?;
                    let endpoint = Self::prove(operation, &receipt, &senders, ownership)?;
                    let generation = slot
                        .generation
                        .checked_add(1)
                        .context("native generation exhausted")?;
                    let grant = NativeGrant {
                        revision: NATIVE_RESUME_REVISION,
                        operation: operation.clone(),
                        source_client: *source,
                        claim: update_client::NativeClaim {
                            attempt: uuid::Uuid::new_v4(),
                            generation,
                            destination: identity(),
                        },
                    };
                    if let Some(previous) = slot.current.take() {
                        previous.retire();
                    }
                    slot.generation = generation;
                    slot.epoch = Arc::downgrade(&receipt.epoch);
                    slot.current = Some(Attempt {
                        grant: grant.clone(),
                        receipt,
                        endpoint,
                        deadline: Instant::now() + ATTEMPT_LIFETIME,
                        connection: None,
                    });
                    Ok(grant)
                })();
                let _ = issue
                    .reply
                    .try_send(result.map_err(|error: anyhow::Error| error.to_string()));
                slot.issue = None;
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
                        result,
                        reply,
                        deadline: Instant::now() + ISSUE_TIMEOUT,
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
                        // Future #256/#257 promotion must recheck this correlation,
                        // role/epoch and mapped focus, then register Screen and plugin
                        // state before it opens live routing. ACK has no such effect here.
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
