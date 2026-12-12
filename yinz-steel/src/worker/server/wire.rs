use super::super::compat::{self, control, Native};
use super::*;
use anyhow::{bail, ensure};
use yinz_plugin_protocol::v1 as v;

/// Standard input has exactly one reader. Never hide pipelined bytes in a BufReader.
pub(super) fn input() -> impl Read {
    struct Input;
    impl Read for Input {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            // SAFETY: stdin is borrowed, and buf is writable for its full length.
            let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        }
    }
    Input
}

pub(super) fn boundary() -> Result<()> {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    for _ in 0..16 {
        // SAFETY: fd points to one live poll descriptor.
        let n = unsafe { libc::poll(&mut fd, 1, 0) };
        if n == 0 {
            return Ok(());
        }
        if n > 0 {
            bail!("unexpected input at runner boundary")
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error).context("poll host input");
        }
    }
    bail!("interrupted checking host input")
}

pub(in crate::worker) struct Wire {
    pub(super) limits: compat::Limits,
    pub(super) session: v::Session,
    native: bool,
    init: bool,
    names: bool,
    bind: Option<String>,
    eval: Option<v::Capture>,
    fatal: Option<anyhow::Error>,
}
impl Wire {
    pub(super) fn start(limits: compat::Limits) -> Result<Self> {
        let v::HostMessage::Hello(hello) = limits
            .codec()
            .read_json(&mut input())
            .context("read Hello")?
        else {
            bail!("expected Hello")
        };
        boundary()?;
        let ready = v::Ready::steel(hello.validate()?);
        Self::new(limits, hello, ready)
    }
    pub(super) fn new(limits: compat::Limits, hello: v::Hello, ready: v::Ready) -> Result<Self> {
        Ok(Self {
            limits,
            native: hello.validate()?,
            session: v::Session::negotiate(&hello, ready)?,
            init: false,
            names: false,
            bind: None,
            eval: None,
            fatal: None,
        })
    }
    pub(super) fn ready(&self, io: &impl FrameIo) -> Result<()> {
        self.send(io, v::RunnerMessage::Ready(self.session.ready().clone()))
    }
    fn send(&self, io: &impl FrameIo, msg: v::RunnerMessage) -> Result<()> {
        let bytes = self
            .limits
            .codec()
            .encode_json(&msg)
            .context("encode runner message")?;
        io.check_boundary()?;
        let mut out = io.output();
        out.write_all(&bytes).context("write runner message")?;
        out.flush().context("flush runner message")
    }
    fn record(&self, id: u64, next: u64) -> Result<(bool, impl Read + use<>)> {
        Self::record_from(input(), self.native, id, next)
    }
    pub(super) fn record_from<R: Read>(
        mut reader: R,
        native: bool,
        id: u64,
        next: u64,
    ) -> Result<(bool, impl Read + use<R>)> {
        let mut length = [0; 4];
        reader
            .read_exact(&mut length)
            .context("read runner record")?;
        let private = native && &length == b"YZC1";
        if private {
            let mut header = [0; 20];
            header[..4].copy_from_slice(&length);
            reader
                .read_exact(&mut header[4..])
                .context("read correlation")?;
            ensure!(header == control(id, next), "unexpected native grant");
            reader
                .read_exact(&mut length)
                .context("read native length")?;
        }
        Ok((private, io::Cursor::new(length).chain(reader)))
    }
    fn private(&self, first: Option<Native>, terminal: Native) -> Result<()> {
        let prefix = first
            .map(|p| self.limits.codec().encode_json(&p))
            .transpose()?;
        let last = self.limits.codec().encode_json(&terminal)?;
        boundary()?;
        let mut out = io::stdout().lock();
        for frame in prefix.iter().chain(std::iter::once(&last)) {
            out.write_all(&control(self.session.current(), 0))
                .context("write correlation")?;
            out.write_all(frame).context("write private result")?;
        }
        out.flush().context("flush private result")
    }
    fn checkpoint(&mut self, output: String, diagnostics: String) -> Result<()> {
        let compact = protocol::escaped(&output) > self.limits.compact;
        self.private(
            None,
            Native::Evaluated {
                output: protocol::display_field(output, compact)?,
                diagnostics,
            },
        )?;
        let id = self.session.current();
        let next = self.session.next_id()?;
        let (private, mut reader) = self.record(id, next)?;
        ensure!(
            private
                && matches!(
                    self.limits.codec().read_json(&mut reader)?,
                    Native::ContinueInit(())
                ),
            "expected ContinueInit"
        );
        boundary()?;
        self.session.continue_init(id, next)
    }
    pub(super) fn read(
        &mut self,
        runtime: &mut Runtime,
        io: &impl FrameIo,
    ) -> Result<(Option<Entry>, Request)> {
        if let Some(name) = self.bind.take() {
            return Ok((None, Request::Call(Operation::BindWorker(name))));
        }
        let id = self.session.next_id()?;
        let (private, mut reader) = Self::record_from(io.input(), self.native, id, 0)?;
        let message = if !private {
            self.limits
                .codec()
                .read_json(&mut reader)
                .context("read host request")?
        } else if let Some(generation) = self.session.generation() {
            let mut header = [0; 4];
            reader.read_exact(&mut header)?;
            let entry = if &header == b"YZA1" {
                let mut fields = [0; 21];
                reader.read_exact(&mut fields)?;
                reader.read_exact(&mut header)?;
                Some(Entry::decode(fields)?)
            } else {
                None
            };
            let request = self
                .limits
                .codec()
                .read_json(&mut io::Cursor::new(header).chain(reader))?;
            let msg = v::HostMessage::Call(compat::call(request, entry, id, generation)?);
            ensure!(
                v::measure(&msg)? > self.limits.ports.frame,
                "redundant native request"
            );
            msg
        } else {
            let Native::SInit {
                id: plugin,
                generation,
                role,
                location_ref,
            } = v::FrameCodec::new(2048).read_json(&mut reader)?
            else {
                bail!("expected SInit")
            };
            ensure!(
                location_ref == generation && generation != 0,
                "invalid configured location reference"
            );
            let (private, mut reader) = Self::record_from(io.input(), self.native, id, 0)?;
            ensure!(private, "missing SMeta control");
            let Native::SMeta(server) = self.limits.codec().read_json(&mut reader)? else {
                bail!("expected SMeta")
            };
            let (private, mut reader) = Self::record_from(io.input(), self.native, id, 0)?;
            ensure!(private, "missing SRoot control");
            let Native::SRoot(source) = self.limits.codec().read_json(&mut reader)? else {
                bail!("expected SRoot")
            };
            v::HostMessage::Initialize(v::Initialize {
                exchange_id: id,
                plugin: v::Plugin {
                    id: plugin,
                    generation,
                    location: Default::default(),
                },
                role,
                entry: Some(source.root.entry.clone()),
                root: compat::root(&source.root)?,
                server,
                runner: serde_json::to_value(source)?,
            })
        };
        io.check_boundary()?;
        match message {
            v::HostMessage::Initialize(init) => {
                self.session.initialize(&init)?;
                let source: compat::Source =
                    serde_json::from_value(init.runner).context("read Steel source parameters")?;
                ensure!(
                    init.entry.as_ref() == Some(&source.root.entry)
                        && init.root == compat::root(&source.root)?,
                    "inconsistent source identity"
                );
                ensure!(
                    source.source.len() <= crate::MAX_SOURCE_BYTES,
                    "Steel source exceeds 8 MiB"
                );
                let metadata = Request::Call(Operation::Metadata(init.server));
                self.limits.admit(&metadata)?;
                let eval = Request::Call(Operation::Eval {
                    source: source.source,
                    path: source.path,
                    root: Some(Box::new(source.root)),
                });
                self.limits.admit(&eval)?;
                if let v::Role::Worker(w) = init.role {
                    self.limits
                        .admit(&Request::Call(Operation::BindWorker(w.name.clone())))?;
                    self.bind = Some(w.name);
                }
                if let Request::Call(Operation::Metadata(m)) = metadata {
                    runtime.set_server_metadata(m)?
                }
                self.init = true;
                Ok((None, eval))
            },
            v::HostMessage::Call(call) => {
                self.session.call(&call)?;
                self.names = matches!(call.operation, v::Operation::DescribeNames);
                compat::request(call)
            },
            _ => bail!("unexpected host message"),
        }
    }
    pub(super) fn check(&mut self) -> Result<()> {
        if let Some(e) = self.fatal.take() {
            self.fatal = Some(anyhow!("previous Steel callback failed"));
            return Err(e);
        }
        Ok(())
    }
    pub(super) fn callback<T: FrameIo>(
        &mut self,
        request: Response,
        transport: &Transport<T>,
    ) -> Result<Request> {
        self.callback_with(request, |state, msg, original| {
            let private = v::measure(&msg)? > state.limits.ports.frame;
            let io = &transport.io;
            let frame = if private {
                let v::RunnerMessage::HostCall(c) = msg else {
                    unreachable!()
                };
                let piece = match c.actor {
                    None => Native::HostCall(c.command),
                    Some(actor) => Native::H {
                        actor,
                        permission_id: c.permission_id,
                        command: c.command,
                        g: original.filter(|n| *n != 38),
                    },
                };
                io.stage_frame(Phase::CallbackRequest, &piece)
            } else {
                io.stage_frame(Phase::CallbackRequest, &msg)
            }
            .map_err(|e| transport.callback_error(e, Phase::CallbackRequest))?;
            state.limits.codec().checked_size(frame.len() - 4)?;
            io.check_boundary()?;
            let id = state.session.current();
            {
                let mut out = io.output();
                if private {
                    out.write_all(&control(id, 0))
                        .context("write callback correlation")?;
                }
                out.write_all(&frame).context("write Steel callback")?;
                out.flush().context("flush Steel callback")?;
            }
            let next = state.session.next_id()?;
            let (private, reader) = Self::record_from(io.input(), state.native, id, next)?;
            let reply = state.decode_reply(private, reader)?;
            io.check_boundary()?;
            Ok(reply)
        })
    }
    pub(super) fn decode_reply(
        &self,
        private: bool,
        mut reader: impl Read,
    ) -> Result<v::HostReply> {
        let id = self.session.current();
        let next = self.session.next_id()?;
        if private {
            ensure!(self.native, "unexpected native reply");
            let Request::HostReply(reply) = self.limits.codec().read_json(&mut reader)? else {
                bail!("expected native HostReply")
            };
            let r = v::HostReply {
                exchange_id: id,
                next_id: next,
                reply,
            };
            ensure!(
                v::measure(&r)? > self.limits.ports.frame - 14,
                "redundant native reply"
            );
            Ok(r)
        } else {
            let v::HostMessage::HostReply(r) = self
                .limits
                .codec()
                .read_json(&mut reader)
                .context("read Steel host reply")?
            else {
                bail!("expected Steel host reply")
            };
            Ok(r)
        }
    }
    pub(super) fn callback_with(
        &mut self,
        request: Response,
        transfer: impl FnOnce(&Self, v::RunnerMessage, Option<usize>) -> Result<v::HostReply>,
    ) -> Result<Request> {
        request.check_callback(&self.limits.codec())?;
        ensure!(self.fatal.is_none(), "previous Steel callback failed");
        ensure!(
            v::measure(&request)? <= self.limits.ports.frame,
            "Steel worker frame exceeds 96 MiB"
        );
        ensure!(
            self.session.allows_host(),
            "host commands are unavailable during module initialization"
        );
        let (mut actor, permission_id, command) = match request {
            Response::BareHostCall(command) => (None, None, command),
            Response::HostCall {
                actor,
                permission_id,
                command,
            } => (Some(actor), permission_id, command),
            _ => bail!("expected callback"),
        };
        let original = actor
            .as_ref()
            .and_then(Option::as_ref)
            .and_then(|a| a.generation.as_ref())
            .map(|s| s.len() + 2);
        if let Some(Some(a)) = &mut actor
            && let Some(g) = &mut a.generation
        {
            *g = uuid::Uuid::parse_str(g)
                .context("invalid Steel callback context")?
                .to_string();
        }
        // Preserve the payload for the guest. Only the command selects its reply model.
        let kind = crate::binary::reply_kind(&command);
        let call = v::HostCall {
            exchange_id: self.session.current(),
            actor,
            permission_id,
            command,
        };
        let message = v::RunnerMessage::HostCall(call);
        let private = v::measure(&message)? > self.limits.ports.frame;
        ensure!(!private || self.native, "Steel worker frame exceeds 96 MiB");
        let exchange = || -> Result<Request> {
            if let v::RunnerMessage::HostCall(c) = &message {
                ensure!(self.session.host_call(c)?, "unexpected host callback")
            }
            let r = transfer(self, message, original)?;
            let mut next = self.session.clone();
            next.reply(&r)?;
            if let (Some(kind), Ok(value)) = (kind, &r.reply) {
                yinz_plugin_protocol::decode_typed_reply(&kind, value.clone())
                    .context("invalid Steel host success")?;
            }
            self.session = next;
            Ok(Request::HostReply(r.reply))
        };
        exchange().map_err(|error| {
            let text = format!("{error:#}");
            self.fatal = Some(error);
            anyhow!(text)
        })
    }
    pub(super) fn finish(
        &mut self,
        io: &impl FrameIo,
        arm: Arm,
        output: String,
        logs: Logs,
    ) -> Result<()> {
        self.check()?;
        let worker = self.session.is_worker();
        let mut f = compat::terminal(
            self.session.current(),
            worker,
            self.names,
            arm,
            output,
            logs,
        )?;
        let evaluating = self.session.evaluating_module();
        if self.init {
            if matches!(f.value, Ok(v::Value::Eval(_))) {
                f.value = Ok(v::Value::Unit)
            }
            if worker && !self.native {
                // Initialization is a standalone diagnostic drain. Materialize the final suffix here.
                if let Some(edit) = f.edit.take() {
                    let mut text = f.diagnostics.into_text(crate::MAX_OUTPUT_BYTES)?;
                    text.truncate(text.floor_char_boundary(edit.keep.min(text.len())));
                    if let v::Suffix::Replace(s) = edit.suffix {
                        text.push_str(&s)
                    }
                    f.diagnostics = text.into();
                }
                let (phase, eval) = if let Some(eval) = self.eval.take() {
                    (v::Phase::Bind, eval)
                } else {
                    let eval = v::Capture {
                        output: std::mem::take(&mut f.output),
                        diagnostics: std::mem::take(&mut f.diagnostics),
                    };
                    if f.value.is_ok() {
                        self.eval = Some(eval);
                        return Ok(());
                    }
                    self.bind = None;
                    (v::Phase::Eval, eval)
                };
                f.worker_init = Some(v::WorkerInit { phase, eval });
                f.select_named(self.limits.ports)?;
            }
            if worker && self.native && f.value.is_ok() && self.bind.is_some() {
                let output = f.output.into_text(crate::MAX_RENDER_BYTES)?;
                let mut logs = f.diagnostics.into_text(crate::MAX_OUTPUT_BYTES)?;
                if let Some(v::Edit {
                    suffix: v::Suffix::Replace(s),
                    keep,
                    ..
                }) = f.edit
                {
                    logs.truncate(logs.floor_char_boundary(keep.min(logs.len())));
                    logs.push_str(&s)
                }
                return self.checkpoint(output, logs);
            }
            self.bind = None;
            self.init = false;
        }
        if f.worker_init.is_none() && v::measure(&f)? > self.limits.ports.frame - 13 {
            if self.native {
                let success = f.value.is_ok();
                let kind = if evaluating || matches!(f.value, Ok(v::Value::Eval(_))) {
                    protocol::ResultKind::Eval
                } else {
                    protocol::ResultKind::Lifecycle
                };
                let finished = compat::finished(f, kind)?;
                let output = finished.output.decode(crate::MAX_RENDER_BYTES)?;
                let layout = protocol::layout_with(
                    &finished.result,
                    0,
                    &output,
                    &finished.logs,
                    self.limits,
                )?;
                let (prefix, result) = match layout.encoding {
                    Encoding::Compact => (None, finished.result.compact()?),
                    Encoding::Prefix => (Some(Native::Prefix(finished.result)), Arm::Prefixed),
                    Encoding::Plain => (None, finished.result),
                    Encoding::Limit => bail!("invalid admitted result"),
                };
                let last = Finished {
                    result,
                    output: protocol::display_field(output, layout.compact_output)?,
                    logs: finished.logs,
                };
                self.private(prefix, Native::SFinish1(last))?;
                self.session.complete_sent(success)?;
                return Ok(());
            }
            f.value = Err(protocol::FINISHED_LIMIT_MESSAGE.into());
            f.loaded = false;
            f.render_requested = false;
            f.busy = worker.then_some(false);
            // The host must still skip the REPL poll if entry never reached Eval.
            f.error_detail = f.error_detail.filter(|d| *d == v::ErrorDetail::Entry);
        }
        let success = f.value.is_ok();
        self.send(io, v::RunnerMessage::Finished(f))?;
        self.session.complete_sent(success)?;
        Ok(())
    }
}
