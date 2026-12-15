use super::*;
use anyhow::{bail, ensure, Context, Result};

impl Hello {
    pub fn new(native: bool) -> Self {
        Self {
            exchange_id: 1,
            versions: vec![VERSION],
            limits: Limits {
                max_frame: MAX_FRAME,
                stderr_bound: 65536,
                call_deadline: 30000,
            },
            host: Host {
                name: "yinz".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                extensions: if native { vec![NATIVE.into()] } else { vec![] },
            },
        }
    }
    pub fn validate(&self) -> Result<bool> {
        ensure!(
            self.exchange_id == 1
                && self.versions == [VERSION]
                && self.limits == Self::new(false).limits,
            "unsupported Hello offer"
        );
        ensure!(
            !self.host.name.is_empty() && !self.host.version.is_empty(),
            "missing host identity"
        );
        ensure!(
            self.host.extensions.is_empty() || self.host.extensions == [NATIVE],
            "unsupported host extension"
        );
        Ok(!self.host.extensions.is_empty())
    }
    pub fn diagnostic(&self, payload: &[u8]) -> String {
        let json = serde_json::from_slice::<Json>(payload).unwrap_or_default();
        let ready = &json["Ready"];
        let field = |v: &Json| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .chars()
                .take(128)
                .collect::<String>()
        };
        format!(
            "{} {} offers protocol {:?}, runner {} {} selected protocol {}",
            self.host.name,
            self.host.version,
            self.versions,
            field(&ready["runner"]["name"]),
            field(&ready["runner"]["version"]),
            ready["version"]
                .as_u64()
                .map_or("unknown".into(), |n| n.to_string())
        )
    }
}
impl Ready {
    pub fn steel(native: bool) -> Self {
        let mut capabilities: Vec<_> = CAPABILITIES.into_iter().map(String::from).collect();
        if native {
            capabilities.push(NATIVE.into())
        }
        Self {
            exchange_id: 1,
            version: VERSION,
            runner: Identity {
                name: "steel".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            capabilities,
        }
    }
    pub fn supports(&self, cap: &str) -> bool {
        (matches!(cap, "describe" | "describe-names") || CAPABILITIES.contains(&cap))
            && self.capabilities.iter().any(|s| s == cap)
    }
    pub fn require(&self, cap: &str) -> Result<()> {
        ensure!(
            self.supports(cap),
            "runner {} {} lacks capability {cap}",
            self.runner.name,
            self.runner.version
        );
        Ok(())
    }
}
impl Actor {
    pub fn validate(&self) -> Result<()> {
        if let Some(s) = &self.generation {
            ensure!(
                s.len() == 36
                    && s.bytes()
                        .enumerate()
                        .all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) {
                            c == b'-'
                        } else {
                            c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
                        }),
                "noncanonical attachment UUID"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Expected {
    Init,
    Bind,
    Unit,
    Frame,
    Status,
    Eval,
    Pane,
    Names,
}
#[derive(Clone, Copy, Debug)]
struct Pending {
    expected: Expected,
    acting: bool,
    reply: bool,
}
/// Connection state. Validate on a clone before writing a grant, committing
/// that clone only after the complete frame has been transferred.
#[derive(Clone, Debug)]
pub struct Session {
    ready: Ready,
    id: u64,
    generation: Option<u64>,
    worker: bool,
    pending: Option<Pending>,
    completed: bool,
    failed: bool,
}
impl Session {
    pub fn negotiate(hello: &Hello, ready: Ready) -> Result<Self> {
        let native = hello.validate()?;
        ensure!(
            ready.exchange_id == 1
                && ready.version == VERSION
                && hello.versions.contains(&ready.version),
            "unsupported Ready selection {}",
            ready.version
        );
        ensure!(
            !ready.runner.name.is_empty() && !ready.runner.version.is_empty(),
            "missing runner identity"
        );
        let mut extensions = ready
            .capabilities
            .iter()
            .filter(|s| s.starts_with("yinz-steel-native/"));
        ensure!(
            extensions.next().map(String::as_str) == native.then_some(NATIVE)
                && extensions.next().is_none(),
            "unexpected native selection"
        );
        if native {
            ensure!(
                ready.runner == Ready::steel(true).runner,
                "wrong native runner build"
            )
        }
        Ok(Self {
            ready,
            id: 1,
            generation: None,
            worker: false,
            pending: None,
            completed: false,
            failed: false,
        })
    }
    pub fn ready(&self) -> &Ready {
        &self.ready
    }
    pub fn current(&self) -> u64 {
        self.id
    }
    pub fn next_id(&self) -> Result<u64> {
        self.id.checked_add(1).context("runner grant exhausted")
    }
    fn grant(&mut self, id: u64, expected: Expected, acting: bool) -> Result<()> {
        ensure!(
            !self.failed && self.pending.is_none() && id == self.next_id()?,
            "unexpected host grant {id}"
        );
        self.id = id;
        self.pending = Some(Pending {
            expected,
            acting,
            reply: false,
        });
        Ok(())
    }
    pub fn initialize(&mut self, init: &Initialize) -> Result<()> {
        ensure!(
            self.generation.is_none() && init.plugin.generation != 0,
            "invalid initialization generation"
        );
        ensure!(
            init.root.is_absolute() && init.entry.as_ref().is_none_or(|p| p.is_absolute()),
            "relative initialization path"
        );
        if let Role::Worker(worker) = &init.role {
            self.ready.require("workers")?;
            ensure!(
                (1..=128).contains(&worker.name.len()),
                "invalid worker name"
            );
        }
        self.grant(init.exchange_id, Expected::Init, false)?;
        self.generation = Some(init.plugin.generation);
        self.worker = matches!(init.role, Role::Worker(_));
        Ok(())
    }
    pub fn call(&mut self, call: &Call) -> Result<()> {
        use Operation::*;
        let op = &call.operation;
        ensure!(
            self.generation == Some(call.generation),
            "stale runner generation"
        );
        ensure!(
            matches!(op, Tick | PermissionResult(_))
                || self.worker == matches!(op, Message(_) | Event(_)),
            "operation for wrong role"
        );
        let cap = match op {
            Render(_) => Some("render"),
            Pipe(_) => Some("pipe"),
            Palette(_) => Some("palette"),
            Web(_) => Some("web"),
            Eval(_) => Some("eval"),
            Message(_) | Event(_) => Some("workers"),
            _ => None,
        };
        if let Some(cap) = cap {
            self.ready.require(cap)?
        }
        let acting = !matches!(
            op,
            Describe(_) | DescribeNames | RetireClient(_) | UnloadStatus
        );
        ensure!(acting == call.actor.is_some(), "invalid operation actor");
        if let Some(a) = &call.actor {
            a.validate()?
        }
        if let RetireClient(r) = op {
            r.client.validate()?
        }
        if let Load(super::Load { configuration, .. }) | Describe(Configuration { configuration }) =
            op
        {
            ensure!(
                configuration
                    .as_object()
                    .is_some_and(|m| m.values().all(Json::is_string)),
                "invalid configuration"
            );
        }
        ensure!(
            call.group == Group::Start || self.completed,
            "missing group start"
        );
        ensure!(
            call.group != Group::ResetDisplay || matches!(op, Tick) && call.entry == Entry::Restore,
            "invalid display reset"
        );
        match call.entry {
            Entry::Restore => ensure!(
                matches!(op, Tick)
                    || call.group == Group::Continue && matches!(op, Cancel | PermissionResult(_)),
                "invalid restore"
            ),
            Entry::Enter => ensure!(!matches!(op, Cancel), "cancel requires restore"),
        }
        let expected = match op {
            Render(_) => Expected::Frame,
            UnloadStatus => Expected::Status,
            Eval(_) => Expected::Eval,
            Describe(_) => Expected::Pane,
            DescribeNames => Expected::Names,
            _ => Expected::Unit,
        };
        self.grant(call.exchange_id, expected, acting)
    }
    fn pending(&self, id: u64) -> Result<Pending> {
        let p = self.pending.context("unsolicited runner message")?;
        ensure!(
            !self.failed && id == self.id && !p.reply,
            "unexpected runner grant {id}"
        );
        Ok(p)
    }
    /// Returns false for a forbidden callback. Send one error and retire.
    pub fn host_call(&mut self, c: &HostCall) -> Result<bool> {
        let mut p = self.pending(c.exchange_id)?;
        ensure!(
            c.actor.is_some() || c.permission_id.is_none(),
            "bare callback with permission"
        );
        if let Some(Some(actor)) = &c.actor {
            actor.validate()?
        }
        p.reply = true;
        self.pending = Some(p);
        Ok(p.acting)
    }
    pub fn reply(&mut self, r: &HostReply) -> Result<()> {
        let mut p = self.pending.context("unsolicited host reply")?;
        ensure!(
            p.reply && r.exchange_id == self.id && r.next_id == self.next_id()?,
            "invalid host reply grant"
        );
        if !p.acting {
            ensure!(r.reply.is_err(), "forbidden host command");
            self.failed = true;
        }
        self.id = r.next_id;
        p.reply = false;
        self.pending = Some(p);
        Ok(())
    }
    pub fn finish(&mut self, f: &mut Finished) -> Result<()> {
        self.finish_with(f, PORTS)
    }
    pub fn finish_with(&mut self, f: &mut Finished, limits: PortLimits) -> Result<()> {
        let p = self.pending(f.exchange_id)?;
        ensure!(self.worker == f.busy.is_some(), "wrong busy presence");
        if self.worker
            && p.expected == Expected::Init
            && !self.ready.capabilities.iter().any(|s| s == NATIVE)
        {
            f.validate_named(limits)?;
        } else {
            ensure!(
                f.worker_init.is_none()
                    && matches!(f.output, Port::Text(_))
                    && matches!(f.diagnostics, Port::Text(_)),
                "unexpected named ports"
            );
        }
        if self.worker && p.expected == Expected::Init && f.worker_init.is_none() {
            ensure!(
                f.value.is_err(),
                "native worker skipped evaluation checkpoint"
            );
        }
        if let (Port::Text(out), Port::Text(log)) = (&f.output, &f.diagnostics) {
            ensure!(
                out.len() <= limits.display && log.len() <= limits.log,
                "oversized runner capture"
            );
        }
        match &f.value {
            Ok(value) => {
                ensure!(f.error_detail.is_none(), "detail on success");
                let kind = match value {
                    Value::Unit if matches!(p.expected, Expected::Init | Expected::Bind) => {
                        p.expected
                    },
                    Value::Unit => Expected::Unit,
                    Value::Frame(_) | Value::Unchanged => Expected::Frame,
                    Value::Status(_) => Expected::Status,
                    Value::Eval(_) => Expected::Eval,
                    Value::Pane(_) => Expected::Pane,
                    Value::Names(_) => Expected::Names,
                };
                ensure!(p.expected == kind, "unexpected runner result");
            },
            Err(message) => {
                ensure!(
                    !f.render_requested && !f.loaded && f.busy != Some(true),
                    "state on failed operation"
                );
                match f.error_detail {
                    None => {},
                    Some(ErrorDetail::Entry) if p.acting => {},
                    Some(ErrorDetail::EvalLimit)
                        if matches!(p.expected, Expected::Init | Expected::Eval)
                            && message == EVAL_LIMIT => {},
                    Some(ErrorDetail::Setup(_)) if p.expected == Expected::Init => {},
                    Some(ErrorDetail::InitErrorLimit(_)) if f.worker_init.is_some() => {},
                    _ => bail!("invalid error detail"),
                }
            },
        }
        if matches!(
            p.expected,
            Expected::Init | Expected::Bind | Expected::Pane | Expected::Names | Expected::Eval
        ) {
            ensure!(
                !f.render_requested && !f.loaded,
                "unexpected lifecycle flags"
            );
        }
        self.complete_sent(f.value.is_ok())
    }
}

impl Session {
    /// A failed initialization or a forbidden exchange closes this session.
    pub fn failed(&self) -> bool {
        self.failed
    }
    /// Module evaluation precedes the optional native binding continuation.
    pub fn evaluating_module(&self) -> bool {
        self.pending.is_some_and(|p| p.expected == Expected::Init)
    }
    pub fn generation(&self) -> Option<u64> {
        self.generation
    }
    pub fn is_worker(&self) -> bool {
        self.worker
    }
    pub fn expects_names(&self) -> bool {
        self.pending.is_some_and(|p| p.expected == Expected::Names)
    }
    pub fn allows_host(&self) -> bool {
        self.pending.is_some_and(|p| p.acting && !p.reply) && !self.failed
    }
}

impl Session {
    /// Runner-side completion after the response was successfully flushed.
    pub fn complete_sent(&mut self, success: bool) -> Result<()> {
        let p = self.pending(self.id)?;
        let initializing = matches!(p.expected, Expected::Init | Expected::Bind);
        self.failed = initializing && !success;
        self.completed = !initializing;
        self.pending = None;
        Ok(())
    }
}

impl Session {
    fn native_init(&self) -> Result<()> {
        ensure!(
            self.ready.capabilities.iter().any(|s| s == NATIVE)
                && self.worker
                && self.pending(self.id)?.expected == Expected::Init,
            "unexpected initialization checkpoint"
        );
        Ok(())
    }
    /// Private continuation consumes the evaluation grant and starts binding.
    pub fn continue_init(&mut self, id: u64, next: u64) -> Result<()> {
        self.native_init()?;
        ensure!(
            id == self.id && next == self.next_id()?,
            "invalid initialization grant"
        );
        self.id = next;
        self.pending = Some(Pending {
            expected: Expected::Bind,
            acting: false,
            reply: false,
        });
        Ok(())
    }
}
