//! The driver owns callbacks. The ready queue holds only identities so an ordinary
//! hook or an earlier callback can still revoke a matched delivery.
use crate::{
    palette::{Invocation, Registry},
    protocol::{
        self,
        postcard::{CallbackSuccess, Request},
    },
    types::{
        data::EventType,
        pick::{PickCommand, PickOptions},
        units::FractionalSeconds,
    },
    v1::{Initialize, Operation, Role, Value, BUILTIN_PERMISSION_CANCELLATION},
    Actor, CommandType, Error, Event, Frame, Host, Json, Permission, PermissionStatus,
    PermissionType, PluginCommand as Command, TypedReply,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub(crate) const KEY: &str = "yinz.sdk.request";
const PREFIX: &str = "yinz.sdk:";
const MAX_READY: usize = 4096;

/// An opaque cancellation handle, valid only in its originating driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskId {
    driver: u64,
    serial: u64,
}

/// A synchronous failure while setting up a deferred wait.
#[derive(Debug)]
pub enum WaitSetupError {
    /// Validation, callback preparation, or event subscription failed.
    BeforeCommand(Error),
    /// The command that starts the wait failed during exchange or acknowledgement.
    Command(Error),
}

impl From<Error> for WaitSetupError {
    fn from(error: Error) -> Self {
        Self::BeforeCommand(error)
    }
}

impl From<WaitSetupError> for Error {
    fn from(error: WaitSetupError) -> Self {
        match error {
            WaitSetupError::BeforeCommand(error) | WaitSetupError::Command(error) => error,
        }
    }
}

impl std::fmt::Display for WaitSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeCommand(error) => write!(f, "prepare wait: {error}"),
            Self::Command(error) => write!(f, "start wait: {error}"),
        }
    }
}

impl std::error::Error for WaitSetupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeforeCommand(error) | Self::Command(error) => Some(error),
        }
    }
}

#[derive(Debug)]
pub struct CommandResult {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub context: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct WebResult {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub context: BTreeMap<String, String>,
}

type Action = Box<dyn FnOnce(&mut Host<'_>, Input) -> Result<(), Error>>;
enum Input {
    Wake,
    TimerFailed(Error),
    Run(CommandResult),
    Web(WebResult),
    Pick(Result<Option<String>, String>),
    Permission(Result<PermissionStatus, String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    Defer,
    Run,
    Web,
    Pick,
    Permission,
    Sleep {
        deadline: Instant,
        armed: bool,
        report_failure: bool,
    },
}

struct Task {
    actor: Actor,
    wait: Wait,
    action: Action,
    input: Option<Input>,
    cleanup: bool,
    frame: Option<Key>,
    palette: Option<std::rc::Rc<Invocation>>,
}

struct Interest {
    actor: Actor,
    explicit: bool,
    count: usize,
    // A host error may follow a set mutation. Only a confirmed state
    // can cover a new send, even when a previous waiter still exists.
    confirmed: Option<bool>,
    failed: bool,
}
impl Interest {
    fn new(actor: &Actor) -> Self {
        Self {
            actor: actor.clone(),
            explicit: false,
            count: 0,
            confirmed: Some(false),
            failed: false,
        }
    }
    fn wanted(&self) -> bool {
        self.explicit || self.count != 0
    }
}

const EVENTS: [EventType; 5] = [
    EventType::BeforeClose,
    EventType::RunCommandResult,
    EventType::WebRequestResult,
    EventType::PickResult,
    EventType::Timer,
];

pub(crate) struct Tasks {
    pub palette: Registry,
    pub(crate) driver: u64,
    prefix: String,
    serial: u64,
    job: Option<u64>,
    live: BTreeMap<u64, Task>,
    ready: VecDeque<u64>,
    deadlines: BTreeSet<(Instant, u64)>,
    parent: bool,
    interests: HashMap<EventType, Interest>,
    cancel_picks: Vec<(Actor, String)>,
    #[cfg(any(test, feature = "test-support"))]
    clock: Option<Instant>,
    frames: BTreeMap<Key, History>,
    publishing: Option<Key>,
    pub(crate) builtin_permission_cancellation: bool,
    pub diagnostic: Option<String>,
    /// The names of the events that did not decode, each logged once.
    skipped_events: BTreeSet<String>,
}

impl Tasks {
    pub fn new(init: &Initialize) -> Result<Self, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let driver = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::local("driver identities exhausted"))?;
        Ok(Self {
            palette: Registry::default(),
            driver,
            prefix: format!("{PREFIX}{}:", init.plugin.generation),
            parent: matches!(init.role, Role::Parent),
            serial: 0,
            job: None,
            live: BTreeMap::new(),
            ready: VecDeque::new(),
            deadlines: BTreeSet::new(),
            interests: HashMap::new(),
            cancel_picks: vec![],
            #[cfg(any(test, feature = "test-support"))]
            clock: None,
            frames: BTreeMap::new(),
            publishing: None,
            builtin_permission_cancellation: init.runner.as_str()
                == Some(BUILTIN_PERMISSION_CANCELLATION),
            diagnostic: None,
            skipped_events: BTreeSet::new(),
        })
    }
    // Worker replies are routed by generation. Publishing a worker's wait
    // interests would replace the headless parent's screen registration.
    fn subscription(&self, wait: Wait) -> Option<EventType> {
        if !self.parent {
            return None;
        }
        match wait {
            Wait::Run => Some(EventType::RunCommandResult),
            Wait::Web => Some(EventType::WebRequestResult),
            Wait::Pick => Some(EventType::PickResult),
            Wait::Sleep { .. } => Some(EventType::Timer),
            Wait::Defer | Wait::Permission => None,
        }
    }
    fn reserve(&mut self) -> Result<TaskId, Error> {
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or_else(|| Error::local("task identities exhausted"))?;
        Ok(TaskId {
            driver: self.driver,
            serial: self.serial,
        })
    }
    fn check(&self, id: TaskId) -> Result<u64, Error> {
        if id.driver != self.driver {
            return Err(Error::local("foreign task"));
        }
        Ok(id.serial)
    }
    pub(crate) fn token(&self, serial: u64) -> String {
        format!("{}{serial}", self.prefix)
    }
    fn lookup(&self, token: &str, wait: Wait) -> Option<u64> {
        let id = token.strip_prefix(&self.prefix)?.parse().ok()?;
        let task = self.live.get(&id)?;
        (task.wait == wait && self.token(id) == token).then_some(id)
    }
    fn queue(&mut self, id: u64, input: Input) {
        if let Some(task) = self.live.get_mut(&id) {
            task.input = Some(input);
            self.ready.push_back(id);
        }
    }
    fn take(&mut self, id: u64) -> Option<Task> {
        let task = self.live.remove(&id)?;
        if self.job == Some(id) {
            self.job = None;
        }
        if let Wait::Sleep { deadline, .. } = task.wait {
            self.deadlines.remove(&(deadline, id));
        }
        if let Some(event) = self.subscription(task.wait)
            && let Some(interest) = self.interests.get_mut(&event)
        {
            interest.count -= 1;
            interest.actor = task.actor.clone();
        }
        Some(task)
    }
    fn revoke(&mut self, id: u64) {
        if let Some(task) = self.take(id) {
            if let Some(request) = task.palette {
                request.discard(self);
            }
            if task.wait == Wait::Pick && task.input.is_none() {
                self.cancel_picks.push((task.actor, self.token(id)));
            }
            if let Some(key) = task.frame
                && let Some(history) = self.frames.get_mut(&key)
                && history.pending == Some(id)
            {
                history.pending = None;
            }
        }
    }
    fn is_fresh(&self, id: TaskId, before: u64, actor: &Actor) -> bool {
        self.check(id).is_ok()
            && id.serial > before
            && self
                .live
                .get(&id.serial)
                .is_some_and(|task| task.actor == *actor)
    }
    pub(crate) fn revoke_fresh_palette(&mut self, id: TaskId, before: u64, actor: &Actor) {
        if self.is_fresh(id, before, actor) && self.live[&id.serial].palette.is_none() {
            self.revoke(id.serial);
        }
    }
    // A rejected binding must not leave callbacks from this hook behind
    // or revoke an older task whose ID was accidentally returned.
    fn fresh(&mut self, id: TaskId, before: u64, actor: &Actor) -> Option<&mut Task> {
        if self.is_fresh(id, before, actor) {
            return self.live.get_mut(&id.serial);
        }
        let fresh: Vec<_> = self
            .live
            .range((
                std::ops::Bound::Excluded(before),
                std::ops::Bound::Unbounded,
            ))
            .map(|(&id, _)| id)
            .collect();
        for serial in fresh {
            self.revoke(serial);
        }
        None
    }

    pub(crate) fn release_palette(&mut self, actor: &Actor) {
        if let Some(i) = self.interests.get_mut(&EventType::BeforeClose) {
            i.count -= 1;
            i.actor = actor.clone();
        }
    }
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }
    pub(crate) fn bind_palette(
        &mut self,
        id: TaskId,
        before: u64,
        actor: &Actor,
        request: std::rc::Rc<Invocation>,
    ) -> Result<(), Error> {
        let task = self
            .fresh(id, before, actor)
            .ok_or_else(|| Error::local("expected fresh palette task"))?;
        task.palette = Some(request);
        Ok(())
    }
    pub(crate) fn revoke_palette(&mut self, id: TaskId) {
        self.revoke(id.serial);
    }
    pub fn finished(&self) -> bool {
        !self.live.values().any(|t| t.cleanup)
    }
    pub fn clear(&mut self) {
        self.palette = Registry::default();
        self.job = None;
        self.ready.clear();
        self.frames.clear();
        self.publishing = None;
        self.cancel_picks.clear();
        self.diagnostic = None;
        while let Some((&id, _)) = self.live.first_key_value() {
            self.take(id);
        }
    }
    fn report(&mut self, error: Error) {
        let message = self.diagnostic.get_or_insert_with(String::new);
        if message.len() < 1024 {
            if !message.is_empty() {
                message.push_str(", ");
            }
            let detail = error.to_string();
            let remaining = 1024usize.saturating_sub(message.len());
            message.push_str(&detail[..detail.floor_char_boundary(remaining.min(detail.len()))]);
            message.truncate(1024);
        }
    }
    pub fn begin(&mut self) {
        for i in self.interests.values_mut() {
            i.failed = false;
        }
    }
}

impl Host<'_> {
    /// All public command paths meet here, before projecting a typed reply.
    pub(crate) fn direct(
        &mut self,
        mut command: Request,
        permission: Option<String>,
    ) -> Result<CallbackSuccess, Error> {
        if permission.as_deref().is_some_and(|s| s.starts_with(PREFIX)) {
            return Err(Error::local("reserved permission id"));
        }
        let decoded;
        let check = match &command {
            Request::Typed(c) => Some(c.as_ref()),
            Request::Raw(value) => {
                let recognized = [
                    "Subscribe",
                    "Unsubscribe",
                    "RunCommand",
                    "WebRequest",
                    "Pick",
                ]
                .iter()
                .any(|tag| value.get(tag).is_some());
                decoded = recognized
                    .then(|| protocol::decode_command(value.clone()).ok())
                    .flatten();
                decoded.as_ref()
            },
        };
        let (subscribe, events) = match check {
            Some(Command::Subscribe(events)) => (true, events.clone()),
            Some(Command::Unsubscribe(events)) => (false, events.clone()),
            Some(
                Command::RunCommand(_, _, _, context, ..)
                | Command::WebRequest(_, _, _, _, context, ..),
            ) if context.contains_key(KEY) => return Err(Error::local("reserved request context")),
            Some(Command::Pick(PickCommand::Start { request_id, .. }))
                if request_id.starts_with(PREFIX) =>
            {
                return Err(Error::local("reserved picker id"))
            },
            _ => return self.wire.callback(self.actor, command, permission),
        };
        if !self.tasks.parent {
            return Err(Error::local(
                "workers cannot Subscribe or Unsubscribe. Manage subscriptions in the parent and use generation-tagged replies in the worker",
            ));
        }
        if let Request::Typed(c) = &mut command
            && let Command::Unsubscribe(list) = c.as_mut()
        {
            list.retain(|e| self.tasks.interests.get(e).is_none_or(|i| i.count == 0));
        }
        if !subscribe
            && let Request::Raw(value) = &mut command
            && let Some(list) = value["Unsubscribe"].as_array_mut()
        {
            // Filter the original list, including alternate representations
            // of unit variants understood by the command decoder.
            if events
                .iter()
                .any(|e| self.tasks.interests.get(e).is_some_and(|i| i.count > 0))
            {
                list.retain(|v| {
                    let Ok(Command::Unsubscribe(single)) =
                        protocol::decode_command(crate::json!({"Unsubscribe":[v]}))
                    else {
                        return true;
                    };
                    !single
                        .iter()
                        .any(|e| self.tasks.interests.get(e).is_some_and(|i| i.count > 0))
                });
            }
        }
        let result = self.wire.callback(self.actor, command, permission);
        for event in EVENTS.into_iter().filter(|e| events.contains(e)) {
            let i = self
                .tasks
                .interests
                .entry(event)
                .or_insert_with(|| Interest::new(self.actor));
            if result.is_ok() {
                i.explicit = subscribe;
                if subscribe || i.count == 0 {
                    i.confirmed = Some(subscribe);
                }
            } else if matches!(result, Err(Error::Host(_))) && (subscribe || i.count == 0) {
                i.confirmed = None;
                i.failed = true;
                i.actor = self.actor.clone();
            }
        }
        result
    }

    fn send(&mut self, actor: &Actor, command: Command) -> Result<(), Error> {
        let kind = CommandType::from(&command);
        let value = self.wire.callback(actor, command.into(), None)?;
        Self::ack(kind, value)
    }
    fn ack(kind: CommandType, value: CallbackSuccess) -> Result<(), Error> {
        let reply = value
            .typed(kind)
            .map_err(|e| Error::Reply(format!("{e:#}")))?;
        match (kind, reply) {
            (CommandType::Pick, TypedReply::Pick(None)) | (_, TypedReply::Unit(())) => Ok(()),
            _ => Err(Error::Reply("unexpected acknowledgement".into())),
        }
    }

    pub(crate) fn register_managed_palette(&mut self, command: Command) -> Result<(), Error> {
        let prepared = self.prepare_subscribed(command, None, Some(EventType::BeforeClose))?;
        Self::ack(CommandType::CommandPalette, self.wire.exchange(prepared)?)?;
        if let Some(i) = self.tasks.interests.get_mut(&EventType::BeforeClose) {
            i.count += 1;
        }
        Ok(())
    }
    fn membership(&mut self, event: EventType, actor: &Actor, wanted: bool) -> Result<(), Error> {
        let i = self
            .tasks
            .interests
            .entry(event)
            .or_insert_with(|| Interest::new(actor));
        if i.confirmed == Some(wanted) {
            return Ok(());
        }
        if i.failed {
            return Err(Error::local("subscription unconfirmed"));
        }
        if wanted {
            // Check the release paths before acquiring a temporary interest.
            // The actual release gets its own grant when the last wait ends.
            self.wire.prepare(
                actor,
                Command::Unsubscribe([event].into()).into(),
                None,
                false,
            )?;
        }
        let result = self.send(
            actor,
            if wanted {
                Command::Subscribe([event].into())
            } else {
                Command::Unsubscribe([event].into())
            },
        );
        if let Some(i) = self.tasks.interests.get_mut(&event) {
            i.actor = actor.clone();
            if result.is_ok() {
                i.confirmed = Some(wanted);
            } else if matches!(result, Err(Error::Host(_) | Error::Reply(_))) {
                i.confirmed = None;
                i.failed = true;
            }
        }
        result
    }
    fn register(&mut self, id: TaskId, wait: Wait, action: Action) -> TaskId {
        if let Some(e) = self.tasks.subscription(wait)
            && let Some(i) = self.tasks.interests.get_mut(&e)
        {
            i.count += 1;
        }
        if let Wait::Sleep { deadline, .. } = wait {
            self.tasks.deadlines.insert((deadline, id.serial));
        }
        self.tasks.live.insert(
            id.serial,
            Task {
                wait,
                action,
                actor: self.actor.clone(),
                cleanup: false,
                frame: None,
                input: None,
                palette: None,
            },
        );
        id
    }
    fn prepare_subscribed(
        &mut self,
        command: Command,
        permission: Option<String>,
        subscription: Option<EventType>,
    ) -> Result<crate::wire::Prepared, Error> {
        let subscribe = subscription.is_some_and(|e| {
            self.tasks
                .interests
                .get(&e)
                .is_none_or(|i| i.confirmed != Some(true))
        });
        let prepared = self
            .wire
            .prepare(self.actor, command.into(), permission, subscribe)?;
        if let Some(event) = subscription {
            self.membership(event, self.actor, true)?;
        }
        Ok(prepared)
    }
    fn start(
        &mut self,
        id: TaskId,
        wait: Wait,
        command: Command,
        action: Action,
    ) -> Result<TaskId, WaitSetupError> {
        let kind = CommandType::from(&command);
        let permission = (wait == Wait::Permission).then(|| self.tasks.token(id.serial));
        let prepared =
            self.prepare_subscribed(command, permission, self.tasks.subscription(wait))?;
        if let Err(err) = self
            .wire
            .exchange(prepared)
            .and_then(|value| Self::ack(kind, value))
        {
            if wait == Wait::Pick && matches!(err, Error::Host(_) | Error::Reply(_)) {
                self.tasks
                    .cancel_picks
                    .push((self.actor.clone(), self.tasks.token(id.serial)));
            }
            return Err(WaitSetupError::Command(err));
        }
        Ok(self.register(id, wait, action))
    }
    /// Run once after the hook and earlier ready callbacks in this turn.
    pub fn defer(
        &mut self,
        f: impl FnOnce(&mut Host<'_>) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, Error> {
        let id = self.tasks.reserve()?;
        self.register(id, Wait::Defer, Box::new(move |h, _| f(h)));
        self.tasks.queue(id.serial, Input::Wake);
        Ok(id)
    }
    /// Start a nonempty RunCommand and wait for its final result, ignoring output chunks.
    pub fn run_command(
        &mut self,
        mut command: Command,
        f: impl FnOnce(&mut Host<'_>, CommandResult) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, Error> {
        let Command::RunCommand(argv, _, _, context, ..) = &mut command else {
            return Err(Error::local("expected RunCommand"));
        };
        if argv.is_empty() {
            return Err(Error::local("empty RunCommand argv"));
        }
        let id = self.request_id(context)?;
        self.start(
            id,
            Wait::Run,
            command,
            Box::new(move |h, input| {
                let Input::Run(result) = input else {
                    return Err(Error::local("expected command result"));
                };
                f(h, result)
            }),
        )
        .map_err(Error::from)
    }
    /// Start a WebRequest. For a stream only the leading result completes the wait.
    pub fn web_request(
        &mut self,
        mut command: Command,
        f: impl FnOnce(&mut Host<'_>, WebResult) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, Error> {
        let Command::WebRequest(_, _, _, _, context, ..) = &mut command else {
            return Err(Error::local("expected WebRequest"));
        };
        let id = self.request_id(context)?;
        self.start(
            id,
            Wait::Web,
            command,
            Box::new(move |h, input| {
                let Input::Web(result) = input else {
                    return Err(Error::local("expected web result"));
                };
                f(h, result)
            }),
        )
        .map_err(Error::from)
    }
    fn request_id(&mut self, context: &mut BTreeMap<String, String>) -> Result<TaskId, Error> {
        if context.contains_key(KEY) {
            return Err(Error::local("reserved request context"));
        }
        let id = self.tasks.reserve()?;
        context.insert(KEY.into(), self.tasks.token(id.serial));
        Ok(id)
    }
    /// Start a picker without an automatic deadline. Any supplied timeout_ms
    /// is refused locally. The host only uses Cancel.timeout to select an
    /// error reason. Use [Self::cancel] to stop waiting explicitly.
    ///
    /// A pick bound to [Frame::Pending] survives resize. Save its result
    /// in plugin state before calling [Self::finish_frame] so a fresh render
    /// can use it if the original size has been superseded.
    pub fn pick(
        &mut self,
        options: PickOptions,
        f: impl FnOnce(&mut Host<'_>, Result<Option<String>, String>) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, Error> {
        if options.timeout_ms.is_some() {
            return Err(Error::local("unsupported PickOptions.timeout_ms"));
        }
        options.validate().map_err(Error::Local)?;
        let id = self.tasks.reserve()?;
        let request_id = self.tasks.token(id.serial);
        self.start(
            id,
            Wait::Pick,
            Command::Pick(PickCommand::Start {
                request_id,
                options,
            }),
            Box::new(move |h, input| {
                let Input::Pick(result) = input else {
                    return Err(Error::local("expected pick result"));
                };
                f(h, result)
            }),
        )
        .map_err(Error::from)
    }
    /// Wait for a private permission outcome. Ordinary broadcasts never complete it.
    pub fn wait_for_permissions(
        &mut self,
        permissions: Vec<PermissionType>,
        f: impl FnOnce(&mut Host<'_>, Result<PermissionStatus, String>) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, Error> {
        let id = self.tasks.reserve()?;
        self.start(
            id,
            Wait::Permission,
            Command::RequestPluginPermissions(permissions),
            Box::new(move |h, input| {
                let Input::Permission(result) = input else {
                    return Err(Error::local("expected permission outcome"));
                };
                f(h, result)
            }),
        )
        .map_err(Error::from)
    }
    /// Revoke a pending or queued callback. Already dispatched work may continue.
    /// Managed palette requests also resume and report cancellation to the screen.
    pub fn cancel(&mut self, id: TaskId) -> Result<(), Error> {
        let serial = self.tasks.check(id)?;
        if let Some(request) = self
            .tasks
            .live
            .get(&serial)
            .and_then(|task| task.palette.clone())
        {
            return request.cancel(self).and(self.flush_picks());
        }
        self.tasks.revoke(serial);
        self.flush_picks()
    }
    pub(crate) fn flush_picks(&mut self) -> Result<(), Error> {
        let mut result = Ok(());
        for (actor, request_id) in std::mem::take(&mut self.tasks.cancel_picks) {
            self.wire.check()?;
            let cancel = Command::Pick(PickCommand::Cancel {
                request_id,
                timeout: false,
            });
            result = result.and(self.send(&actor, cancel));
        }
        result
    }
    /// During unload or a marked callback, delay completion for a live
    /// command, web request or timer. Other wait kinds cannot hold grace.
    pub fn await_unload(&mut self, id: TaskId) -> Result<(), Error> {
        if !self.cleanup {
            return Err(Error::local("outside unload"));
        }
        let id = self.tasks.check(id)?;
        let task = self
            .tasks
            .live
            .get_mut(&id)
            .ok_or_else(|| Error::local("inactive task"))?;
        match task.wait {
            Wait::Run | Wait::Web | Wait::Sleep { .. } => task.cleanup = true,
            Wait::Pick => return Err(Error::local("picker cannot delay unload")),
            _ => {
                return Err(Error::local(
                    "only command, web and timer waits can delay unload",
                ))
            },
        }
        Ok(())
    }
}

// SetTimeout has no token. An earlier hint cannot consume another
// registration's confirmed sleep, even if both actors are identical.
fn seconds(duration: Duration) -> Result<FractionalSeconds, Error> {
    let mut value = duration.as_secs_f64();
    while Duration::try_from_secs_f64(value).map_err(Error::local)? < duration {
        value = value.next_up();
    }
    Ok(FractionalSeconds::new(value))
}

impl Tasks {
    fn now(&self) -> Instant {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(clock) = self.clock {
            return clock;
        }
        Instant::now()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn freeze(&mut self) {
        self.clock = Some(Instant::now());
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn advance(&mut self, by: Duration) -> Result<(), Error> {
        self.clock = Some(
            self.now()
                .checked_add(by)
                .ok_or_else(|| Error::local("clock overflow"))?,
        );
        Ok(())
    }
    fn head(&self) -> Option<(Instant, u64, bool)> {
        let &(deadline, id) = self.deadlines.first()?;
        let armed = matches!(self.live[&id].wait, Wait::Sleep { armed: true, .. });
        Some((deadline, id, armed))
    }
    fn timers(&mut self, skipped: bool) {
        let now = self.now();
        if skipped {
            // The host consumed this hint. Keep the due registrations in
            // deadline order, but require a new wake on the next acting turn.
            for &(_, id) in self.deadlines.range(..=(now, u64::MAX)) {
                if let Some(Task {
                    wait: Wait::Sleep { armed, .. },
                    ..
                }) = self.live.get_mut(&id)
                {
                    *armed = false;
                }
            }
            return;
        }
        // Remove due deadlines before guest entry. A new timer registered
        // by the hook can never piggyback on an already delivered hint.
        while let Some(&(deadline, id)) = self.deadlines.first()
            && deadline <= now
        {
            self.deadlines.pop_first();
            self.queue(id, Input::Wake);
        }
    }
    pub fn event(&mut self, actor: Option<&Actor>, e: &Event) {
        match e {
            Event::Timer(_) => self.timers(false),
            Event::RunCommandResult(exit_code, stdout, stderr, context) => {
                if let Some(id) = context
                    .get(KEY)
                    .and_then(|token| self.lookup(token, Wait::Run))
                {
                    self.queue(
                        id,
                        Input::Run(CommandResult {
                            exit_code: *exit_code,
                            stdout: stdout.clone(),
                            stderr: stderr.clone(),
                            context: context.clone(),
                        }),
                    );
                }
            },
            Event::WebRequestResult(status, headers, body, context) => {
                if let Some(id) = context
                    .get(KEY)
                    .and_then(|token| self.lookup(token, Wait::Web))
                {
                    self.queue(
                        id,
                        Input::Web(WebResult {
                            status: *status,
                            headers: headers.clone(),
                            body: body.clone(),
                            context: context.clone(),
                        }),
                    );
                }
            },
            Event::PickResult(result) => {
                if let Some(id) = self.lookup(&result.request_id, Wait::Pick)
                    && (self.live[&id].palette.is_none() || actor == Some(&self.live[&id].actor))
                {
                    self.queue(id, Input::Pick(result.result.clone()));
                }
            },
            _ => {},
        }
    }
    pub fn permission(&mut self, p: &Permission) {
        if let Some(id) = self.lookup(&p.id, Wait::Permission) {
            self.queue(id, Input::Permission(p.outcome.clone()));
        }
    }
    pub(crate) fn cancel_permission(&mut self, request: &str, actor: &Actor) {
        if let Some(id) = self.lookup(request, Wait::Permission)
            && self.live[&id].actor == *actor
        {
            self.revoke(id);
        }
    }
    fn skip_update(&mut self, actor: Option<&Actor>, event: &Event) {
        if matches!(event, Event::Timer(_)) {
            self.timers(true);
        } else {
            if matches!(event, Event::BeforeClose) {
                self.stop_palette();
            }
            self.event(actor, event);
        }
    }
    pub fn skip(&mut self, actor: Option<&Actor>, operation: Operation) {
        match operation {
            Operation::Update(update) => {
                if let Ok(event) = protocol::decode_event(update.event) {
                    self.skip_update(actor, &event);
                }
            },
            Operation::ParentUpdate { event } => self.skip_update(actor, &event),
            Operation::PermissionResult(p) => self.permission(&p),
            Operation::Unload => {
                self.stop_palette();
            },
            Operation::Palette(d) if self.palette.managed => {
                if let (Some(a), Ok(m)) = (actor, crate::palette::Message::try_from(d.message)) {
                    self.clean_palette(a, &m);
                }
            },
            Operation::RetireClient(r) => self.retire(&r.client),
            _ => {},
        }
        while let Some(id) = self.ready.pop_front() {
            self.revoke(id);
        }
    }
}

impl Host<'_> {
    /// Wait for a host Timer at or after the monotonic deadline. Even a
    /// zero duration needs an event. Ties follow registration order.
    pub fn sleep(
        &mut self,
        duration: Duration,
        f: impl FnOnce(&mut Host<'_>) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, Error> {
        self.start_sleep(duration, false, Box::new(move |h, _| f(h)))
            .map_err(Error::from)
    }

    /// Like [`Self::sleep`], with an outcome for an accepted wait. A setup
    /// failure returns a [`WaitSetupError`] without calling `f`. Its variant
    /// distinguishes preparation (including subscription) from the initial
    /// `SetTimeout` exchange. A recoverable rearm refusal calls `f` with the
    /// error under the initiating actor if no accepted wake is scheduled at or
    /// before the deadline. Cancellation revokes either queued outcome.
    /// Transport failure ends the exchange.
    pub fn sleep_with_result(
        &mut self,
        duration: Duration,
        f: impl FnOnce(&mut Host<'_>, Result<(), Error>) -> Result<(), Error> + 'static,
    ) -> Result<TaskId, WaitSetupError> {
        self.start_sleep(
            duration,
            true,
            Box::new(move |h, input| match input {
                Input::Wake => f(h, Ok(())),
                Input::TimerFailed(error) => f(h, Err(error)),
                _ => Err(Error::local("expected timer outcome")),
            }),
        )
    }

    fn start_sleep(
        &mut self,
        duration: Duration,
        report_failure: bool,
        action: Action,
    ) -> Result<TaskId, WaitSetupError> {
        let deadline = self
            .tasks
            .now()
            .checked_add(duration)
            .ok_or_else(|| Error::local("timer overflow"))?;
        let delay = seconds(duration)?;
        let id = self.tasks.reserve()?;
        let armed = self.tasks.head().is_none_or(|(head, ..)| deadline < head);
        let wait = Wait::Sleep {
            deadline,
            armed,
            report_failure,
        };
        if armed {
            self.start(id, wait, Command::SetTimeout(delay), action)
        } else {
            if let Some(event) = self.tasks.subscription(wait) {
                self.membership(event, self.actor, true)?;
            }
            Ok(self.register(id, wait, action))
        }
    }
    fn arm(&mut self, actor: &Actor, deadline: Instant) -> Result<(), Error> {
        let remaining = deadline.saturating_duration_since(self.tasks.now());
        self.send(actor, Command::SetTimeout(seconds(remaining)?))
    }
    fn rearm(&mut self) -> Result<(), Error> {
        if let Some((deadline, id, false)) = self.tasks.head() {
            let actor = self.tasks.live[&id].actor.clone();
            if let Err(e) = self.arm(&actor, deadline) {
                let recoverable = matches!(e, Error::Host(_) | Error::Reply(_));
                let next_wake = if recoverable {
                    self.tasks.deadlines.iter().find_map(|&(deadline, id)| {
                        matches!(self.tasks.live[&id].wait, Wait::Sleep { armed: true, .. })
                            .then_some(deadline)
                    })
                } else {
                    None
                };
                let unsupported: Vec<_> = self
                    .tasks
                    .deadlines
                    .iter()
                    .copied()
                    .take_while(|(deadline, _)| next_wake.is_none_or(|wake| *deadline < wake))
                    .filter_map(|key| match self.tasks.live[&key.1].wait {
                        Wait::Sleep {
                            armed: false,
                            report_failure,
                            ..
                        } => Some((key, report_failure)),
                        _ => None,
                    })
                    .collect();
                let mut unhandled = false;
                for ((deadline, id), report_failure) in unsupported {
                    if recoverable && report_failure {
                        self.tasks.deadlines.remove(&(deadline, id));
                        self.tasks.queue(id, Input::TimerFailed(e.clone()));
                    } else {
                        self.tasks.revoke(id);
                        unhandled = true;
                    }
                }
                return if unhandled { Err(e) } else { Ok(()) };
            }
            if let Some(Task {
                wait: Wait::Sleep { armed, .. },
                ..
            }) = self.tasks.live.get_mut(&id)
            {
                *armed = true;
            }
        }
        Ok(())
    }
    pub(crate) fn final_release(&mut self) -> Result<(), Error> {
        self.tasks.clear();
        // No new interest or per-request cancellation during terminal cleanup.
        self.tasks.interests.retain(|_, i| !i.explicit);
        self.reconcile()
    }
    fn reconcile(&mut self) -> Result<(), Error> {
        let mut result = self.flush_picks();
        self.wire.check()?;
        result = result.and(self.rearm());
        for e in EVENTS {
            self.wire.check()?;
            if let Some(i) = self.tasks.interests.get(&e)
                && !i.failed
                && i.confirmed != Some(i.wanted())
            {
                result = result.and(self.membership(e, &i.actor.clone(), i.wanted()));
            }
        }
        self.tasks
            .interests
            .retain(|_, i| i.wanted() || i.confirmed != Some(false));
        result
    }
}

// Ready text and successful completions stay provisional until the terminal
// has been encoded, written and flushed. A fallback is always a published frame.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Key(u32, Option<String>, usize, usize);
impl Key {
    fn new(actor: &Actor, rows: usize, columns: usize) -> Self {
        Self(actor.id, actor.generation.clone(), rows, columns)
    }
    fn belongs(&self, actor: &Actor) -> bool {
        self.0 == actor.id && self.1 == actor.generation
    }
}
#[derive(Default)]
struct History {
    accepted: Option<String>,
    pending: Option<u64>,
    candidate: Option<String>,
    reusable: bool,
    dirty: bool,
}
pub(crate) enum Rendered {
    Immediate(String),
    Cached(Key),
}
pub(crate) struct Completion {
    key: Key,
    text: Option<String>,
}

impl Tasks {
    fn invalidate(&mut self, key: &Key) {
        if let Some(history) = self.frames.get_mut(key) {
            history.candidate = None;
            history.reusable = false;
            history.dirty = true;
            if let Some(id) = history.pending.take() {
                self.revoke(id);
            }
        }
    }
    pub fn retire(&mut self, actor: &Actor) {
        let mut ids = Vec::new();
        // Builtins cancel by request because detached-owner work can share the actor.
        if !self.builtin_permission_cancellation {
            ids.extend(self.live.iter().filter_map(|(&id, task)| {
                (task.actor == *actor && task.wait == Wait::Permission).then_some(id)
            }));
        }
        self.frames.retain(|key, history| {
            if !key.belongs(actor) {
                return true;
            }
            ids.extend(history.pending);
            false
        });
        for id in ids {
            self.revoke(id);
        }
    }
    pub fn publish(&mut self) {
        if let Some(key) = self.publishing.take()
            && let Some(history) = self.frames.get_mut(&key)
            && let Some(text) = history.candidate.take()
        {
            history.accepted = Some(text);
        }
    }
    pub fn select(&mut self, key: Key) -> Value {
        let Some(history) = self.frames.get(&key) else {
            return Value::Unchanged;
        };
        if let Some(text) = &history.candidate {
            self.publishing = Some(key);
            return Value::Frame(text.clone());
        }
        history
            .accepted
            .clone()
            .map_or(Value::Unchanged, Value::Frame)
    }
    fn complete(
        &mut self,
        id: u64,
        wait: Wait,
        completion: Completion,
        result: &mut Result<(), Error>,
    ) -> Option<Key> {
        if let Some(history) = self.frames.get_mut(&completion.key)
            && history.pending == Some(id)
        {
            history.pending = None;
            if result.is_ok() {
                if let Some(text) = completion.text {
                    // A defer finishes in the Render that bound it. The hook
                    // may have invalidated the old frame before binding this
                    // one. Keep that refresh request for the next Render.
                    if wait == Wait::Defer || !history.dirty {
                        history.candidate = Some(text);
                        history.reusable = true;
                    }
                    return Some(completion.key);
                }
                *result = Err(Error::local("missing finish_frame"));
            }
        }
        None
    }
}

impl Host<'_> {
    /// Finish the frame bound to this callback, once. Returning Err discards it.
    pub fn finish_frame(&mut self, text: impl Into<String>) -> Result<(), Error> {
        let Some(completion) = &mut self.frame else {
            return Err(Error::local("outside frame callback"));
        };
        if completion.text.is_some() {
            return Err(Error::local("frame already finished"));
        }
        let text = text.into();
        if text.len() > self.wire.frame_limit() {
            return Err(Error::local("frame exceeds limit"));
        }
        completion.text = Some(text);
        Ok(())
    }
    /// Supersede this attachment's pending or completed frame at this size.
    pub fn invalidate_frame(&mut self, rows: usize, columns: usize) {
        self.tasks.invalidate(&Key::new(self.actor, rows, columns));
        self.request_render();
    }
    pub(crate) fn render(
        &mut self,
        plugin: &mut impl crate::Plugin,
        rows: usize,
        columns: usize,
    ) -> Rendered {
        let key = Key::new(self.actor, rows, columns);
        let obsolete: Vec<_> = self
            .tasks
            .frames
            .iter()
            .filter(|(k, v)| {
                k.belongs(self.actor)
                    && **k != key
                    && (v.pending.is_some() || v.candidate.is_some())
            })
            .map(|(k, v)| (k.clone(), v.pending))
            .collect();
        for (old, pending) in obsolete {
            if let Some(id) = pending
                && self
                    .tasks
                    .live
                    .get(&id)
                    .is_some_and(|t| t.wait == Wait::Pick)
            {
                // Keep the original picker binding and skip the hook until
                // it settles. Any cached size can be the host's next render,
                // so keep its fallback but require fresh text after the pick.
                for (size, history) in &mut self.tasks.frames {
                    if size.belongs(self.actor) {
                        history.dirty = true;
                    }
                }
                return Rendered::Cached(key);
            }
            self.tasks.invalidate(&old);
        }
        if let Some(history) = self.tasks.frames.get_mut(&key) {
            if history.pending.is_some() || (history.reusable && !history.dirty) {
                return Rendered::Cached(key);
            }
            history.dirty = false;
            history.candidate = None;
            history.reusable = false;
        }
        let before = self.tasks.serial;
        match plugin.render_frame(rows, columns, self) {
            Frame::Synchronous(text) => {
                self.tasks.frames.remove(&key);
                return Rendered::Immediate(text);
            },
            Frame::Ready(text) => {
                self.tasks.frames.entry(key.clone()).or_default().candidate = Some(text)
            },
            Frame::Pending(id) => {
                if let Some(task) = self.tasks.fresh(id, before, self.actor) {
                    task.frame = Some(key.clone());
                    self.tasks.frames.entry(key.clone()).or_default().pending = Some(id.serial);
                } else {
                    self.tasks
                        .report(Error::local("expected fresh render task"));
                }
            },
        }
        Rendered::Cached(key)
    }
    pub(crate) fn delivery(&mut self, op: Operation) -> Option<Event> {
        match op {
            Operation::ParentUpdate { event } | Operation::WorkerEvent { event } => Some(*event),
            Operation::Update(e) | Operation::Event(e) => self.known_event(e.event),
            _ => unreachable!("expected an event delivery"),
        }
    }
    /// Decode an event. A later host can send one that this SDK does not know, which is skipped:
    /// the call around it is valid, and the plugin goes on with the next one.
    pub(crate) fn known_event(&mut self, event: Json) -> Option<Event> {
        let name = match &event {
            Json::String(name) => name.clone(),
            Json::Object(fields) => fields.keys().next().cloned().unwrap_or_default(),
            _ => String::new(),
        };
        #[cfg(all(
            feature = "test-support",
            any(target_os = "linux", target_os = "macos")
        ))]
        let _decode = crate::delivery_probe::time(crate::delivery_probe::Phase::Codec);
        match protocol::decode_event_lenient(event) {
            Ok(event) => Some(event),
            Err(error) => {
                if self.tasks.skipped_events.insert(name.clone()) {
                    // The reason can list every event that this SDK knows.
                    let reason = format!("{error:#}");
                    self.log(&format!(
                        "skipped the event {name:?}, which this SDK cannot read: {reason:.256} \
                         (further skips of this event are not logged)"
                    ));
                }
                None
            },
        }
    }

    pub(crate) fn worker_turn(
        &mut self,
        worker: &mut dyn crate::Worker,
        op: Operation,
    ) -> Result<bool, String> {
        match op {
            Operation::Message(message) => {
                if self.tasks.job.is_some() {
                    return Err("worker already busy".into());
                }
                let before = self.tasks.serial;
                match worker.message(&message.name, &message.payload, self) {
                    Ok(crate::Job::Complete) => {},
                    Ok(crate::Job::Pending(id)) => {
                        if self.tasks.fresh(id, before, self.actor).is_some() {
                            self.tasks.job = Some(id.serial);
                        } else {
                            self.tasks
                                .report(Error::local("expected fresh worker task"));
                        }
                    },
                    Err(error) => self.tasks.report(error),
                }
            },
            Operation::Event(_) | Operation::WorkerEvent { .. } => {
                let Some(event) = self.delivery(op) else {
                    return Ok(self.tasks.job.is_some());
                };
                self.tasks.event(Some(self.actor), &event);
                worker.event(event, self);
            },
            Operation::PermissionResult(permission) => self.tasks.permission(&permission),
            Operation::Tick => {},
            _ => return Err("unsupported worker operation".into()),
        }
        if let Err(error) = self.drain() {
            self.tasks.report(error);
        }
        self.wire.check().map_err(|e| e.to_string())?;
        // A failed terminal retires the worker. Consume recoverable errors now
        // so the next queued message cannot be skipped by parent error handling.
        if let Some(message) = self.tasks.diagnostic.take() {
            self.log(&message);
        }
        Ok(self.tasks.job.is_some())
    }

    pub(crate) fn drain(&mut self) -> Result<bool, Error> {
        let mut remaining = MAX_READY;
        let mut settled = false;
        let mut independent_redraw = false;
        let mut refreshed = BTreeSet::new();
        let mut reconciliation = Ok(());
        loop {
            let Some(id) = self.tasks.ready.pop_front() else {
                reconciliation = reconciliation.and(self.reconcile());
                if self.tasks.ready.is_empty() {
                    break;
                }
                continue;
            };
            self.wire.check()?;
            // Revoked IDs can trail the last permitted callback in the FIFO.
            if remaining == 0 && self.tasks.live.contains_key(&id) {
                self.tasks
                    .report(Error::local("ready callback limit exceeded"));
                self.tasks.revoke(id);
                while let Some(id) = self.tasks.ready.pop_front() {
                    self.tasks.revoke(id);
                }
                continue;
            }
            let Some(task) = self.tasks.take(id) else {
                continue;
            };
            let Some(input) = task.input else {
                continue;
            };
            if let Some(key) = &task.frame
                && self.tasks.frames.get(key).and_then(|h| h.pending) != Some(id)
            {
                continue;
            }
            remaining -= 1;
            let mut scoped = Host {
                actor: &task.actor,
                context: self.context,
                wire: self.wire,
                display: self.display,
                log: self.log,
                tasks: self.tasks,
                cleanup: task.cleanup,
                redraw: false,
                frame: task.frame.map(|key| Completion { key, text: None }),
            };
            if let Some(request) = &task.palette {
                request.begin(scoped.tasks);
            }
            let mut result = (task.action)(&mut scoped, input);
            if let Some(request) = task.palette {
                result = request.after_callback(&mut scoped, result);
            }
            self.redraw |= scoped.redraw;
            if let Some(completion) = scoped.frame {
                if let Some(key) = self.tasks.complete(id, task.wait, completion, &mut result) {
                    settled = true;
                    if independent_redraw {
                        refreshed.insert(key);
                    }
                }
            } else if scoped.redraw {
                // Only completions after the latest independent change can
                // satisfy it, even when one Timer delivers all the callbacks.
                independent_redraw = true;
                refreshed.clear();
            }
            if let Err(error) = result {
                self.tasks.report(error);
            }
        }
        // Coalesce the ordinary hook's settlement redraw across shared recipients.
        // Keep earlier demand even for keys that just settled.
        if independent_redraw || (self.redraw && !settled) {
            for (key, history) in &mut self.tasks.frames {
                history.dirty |= !refreshed.contains(key);
            }
        }
        if let Err(error) = reconciliation {
            // Never replace a continuation's successful settling terminal
            // with a second failure while releasing its subscription.
            if self.tasks.diagnostic.is_some() {
                self.tasks.report(error);
            } else {
                return Err(error);
            }
        }
        Ok(settled)
    }
}

#[cfg(test)]
impl Tasks {
    pub fn counts(&self) -> (usize, usize, usize, usize, usize) {
        assert_eq!(
            self.deadlines.len(),
            self.live
                .values()
                .filter(|t| matches!(t.wait, Wait::Sleep { .. }) && t.input.is_none())
                .count()
        );
        (
            self.live.len(),
            self.ready.len(),
            self.interests.len(),
            self.live
                .values()
                .filter(|t| matches!(t.wait, Wait::Sleep { armed: true, .. }))
                .count(),
            self.live.values().filter(|t| t.cleanup).count(),
        )
    }
    pub fn storage(&self) -> (usize, usize) {
        (
            self.frames.len(),
            self.frames
                .values()
                .flat_map(|h| [&h.accepted, &h.candidate])
                .flatten()
                .map(String::len)
                .sum(),
        )
    }
}
