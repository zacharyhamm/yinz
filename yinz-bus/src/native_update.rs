//! Internal, socket-generation-scoped provisional update work.
use std::{
    fmt,
    sync::{Arc, Mutex, Weak},
    time::Instant,
};
use yinz_types::{
    internal_ids::{ClientId, TabId},
    pane_id::PaneId,
    session_migration::SessionMigrationMap,
    update_client::{NativeGrant, NativeMeasurement, NativeProjectionRefusalReason},
};

/// One successful Finish. Screen revokes it before changing the live ownership.
#[derive(Debug, Default)]
pub struct ReceiptEpoch {
    permits: Mutex<Option<Vec<Weak<WritePermit>>>>,
}

impl ReceiptEpoch {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            permits: Mutex::new(Some(Vec::new())),
        })
    }

    pub fn live(&self) -> bool {
        self.permits.lock().is_ok_and(|permits| permits.is_some())
    }

    /// Serialize a short, nonblocking publication with revocation.
    pub fn while_live<T>(&self, publish: impl FnOnce() -> T) -> Option<T> {
        let permits = self.permits.lock().ok()?;
        permits.as_ref()?;
        Some(publish())
    }

    pub fn revoke(&self) {
        let permits = self
            .permits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        for permit in permits.into_iter().flatten().filter_map(|p| p.upgrade()) {
            permit.abort();
        }
    }
}

#[derive(Debug, Clone)]
pub struct Receipt {
    pub epoch: Arc<ReceiptEpoch>,
    pub source_instance: String,
    pub mapping: Arc<SessionMigrationMap>,
    pub source: ClientId,
    pub tab: TabId,
    pub pane: PaneId,
}

#[derive(Clone)]
pub struct Transport {
    closed: Arc<std::sync::atomic::AtomicBool>,
    abort: Arc<dyn Fn() + Send + Sync>,
}
impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transport")
            .field("closed", &self.closed())
            .finish()
    }
}
impl Transport {
    pub fn new(abort: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            closed: Default::default(),
            abort: Arc::new(abort),
        }
    }
    pub fn closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn abort(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        // Shutdown is idempotent. A concurrent abort may have published the
        // closed flag without reaching the syscall yet.
        (self.abort)();
    }
}

pub struct WritePermit {
    receipt_epoch: Arc<ReceiptEpoch>,
    pub owner: ClientId,
    pub deadline: Instant,
    pub grant: Option<NativeGrant>,
    transport: Transport,
    state: Mutex<PermitState>,
}

#[derive(Default)]
struct PermitState {
    closed: bool,
    measurement: u64,
    slot: Option<(u64, u64)>,
}

impl fmt::Debug for WritePermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WritePermit")
            .field("owner", &self.owner)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteResult {
    Written,
    SupersededBeforeWrite,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStart {
    Proceed,
    Superseded,
    Revoked,
}

impl WritePermit {
    pub fn new(
        receipt_epoch: Arc<ReceiptEpoch>,
        owner: ClientId,
        deadline: Instant,
        grant: Option<NativeGrant>,
        transport: Transport,
    ) -> Option<Arc<Self>> {
        let mut permits = receipt_epoch.permits.lock().ok()?;
        let permits = permits.as_mut()?;
        let permit = Arc::new(Self {
            receipt_epoch: receipt_epoch.clone(),
            owner,
            deadline,
            grant,
            transport,
            state: Mutex::default(),
        });
        permits.retain(|p| p.strong_count() != 0);
        permits.push(Arc::downgrade(&permit));
        Some(permit)
    }

    fn with_live<T>(&self, action: impl FnOnce(&mut PermitState) -> T) -> Option<T> {
        let epoch = self.receipt_epoch.permits.lock().ok()?;
        epoch.as_ref()?;
        let mut state = self.state.lock().ok()?;
        (!state.closed && !self.transport.closed() && Instant::now() < self.deadline)
            .then(|| action(&mut state))
    }

    pub fn live(&self) -> bool {
        self.with_live(|_| ()).is_some()
    }

    pub fn current_measurement(&self, revision: u64) -> bool {
        self.with_live(|state| state.measurement == revision) == Some(true)
    }

    pub fn measure(&self, revision: u64) -> bool {
        self.with_live(|state| {
            if revision <= state.measurement {
                return false;
            }
            state.measurement = revision;
            true
        }) == Some(true)
    }

    /// The closure enqueues under the same short guard used for send-start and
    /// epoch revocation. It must only touch the queue and never invoke callbacks.
    pub fn enqueue(&self, slot: (u64, u64), push: impl FnOnce() -> bool) -> bool {
        self.with_live(|state| {
            if state.slot.is_some() || slot.0 != state.measurement {
                return false;
            }
            if !push() {
                return false;
            }
            state.slot = Some(slot);
            true
        }) == Some(true)
    }

    pub fn start(&self, slot: (u64, u64)) -> SendStart {
        self.with_live(|state| {
            if state.slot != Some(slot) {
                SendStart::Revoked
            } else if slot.1 != 0 && slot.0 != state.measurement {
                SendStart::Superseded
            } else {
                SendStart::Proceed
            }
        })
        .unwrap_or(SendStart::Revoked)
    }

    pub fn release(&self, slot: (u64, u64)) {
        if let Ok(mut state) = self.state.lock()
            && state.slot == Some(slot)
        {
            state.slot = None;
        }
    }

    pub fn abort(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.transport.abort();
    }
}

/// Single-producer bounded work result. A full wake channel already represents
/// pending work, and the result itself lives here until Server scans the slot.
pub struct Completion<T> {
    result: Mutex<Option<T>>,
    wake: crossbeam::channel::Sender<()>,
}

impl<T> fmt::Debug for Completion<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Completion").finish_non_exhaustive()
    }
}

impl<T> Completion<T> {
    pub fn new(wake: &crossbeam::channel::Sender<()>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::default(),
            wake: wake.clone(),
        })
    }

    pub fn finish(&self, result: T) {
        if let Ok(mut output) = self.result.lock() {
            *output = Some(result);
        }
        let _ = self.wake.try_send(());
    }

    pub fn take(&self) -> Option<T> {
        self.result.lock().ok()?.take()
    }
}

#[derive(Debug)]
pub struct Baseline {
    pub tab: TabId,
    pub pane: PaneId,
    pub frame: Vec<u8>,
}

#[derive(Debug)]
pub enum ProjectionFailure {
    Refused(NativeProjectionRefusalReason),
    Failed,
}

#[derive(Debug)]
pub struct WriteWork {
    pub permit: Arc<WritePermit>,
    pub slot: (u64, u64),
    pub message: yinz_ipc::ipc::ServerToClientMsg,
    pub completion: Arc<Completion<WriteResult>>,
    pub close_after: bool,
}

#[derive(Clone, Debug)]
pub enum Request {
    Issue {
        operation: String,
        source: ClientId,
        reply: crate::migration::Reply<NativeGrant>,
    },
    Cancel {
        grant: NativeGrant,
    },
    Open {
        owner: ClientId,
        grant: Option<NativeGrant>,
    },
    Control {
        owner: ClientId,
        request: yinz_types::update_client::NativeControl,
    },
}

#[derive(Clone, Debug)]
pub enum ScreenWork {
    Receipt {
        operation: String,
        source: ClientId,
        result: Arc<Completion<Result<Receipt, String>>>,
    },
    Project {
        receipt: Receipt,
        measurement: NativeMeasurement,
        permit: Arc<WritePermit>,
        result: Arc<Completion<Result<Baseline, ProjectionFailure>>>,
    },
}
