//! Drive the same framed dispatcher in memory. Use [Host::output](crate::Host::output)
//! to inspect display bytes here. Process-wide print macros still go to
//! the test process.
//!
//! The clock starts frozen. [Harness::advance] changes monotonic time only.
//! For a parent's first sleep without an existing Timer subscription, script
//! `Subscribe` and `SetTimeout` with [Harness::expect]. Advance to the deadline
//! and deliver [Event::Timer] with [Harness::update]. Expect `Unsubscribe`
//! when the last timer settles without explicit interest. For command results,
//! echo the context or ID from [Harness::commands]. A parent callback error
//! appears on the next delivery, so include that grant in a negative test.
//!
//! To test a worker, set [v1::Initialize::role] to [v1::Role::Worker]
//! and use a distinct plugin generation for each harness. Use [Harness::call]
//! with [Operation::Message] only while the last terminal is idle. Deliver
//! [Operation::Event] with [protocol::encode_event] in place of the parent's
//! [Harness::update]. Check [Finished::busy] and [Finished::diagnostics]
//! on that turn. The harness never sends a tick or forwards a post for you.
//!
//! A worker's first sleep needs only a `SetTimeout` acknowledgement. Advance
//! the clock, then deliver the timer to the worker to run its callback.
//!
//! ```
//! use std::time::Duration;
//! use yinz_plugin_sdk::{*, testing::{Harness, parent}, types::units::FractionalSeconds};
//!
//! struct Parent;
//! struct Sleeper;
//! impl Plugin for Parent {
//!     fn register_workers(workers: &mut Workers) -> Result<(), Error> {
//!         workers.register("delay", || Sleeper)
//!     }
//! }
//! impl Worker for Sleeper {
//!     fn message(&mut self, _: &str, _: &str, host: &mut Host<'_>) -> Result<Job, Error> {
//!         host.sleep(Duration::from_secs(1), |_| Ok(())).map(Job::Pending)
//!     }
//! }
//! let mut init = parent();
//! init.role = v1::Role::Worker(v1::Worker { name: "delay".into() });
//! let mut worker = Harness::start(Parent, init)?;
//! let actor = Actor { id: 1, generation: None };
//! let delay = FractionalSeconds::new(1.0);
//! worker.expect(PluginCommand::SetTimeout(delay), TypedReply::Unit(()))?;
//! let job = v1::Message { name: "start".into(), payload: String::new() };
//! let pending = worker.call(Some(actor.clone()), v1::Operation::Message(job))?;
//! assert_eq!(pending.busy, Some(true));
//! worker.advance(Duration::from_secs(1))?;
//! let event = protocol::encode_event(&Event::Timer(delay)).unwrap();
//! let done = worker.call(Some(actor), v1::Operation::Event(v1::Event { event }))?;
//! assert_eq!(done.busy, Some(false));
//! assert_eq!(done.diagnostics, v1::Port::default());
//! worker.verify()?;
//! # Ok::<(), Error>(())
//! ```
//!
//! A delivered turn returns a [Finished] even when the hook panics. Use
//! `?` on each delivery and finish a positive test with [Harness::verify]
//! to check every result and the script. For an expected failure, assert
//! on [Finished::value] directly and check the script with [Harness::verify_script].
//!
//! ```
//! use yinz_plugin_sdk::{*, testing::{Harness, parent}};
//!
//! struct Keys;
//! impl Plugin for Keys {
//!     fn update(&mut self, _: Event, host: &mut Host<'_>) -> bool {
//!         host.command(PluginCommand::Write(vec![255])).unwrap();
//!         assert_eq!(host.actor().id, 4, "unexpected client");
//!         true
//!     }
//! }
//! let mut test = Harness::start(Keys, parent())?;
//! test.expect(PluginCommand::Write(vec![255]), TypedReply::Unit(()))?;
//! let actor = Actor { id: 4, generation: None };
//! let result = test.update(actor.clone(), Event::InputReceived)?;
//! assert_eq!(result.value, Ok(v1::Value::Unit));
//! assert!(result.render_requested);
//! assert_eq!(test.commands()[0].call.actor, Some(Some(actor)));
//! test.verify()?;
//!
//! // Deliberately fail the hook after it consumes the scripted reply.
//! test.expect(PluginCommand::Write(vec![255]), TypedReply::Unit(()))?;
//! let other = Actor { id: 5, generation: None };
//! let failed = test.update(other, Event::InputReceived)?;
//! assert!(failed.value.unwrap_err().contains("unexpected client"));
//! assert!(test.verify().is_err());
//! test.verify_script()?;
//! # Ok::<(), Error>(())
//! ```

use crate::{
    capture::Buffer,
    deferred::KEY,
    dispatch::Driver,
    json,
    palette::{self, Context, Scope, Values},
    protocol,
    v1::{
        self, Call, Entry, Finished, Group, HostMessage, Initialize, Operation, Ready,
        RunnerMessage, CODEC,
    },
    wire::Transport,
    Actor, CommandType, Error, Event, Json, PipeMessage, Plugin, PluginCommand, TypedReply,
};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read, Write},
};

/// A starting point for an exec parent. Customize before starting the harness.
pub fn parent() -> Initialize {
    Initialize {
        exchange_id: 2,
        plugin: v1::Plugin {
            id: 1,
            generation: 1,
            location: v1::RunPluginLocation::File("/plugin".into()),
        },
        role: v1::Role::Parent,
        root: "/".into(),
        entry: None,
        server: v1::ServerMetadata {
            binary: "yinz".into(),
            session: None,
            incarnation: None,
        },
        runner: Json::Null,
    }
}

#[derive(Debug)]
pub struct Recorded {
    pub generation: u64,
    pub call: v1::HostCall,
    /// None for commands unknown to this protocol revision.
    pub decoded: Option<PluginCommand>,
}

enum ExpectedCommand {
    Exact(Json),
    Subscription(Box<PluginCommand>),
}

impl ExpectedCommand {
    /// Event sets have no order, so subscriptions cannot match by their JSON.
    fn typed(command: PluginCommand) -> Result<Self, Error> {
        Ok(match command {
            PluginCommand::Subscribe(_) | PluginCommand::Unsubscribe(_) => {
                Self::Subscription(Box::new(command))
            },
            _ => Self::Exact(protocol::encode_command(command).map_err(Error::local)?),
        })
    }

    fn matches(&self, actual: &Recorded) -> bool {
        match self {
            Self::Exact(json) => actual.call.command == *json,
            Self::Subscription(command) => actual.decoded.as_ref() == Some(command.as_ref()),
        }
    }

    fn into_kind(self) -> Option<CommandType> {
        match self {
            Self::Exact(json) => protocol::decode_command(json)
                .ok()
                .as_ref()
                .map(CommandType::from),
            Self::Subscription(command) => Some(CommandType::from(command.as_ref())),
        }
    }
}

// Raw tags and decoder errors can contain arbitrary plugin data.
fn kind_name(kind: Option<CommandType>) -> String {
    kind.map_or_else(|| "unknown raw command".into(), |kind| kind.to_string())
}

/// Drive a plugin against a strict command script. Script errors number calls
/// from one across all turns in [Self::commands]. A mismatch or missing
/// expectation ends the exchange. Later turns and [Self::verify_script] report
/// the same error. [Self::verify] gives earlier failed hook results priority.
pub struct Harness<P> {
    pub(crate) driver: Driver<P, Memory>,
}
impl<P: Plugin> Harness<P> {
    pub fn start(plugin: P, init: Initialize) -> Result<Self, Error> {
        let io = Memory::new(init)?;
        let mut driver = Driver::start(plugin, io)?;
        driver.tasks.freeze();
        Ok(Self { driver })
    }
    /// Supply a stateful test host for commands after any queued expectations.
    pub fn respond_with(
        &mut self,
        respond: impl FnMut(&PluginCommand) -> Result<Json, String> + 'static,
    ) {
        self.driver.wire.io.respond = Some(Box::new(respond));
    }
    /// The Harness clock starts frozen. Advancing it never runs callbacks.
    /// Deliver a Timer update explicitly to wake due waits.
    pub fn advance(&mut self, by: std::time::Duration) -> Result<(), Error> {
        self.driver.tasks.advance(by)
    }
    pub fn ready(&self) -> &Ready {
        self.driver.wire.session.ready()
    }
    pub fn plugin(&self) -> &P {
        &self.driver.plugin
    }
    pub fn commands(&self) -> &[Recorded] {
        &self.driver.wire.io.commands
    }
    /// Includes the initialization terminal.
    pub fn terminals(&self) -> &[Finished] {
        &self.driver.wire.io.terminals
    }

    /// Queue a command that the host refuses with `diagnostic`. Commands match as in
    /// [Self::expect].
    pub fn expect_refused(
        &mut self,
        command: PluginCommand,
        diagnostic: &str,
    ) -> Result<(), Error> {
        let expected = ExpectedCommand::typed(command)?;
        let script = &mut self.driver.wire.io.script;
        script.push_back((expected, Err(diagnostic.to_owned())));
        Ok(())
    }

    /// Queue a command and a matching typed success. Subscribe and Unsubscribe
    /// compare event sets by membership. Other commands match their exact JSON.
    pub fn expect(&mut self, command: PluginCommand, reply: TypedReply) -> Result<(), Error> {
        let kind = CommandType::from(&command);
        let expected = ExpectedCommand::typed(command)?;
        let reply = protocol::encode_typed_reply(&kind, reply).map_err(Error::local)?;
        self.driver.wire.io.script.push_back((expected, Ok(reply)));
        Ok(())
    }

    /// Expect a deferred RunCommand with ordinary arguments and context.
    /// Adds the SDK's reserved context and scripts a unit acknowledgement.
    /// An invalid command, reserved context key or zero serial leaves the script unchanged.
    ///
    /// A fresh harness starts at serial 1. Each SDK task reservation advances
    /// the serial, including other kinds of tasks and attempts that reserve
    /// before a host acknowledgement fails. This helper only queues a reply.
    ///
    /// For two command waits on a fresh parent, first expect a unit reply to
    /// Subscribe(RunCommandResult) if membership is unconfirmed. Then expect
    /// the two commands with serials 1 and 2. After each run, echo its full
    /// context from [Recorded::decoded] in the corresponding result event.
    /// Script any Unsubscribe separately when the last interest is released.
    pub fn expect_run_command(
        &mut self,
        mut command: PluginCommand,
        task_serial: u64,
    ) -> Result<(), Error> {
        let PluginCommand::RunCommand(argv, _, _, context, ..) = &mut command else {
            return Err(Error::local("expected RunCommand"));
        };
        if argv.is_empty() {
            return Err(Error::local("empty RunCommand argv"));
        }
        if context.contains_key(KEY) {
            return Err(Error::local("reserved request context"));
        }
        if task_serial == 0 {
            return Err(Error::local("expected a positive task serial"));
        }
        context.insert(KEY.into(), self.driver.tasks.token(task_serial));
        self.expect(command, TypedReply::Unit(()))
    }
    /// Match exact command JSON, including array order, and return a bare
    /// success or host diagnostic.
    pub fn expect_raw(&mut self, command: Json, reply: Result<Json, String>) {
        let expected = ExpectedCommand::Exact(command);
        self.driver.wire.io.script.push_back((expected, reply));
    }
    /// Check every recorded result and the command script. The first failed
    /// [Finished::value] reports its exchange ID and diagnostic, even if a
    /// later turn succeeded. Use [Self::verify_script] after asserting an
    /// expected failure.
    pub fn verify(&self) -> Result<(), Error> {
        for terminal in self.terminals() {
            if let Err(reason) = &terminal.value {
                return Err(Error::local(format!(
                    "exchange {} failed: {reason}",
                    terminal.exchange_id
                )));
            }
        }
        self.verify_script()
    }

    /// Check for a broken exchange or unused replies. This accepts failed
    /// [Finished::value] results, including caught hook panics.
    pub fn verify_script(&self) -> Result<(), Error> {
        let io = &self.driver.wire.io;
        io.check_turn()?;
        if !io.script.is_empty() {
            return Err(Error::local(format!(
                "{} unused scripted replies",
                io.script.len()
            )));
        }
        Ok(())
    }

    /// Run the plugin's registration hook and return the acknowledged registration.
    pub fn register_provider(&mut self, actor: Actor, id: &str) -> Result<String, Error> {
        let terminal = self.load(actor, BTreeMap::new(), false)?;
        terminal.value.map_err(|e| Error::local(format!("{e:?}")))?;
        self.driver
            .tasks
            .palette
            .registration(id)
            .ok_or_else(|| Error::local("missing palette registration"))
    }
    pub fn palette(&mut self, actor: Actor, message: palette::Message) -> Result<Finished, Error> {
        self.call(
            Some(actor),
            Operation::Palette(v1::Delivery {
                message: crate::json!(message),
            }),
        )
    }
    pub fn discover(
        &mut self,
        actor: Actor,
        scope: Scope,
        context: Context,
        query: &str,
        source: Option<String>,
    ) -> Result<Finished, Error> {
        self.palette(
            actor,
            palette::Message::Discover {
                scope,
                context,
                query: query.into(),
                source,
            },
        )
    }
    pub fn execute(
        &mut self,
        actor: Actor,
        scope: Scope,
        context: Context,
        handle: String,
        values: Option<Values>,
    ) -> Result<Finished, Error> {
        self.palette(
            actor,
            palette::Message::Execute {
                scope,
                context,
                handle,
                values,
            },
        )
    }
    fn recorded_handle(&self, index: usize, id: Option<&str>) -> Result<String, Error> {
        use palette::{Command, Reply, View};
        let reply = self.commands().get(index).and_then(|r| r.decoded.as_ref());
        let Some(PluginCommand::CommandPalette(Command::Reply {
            result: Ok(reply), ..
        })) = reply
        else {
            return Err(Error::local("expected recorded palette reply"));
        };
        let actions = match reply {
            Reply::Actions { actions } => actions,
            Reply::View { view }
            | Reply::Complete {
                view: Some(view), ..
            }
            | Reply::Return {
                view: Some(view), ..
            } => match view {
                View::Form { handle, .. } if id.is_none() => return Ok(handle.clone()),
                View::Form { actions, .. } | View::Actions { actions, .. } => actions,
                _ => return Err(Error::local("expected interactive view")),
            },
            _ => return Err(Error::local("expected palette actions or view")),
        };
        actions
            .iter()
            .find(|a| Some(a.id.as_str()) == id)
            .map(|a| a.handle.clone())
            .ok_or_else(|| Error::local("missing palette handle"))
    }
    /// Choose by action ID from a zero-based command index in [Self::commands].
    pub fn choose(
        &mut self,
        actor: Actor,
        scope: Scope,
        context: Context,
        index: usize,
        id: &str,
        values: Option<Values>,
    ) -> Result<Finished, Error> {
        self.execute(
            actor,
            scope,
            context,
            self.recorded_handle(index, Some(id))?,
            values,
        )
    }
    /// Submit the form recorded at a zero-based command index.
    pub fn submit(
        &mut self,
        actor: Actor,
        scope: Scope,
        context: Context,
        index: usize,
        values: Values,
    ) -> Result<Finished, Error> {
        self.execute(
            actor,
            scope,
            context,
            self.recorded_handle(index, None)?,
            Some(values),
        )
    }

    /// Load with an explicit configuration and initial redraw request.
    /// Check [Finished::value] or [Self::verify] for hook success.
    pub fn load(
        &mut self,
        actor: Actor,
        configuration: BTreeMap<String, String>,
        initial_render: bool,
    ) -> Result<Finished, Error> {
        self.call(
            Some(actor),
            Operation::Load(v1::Load {
                configuration: json!(configuration),
                initial_render,
            }),
        )
    }

    /// Deliver a typed event. `Ok` means the exchange completed. Check
    /// [Finished::value] or call [Self::verify] to catch a failed update.
    pub fn update(&mut self, actor: Actor, event: Event) -> Result<Finished, Error> {
        let event = protocol::encode_event(&event).map_err(Error::local)?;
        self.call(Some(actor), Operation::Update(v1::Event { event }))
    }

    /// Deliver a typed pipe message. Check [Finished::value] or [Self::verify]
    /// for hook success.
    pub fn pipe(&mut self, actor: Actor, message: PipeMessage) -> Result<Finished, Error> {
        let message = json!(message);
        self.call(Some(actor), Operation::Pipe(v1::Delivery { message }))
    }

    /// Deliver a render request. Read the frame or hook error in [Finished::value].
    pub fn render(&mut self, actor: Actor, rows: usize, columns: usize) -> Result<Finished, Error> {
        self.call(Some(actor), Operation::Render(v1::Render { rows, columns }))
    }

    /// Start a new group with this operation. `Ok` means the exchange completed.
    /// Check [Finished::value] or call [Self::verify] for operation success.
    pub fn call(&mut self, actor: Option<Actor>, operation: Operation) -> Result<Finished, Error> {
        self.turn(actor, operation, Entry::Enter, Group::Start)
    }

    /// Deliver an operation with explicit entry and group settings. `Ok` means
    /// the exchange completed. A rejected operation or caught hook panic is
    /// recorded in [Finished::value] and fails [Self::verify].
    pub fn turn(
        &mut self,
        actor: Option<Actor>,
        operation: Operation,
        entry: Entry,
        group: Group,
    ) -> Result<Finished, Error> {
        let wire = &mut self.driver.wire;
        wire.io.check_turn()?;
        let call = Call {
            exchange_id: wire.session.next_id().map_err(Error::wire)?,
            generation: self.driver.init.plugin.generation,
            actor,
            entry,
            group,
            operation,
        };
        wire.io.queue(HostMessage::Call(call))?;
        wire.io.failure = Some(TurnFailure::Incomplete);
        if !self.driver.step()? {
            return Err(Error::wire("missing call"));
        }
        self.driver.wire.io.failure = None;
        self.terminals()
            .last()
            .cloned()
            .ok_or_else(|| Error::wire("missing terminal"))
    }
}

enum TurnFailure {
    Incomplete,
    Script(String),
}

type Responder = Box<dyn FnMut(&PluginCommand) -> Result<Json, String>>;
pub(crate) struct Memory {
    input: VecDeque<u8>,
    output: Vec<u8>,
    init: Initialize,
    respond: Option<Responder>,
    script: VecDeque<(ExpectedCommand, Result<Json, String>)>,
    commands: Vec<Recorded>,
    terminals: Vec<Finished>,
    failure: Option<TurnFailure>,
}
impl Memory {
    fn new(init: Initialize) -> Result<Self, Error> {
        let mut io = Self {
            input: VecDeque::new(),
            output: vec![],
            init,
            respond: None,
            script: VecDeque::new(),
            commands: vec![],
            terminals: vec![],
            failure: None,
        };
        io.queue(HostMessage::Hello(v1::Hello::default()))?;
        Ok(io)
    }
    fn check_turn(&self) -> Result<(), Error> {
        match &self.failure {
            None => Ok(()),
            Some(TurnFailure::Incomplete) => Err(Error::wire("failed harness turn")),
            Some(TurnFailure::Script(message)) => Err(Error::Wire(message.clone())),
        }
    }

    fn script_error(&mut self, expected: Option<ExpectedCommand>) -> io::Error {
        let ordinal = self.commands.len();
        let actual = self
            .commands
            .last()
            .and_then(|r| r.decoded.as_ref())
            .map(CommandType::from);
        let message = if let Some(expected) = expected {
            let expected = expected.into_kind();
            let detail = if expected.is_some() && expected == actual {
                ", arguments differ"
            } else {
                ""
            };
            format!(
                "scripted command mismatch at command #{ordinal}, expected {}, actual {}{detail}",
                kind_name(expected),
                kind_name(actual)
            )
        } else {
            format!(
                "unscripted command #{ordinal}, actual {}, no expectation",
                kind_name(actual)
            )
        };
        self.failure = Some(TurnFailure::Script(message.clone()));
        io::Error::other(message)
    }

    fn queue(&mut self, message: HostMessage) -> Result<(), Error> {
        self.input
            .extend(CODEC.encode_json(&message).map_err(Error::local)?);
        Ok(())
    }
}
impl Transport for Memory {
    type Output = Buffer;
    fn capture(&self, limit: usize) -> io::Result<Buffer> {
        Ok(Buffer::new(limit))
    }
    fn boundary(&mut self) -> io::Result<()> {
        if !self.input.is_empty() {
            return Err(io::Error::other("surplus input"));
        }
        Ok(())
    }
}
impl Read for Memory {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.input.read(b)
    }
}
impl Write for Memory {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.output.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut bytes = self.output.as_slice();
        let message = CODEC.read_json(&mut bytes).map_err(io::Error::other)?;
        if !bytes.is_empty() {
            return Err(io::Error::other("extra runner frame"));
        }
        self.output.clear();
        let response = match message {
            RunnerMessage::Ready(_) => HostMessage::Initialize(self.init.clone()),
            RunnerMessage::Finished(f) => {
                self.terminals.push(f);
                return Ok(());
            },
            RunnerMessage::HostCall(call) => {
                let exchange_id = call.exchange_id;
                let decoded = protocol::decode_command(call.command.clone()).ok();
                self.commands.push(Recorded {
                    generation: self.init.plugin.generation,
                    call,
                    decoded,
                });
                let reply = if let Some((expected, reply)) = self.script.pop_front() {
                    if !self.commands.last().is_some_and(|r| expected.matches(r)) {
                        return Err(self.script_error(Some(expected)));
                    }
                    reply
                } else if let Some(respond) = &mut self.respond
                    && let Some(command) = self.commands.last().and_then(|r| r.decoded.as_ref())
                {
                    respond(command)
                } else {
                    return Err(self.script_error(None));
                };
                let next_id = exchange_id
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("grant exhausted"))?;
                HostMessage::HostReply(v1::HostReply {
                    exchange_id,
                    next_id,
                    reply,
                })
            },
        };
        self.queue(response).map_err(io::Error::other)
    }
}
#[cfg(test)]
#[path = "unit/testing.rs"]
mod tests;
