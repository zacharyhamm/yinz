use super::*;
use anyhow::{bail, ensure, Context, Result};

impl Default for Hello {
    fn default() -> Self {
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
                extensions: vec![],
            },
        }
    }
}
impl Hello {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.exchange_id == 1
                && self.versions == [VERSION]
                && self.limits == Self::default().limits,
            "unsupported Hello offer"
        );
        ensure!(
            !self.host.name.is_empty() && !self.host.version.is_empty(),
            "missing host identity"
        );
        ensure!(
            self.host.extensions.is_empty(),
            "unsupported host extension"
        );
        Ok(())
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
    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture() -> Self {
        let capabilities: Vec<_> = CAPABILITIES.into_iter().map(String::from).collect();
        Self {
            exchange_id: 1,
            version: VERSION,
            runner: Identity {
                name: "fixture".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            capabilities,
        }
    }
    pub fn supports(&self, cap: &str) -> bool {
        (matches!(
            cap,
            "describe" | "describe-names" | crate::PROVIDER_ENVIRONMENT
        ) || CAPABILITIES.contains(&cap))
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
    Unit,
    Frame,
    Status,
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
        hello.validate()?;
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
        ensure!(extensions.next().is_none(), "unexpected native selection");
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
    pub(crate) fn retain_capabilities(&mut self, usable: impl Fn(&str) -> bool) {
        self.ready.capabilities.retain(|cap| usable(cap));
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
                || self.worker == matches!(op, Message(_) | Event(_) | WorkerEvent { .. }),
            "operation for wrong role"
        );
        let cap = match op {
            Render(_) => Some("render"),
            Pipe(_) | PipeMessage { .. } => Some("pipe"),
            Palette(_) => Some("palette"),
            Web(_) => Some("web"),
            Message(_) | Event(_) | WorkerEvent { .. } => Some("workers"),
            _ => None,
        };
        if let Some(cap) = cap {
            self.ready.require(cap)?
        }
        let acting = !matches!(
            op,
            Describe(_) | DescribeMap { .. } | DescribeNames | RetireClient(_) | UnloadStatus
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
            Describe(_) | DescribeMap { .. } => Expected::Pane,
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
    pub fn host_call<T>(&mut self, c: &HostCall<T>) -> Result<bool> {
        // A callback must be answerable before the host can cause effects.
        self.next_id()?;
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
        self.accept_reply(r)
    }
    pub fn accept_reply<T>(&mut self, r: &HostReply<T>) -> Result<()> {
        self.complete_reply(r.exchange_id, r.next_id, r.reply.is_ok())
    }
    pub fn complete_reply(&mut self, id: u64, next_id: u64, success: bool) -> Result<()> {
        let mut p = self.pending.context("unsolicited host reply")?;
        ensure!(
            p.reply && id == self.id && next_id == self.next_id()?,
            "invalid host reply grant"
        );
        if !p.acting {
            ensure!(!success, "forbidden host command");
            self.failed = true;
        }
        self.id = next_id;
        p.reply = false;
        self.pending = Some(p);
        Ok(())
    }
    pub fn finish(&mut self, f: &mut Finished) -> Result<()> {
        self.finish_with(f, PORTS)
    }
    pub fn finish_with(&mut self, f: &mut Finished, limits: PortLimits) -> Result<()> {
        self.finish_terminal(f, limits, true)
    }
    pub(crate) fn finish_terminal(
        &mut self,
        f: &mut Finished,
        limits: PortLimits,
        json_ports: bool,
    ) -> Result<()> {
        let p = self.pending(f.exchange_id)?;
        ensure!(self.worker == f.busy.is_some(), "wrong busy presence");
        if self.worker && p.expected == Expected::Init {
            if json_ports {
                f.validate_named(limits)?;
            } else {
                f.validate_binary_ports(limits)?;
            }
        } else {
            ensure!(
                f.worker_init.is_none()
                    && matches!(f.output, Port::Text(_))
                    && matches!(f.diagnostics, Port::Text(_)),
                "unexpected named ports"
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
                    Value::Unit if matches!(p.expected, Expected::Init) => p.expected,
                    Value::Unit => Expected::Unit,
                    Value::Frame(_) | Value::Unchanged => Expected::Frame,
                    Value::Status(_) => Expected::Status,
                    Value::Pane(_) => Expected::Pane,
                    Value::Names(_) | Value::WorkerNames(_) => Expected::Names,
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
                        if p.expected == Expected::Init && message == EVAL_LIMIT => {},
                    Some(ErrorDetail::Setup(_)) if p.expected == Expected::Init => {},
                    Some(ErrorDetail::InitErrorLimit(_)) if f.worker_init.is_some() => {},
                    _ => bail!("invalid error detail"),
                }
            },
        }
        if matches!(
            p.expected,
            Expected::Init | Expected::Pane | Expected::Names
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
        let initializing = matches!(p.expected, Expected::Init);
        self.failed = initializing && !success;
        self.completed = !initializing;
        self.pending = None;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../unit/host_call.rs"]
mod host_call_tests;
