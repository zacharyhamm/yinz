use super::super::compat::{self, control, Native};
use super::*;
use anyhow::ensure;
use yinz_plugin_protocol::v1 as v;

pub struct Initialization {
    pub plugin: v::Plugin,
    pub role: v::Role,
    pub server: v::ServerMetadata,
}

pub(super) enum Staged {
    Public(Vec<u8>),
    Native([u8; 20], Option<protocol::Prelude>, Vec<u8>),
    Split([u8; 20], [Vec<u8>; 3]),
}

impl WorkerRuntime {
    fn send_staged(&mut self, stage: Staged, deadline: Instant) -> Result<()> {
        self.boundary(deadline)?;
        match stage {
            Staged::Public(frame) => self.send_frame(&frame, deadline),
            Staged::Native(header, actor, frame) => {
                let (x, mut io) = self.split();
                x.send_native(&mut io, &header, actor.as_ref(), &frame, deadline)
            },
            Staged::Split(header, frames) => {
                for frame in frames {
                    let (x, mut io) = self.split();
                    x.send_native(&mut io, &header, None, &frame, deadline)?;
                }
                Ok(())
            },
        }
    }
    fn record(&mut self, id: u64, deadline: Instant) -> Result<(bool, Vec<u8>)> {
        if !self.native {
            let bytes = self.read_public(deadline)?;
            self.limits.codec().checked_size(bytes.len())?;
            return Ok((false, bytes));
        }
        let (x, mut io) = self.split();
        let (header, bytes) = x.receive_native(&mut io, deadline)?;
        self.limits.codec().checked_size(bytes.len())?;
        ensure!(
            header.is_none_or(|h| h == control(id, 0)),
            "invalid native response grant"
        );
        Ok((header.is_some(), bytes))
    }
    pub(super) fn stage_call(&self, c: v::Call) -> Result<Staged> {
        let id = c.exchange_id;
        let message = v::HostMessage::Call(c);
        if self.native && v::measure(&message)? > self.limits.ports.frame {
            let v::HostMessage::Call(c) = message else {
                unreachable!()
            };
            let (actor, request) = compat::request(c)?;
            let frame = self.limits.codec().encode_json(&request)?;
            let prelude = actor.map(|a| a.encode(&request, frame.len())).transpose()?;
            return Ok(Staged::Native(control(id, 0), prelude, frame));
        }
        Ok(Staged::Public(
            self.limits
                .codec()
                .encode_json(&message)
                .map_err(|e| frame_error(e, Phase::ParentRequest))?,
        ))
    }
    pub(super) fn continue_binding(&mut self) -> Result<Outcome<LifecycleResult>> {
        let now = self.now();
        let deadline = now + DEADLINE;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &self.observer {
            observer(Observation::Budget(now, deadline));
        }
        let mut state = self.wire.clone().context("missing handshake")?;
        let id = state.current();
        let next = state.next_id()?;
        state.continue_init(id, next)?;
        let stage = Staged::Native(
            control(id, next),
            None,
            self.limits.codec().encode_json(&Native::ContinueInit(()))?,
        );
        let result = self.public_exchange(
            state,
            stage,
            deadline,
            ResultKind::Lifecycle,
            &mut Charges::default(),
            false,
        );
        if !matches!(&result, Ok(outcome) if outcome.result.is_ok()) {
            self.poison()
        }
        Ok(result?.lifecycle(false))
    }

    fn boundary(&mut self, deadline: Instant) -> Result<()> {
        let (x, mut io) = self.split();
        x.boundary(&mut io, deadline)
    }
    fn read_public(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        let (x, mut io) = self.split();
        x.receive(&mut io, deadline)
    }
    pub(super) fn negotiate(&mut self, deadline: Instant, native: bool) -> Result<()> {
        let hello = v::Hello::new(native);
        let mut bytes = vec![];
        let result = (|| {
            let frame = self
                .limits
                .codec()
                .encode_json(&v::HostMessage::Hello(hello.clone()))?;
            self.boundary(deadline)?;
            self.send_frame(&frame, deadline)?;
            bytes = self.read_public(deadline)?;
            let v::RunnerMessage::Ready(ready) =
                serde_json::from_slice(&bytes).context(if self.ordinary {
                    "decode runner Ready"
                } else {
                    "decode Steel worker response"
                })?
            else {
                bail!("expected Ready")
            };
            let state = v::Session::negotiate(&hello, ready)?;
            self.boundary(deadline)?;
            self.wire = Some(state);
            Ok(())
        })();
        result.with_context(|| hello.diagnostic(&bytes))
    }
    pub fn ready(&self) -> Option<&v::Ready> {
        self.wire.as_ref().map(v::Session::ready)
    }

    pub fn initialize(
        &mut self,
        identity: Initialization,
        source: &str,
        path: &Path,
        root: SourceParams,
    ) -> Result<Outcome<Vec<String>, EvalError>> {
        #[cfg(any(test, feature = "test-support"))]
        if self.wire.is_none() {
            self.set_server_metadata(identity.server)?.result?;
            // The retired Metadata exchange was outside the rooted evaluation group.
            self.group = self.group.map(|_| Charges::default());
            return self.eval_with_source_root(source, Some(path), root);
        }
        let now = self.now();
        let deadline = now + DEADLINE;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observer) = &self.observer {
            observer(Observation::Budget(now, deadline));
        }
        ensure!(!self.failed, "retired Steel worker");
        let state = self.wire.clone().context("missing runner handshake")?;
        ensure!(
            source.len() <= MAX_SOURCE_BYTES,
            "Steel source exceeds 8 MiB"
        );
        let metadata = Request::Call(Operation::Metadata(identity.server));
        self.limits.admit(&metadata)?;
        let Request::Call(Operation::Metadata(server)) = metadata else {
            unreachable!()
        };
        if let v::Role::Worker(w) = &identity.role {
            self.limits
                .admit(&Request::Call(Operation::BindWorker(w.name.clone())))?;
        }
        let request = Request::Call(Operation::Eval {
            source: source.to_owned(),
            path: Some(path.to_owned()),
            root: Some(Box::new(root)),
        });
        self.limits.admit(&request)?;
        let Request::Call(Operation::Eval {
            source,
            path,
            root: Some(root),
        }) = request
        else {
            unreachable!()
        };
        let init = v::Initialize {
            exchange_id: state.next_id()?,
            plugin: identity.plugin,
            role: identity.role,
            entry: Some(root.entry.clone()),
            root: compat::root(&root)?,
            server,
            runner: serde_json::to_value(compat::Source {
                source,
                path,
                root: *root,
            })
            .context("encode Steel source")?,
        };
        Ok(self
            .initialize_staged(state, init, deadline)?
            .map(|()| Vec::new()))
    }

    pub(super) fn initialize_staged(
        &mut self,
        mut state: v::Session,
        init: v::Initialize,
        deadline: Instant,
    ) -> Result<Outcome<(), EvalError>> {
        state.initialize(&init)?;
        let message = v::HostMessage::Initialize(init);
        let frame = if self.native && v::measure(&message)? > self.limits.ports.frame {
            let v::HostMessage::Initialize(init) = message else {
                unreachable!()
            };
            let generation = init.plugin.generation;
            Staged::Split(
                control(init.exchange_id, 0),
                [
                    v::FrameCodec::new(2048).encode_json(&Native::SInit {
                        id: init.plugin.id,
                        generation,
                        role: init.role,
                        location_ref: generation,
                    })?,
                    self.limits
                        .codec()
                        .encode_json(&Native::SMeta(init.server))?,
                    self.limits
                        .codec()
                        .encode_json(&Native::SRoot(serde_json::from_value(init.runner)?))?,
                ],
            )
        } else {
            Staged::Public(
                self.limits
                    .codec()
                    .encode_json(&message)
                    .context("stage Initialize")?,
            )
        };
        let outcome = self.public_exchange(
            state,
            frame,
            deadline,
            ResultKind::Eval,
            &mut Charges::default(),
            false,
        );
        if !matches!(&outcome,Ok(result) if result.result.is_ok())
            || self.wire.as_ref().is_some_and(v::Session::failed)
        {
            self.poison()
        } else if self.ordinary {
            // A named worker can stay idle indefinitely after Initialize.
            self.diagnostics.offer_lines();
        }
        let outcome = outcome.map_err(|error| self.retired_error(error))?;
        Ok(outcome.map_result(|result| {
            result.map(|_| ()).map_err(|error| match error {
                EvalError::Setup(e) => EvalError::Setup(self.retired_error(e)),
                EvalError::Evaluation(e) => EvalError::Evaluation(self.retired_error(e)),
            })
        }))
    }
    pub(super) fn poison(&mut self) {
        self.failed = true;
        self.process.terminate();
        self.diagnostics.retire(self.transport.stderr(), false);
    }

    fn finish_terminal(
        &self,
        charges: &mut Charges,
        kind: ResultKind,
        f: v::Finished,
        acting: bool,
    ) -> Result<Outcome<Output, EvalError>> {
        if self.ordinary {
            charges.ordinary(kind, f, self.limits)
        } else {
            charges.finish_public(kind, f, acting, self.limits)
        }
    }
    pub(super) fn public_exchange(
        &mut self,
        mut state: v::Session,
        frame: Staged,
        mut deadline: Instant,
        kind: ResultKind,
        charges: &mut Charges,
        acting: bool,
    ) -> Result<Outcome<Output, EvalError>> {
        #[cfg(test)]
        if let Some(probe) = &mut self.probe {
            probe.exchange(deadline)
        }
        self.send_staged(frame, deadline)?;
        loop {
            let id = state.current();
            let (private, payload) = self.record(id, deadline)?;
            let response = if private {
                let mut piece =
                    serde_json::from_slice(&payload).context("decode native response")?;
                let mut prefix = None;
                if let Native::Prefix(arm) = piece {
                    arm.validate(kind, true, self.limits.eval)?;
                    prefix = Some(arm);
                    let (private, bytes) = self.record(id, deadline)?;
                    ensure!(private, "missing private reference");
                    piece = serde_json::from_slice(&bytes)?;
                }
                match piece {
                    Native::Evaluated {
                        output,
                        diagnostics,
                    } if prefix.is_none()
                        && kind == ResultKind::Eval
                        && state.is_worker()
                        && !acting =>
                    {
                        let compact = matches!(output, protocol::Field::Compact(_));
                        let text = output.decode(self.limits.ports.display)?;
                        ensure!(
                            compact == (protocol::escaped(&text) > self.limits.compact),
                            "invalid checkpoint display"
                        );
                        let output = protocol::Field::Plain(text);
                        let f = Finished {
                            result: Arm::Ok(Output::Eval(crate::EvalOutput {
                                values: vec![],
                                output: String::new(),
                            })),
                            output,
                            logs: Logs::Plain(diagnostics),
                        };
                        let outcome =
                            charges.finish_inner(kind, None, f, false, true, self.limits)?;
                        self.boundary(deadline)?;
                        self.wire = Some(state);
                        self.checkpoint = true;
                        return Ok(outcome);
                    },
                    Native::SFinish1(finished) => {
                        let mut terminal =
                            charges.native_terminal(&state, kind, prefix, finished, self.limits)?;
                        state.finish_with(&mut terminal, self.limits.ports)?;
                        let outcome = charges.finish_public(kind, terminal, acting, self.limits)?;
                        self.boundary(deadline)?;
                        self.wire = Some(state);
                        return Ok(outcome);
                    },
                    Native::HostCall(command) if prefix.is_none() => {
                        v::RunnerMessage::HostCall(v::HostCall {
                            exchange_id: id,
                            actor: None,
                            permission_id: None,
                            command,
                        })
                    },
                    Native::H {
                        actor,
                        permission_id,
                        command,
                        g,
                    } if prefix.is_none() => {
                        let mut n =
                            protocol::scoped_payload_len(actor.as_ref(), &permission_id, &command)?;
                        if let Some(g) = g {
                            ensure!(
                                matches!(g, 34 | 40 | 47)
                                    && actor.as_ref().is_some_and(|a| a.generation.is_some()),
                                "invalid UUID length"
                            );
                            n = n - 38 + g;
                        }
                        ensure!(n <= self.limits.ports.frame, "oversized callback");
                        v::RunnerMessage::HostCall(v::HostCall {
                            exchange_id: id,
                            actor: Some(actor),
                            permission_id,
                            command,
                        })
                    },
                    _ => bail!("unexpected native response"),
                }
            } else {
                serde_json::from_slice(&payload).context("decode Steel worker response")?
            };
            drop(payload);
            match response {
                v::RunnerMessage::Ready(_) => bail!("unexpected Ready"),
                v::RunnerMessage::HostCall(c) => {
                    ensure!(
                        !private || v::measure(&c)? > self.limits.ports.frame - 13,
                        "redundant private callback"
                    );
                    let allowed = state.host_call(&c)?;
                    let reply = if allowed {
                        self.boundary(deadline)?;
                        let start = self.now();
                        #[cfg(any(test, feature = "test-support"))]
                        if let Some(observer) = &self.observer {
                            observer(Observation::HostStart(start));
                        }
                        let result = (self.host)(c.actor.flatten(), c.permission_id, c.command);
                        let end = self.now();
                        #[cfg(any(test, feature = "test-support"))]
                        if let Some(observer) = &self.observer {
                            observer(Observation::HostEnd(end));
                        }
                        deadline += end.duration_since(start);
                        result.map_err(|e| format!("{e:#}"))
                    } else {
                        Err("host commands are unavailable during module initialization".into())
                    };
                    let mut r = v::HostReply {
                        exchange_id: c.exchange_id,
                        next_id: state.next_id()?,
                        reply,
                    };
                    if v::measure(&r)? > self.limits.ports.frame - 14 {
                        if self.native
                            && v::measure(&r.reply)? <= self.limits.ports.frame - 14
                            && allowed
                        {
                            state.reply(&r)?;
                            let stage = Staged::Native(
                                control(r.exchange_id, r.next_id),
                                None,
                                self.limits
                                    .codec()
                                    .encode_json(&Request::HostReply(r.reply))?,
                            );
                            self.send_staged(stage, deadline)?;
                            continue;
                        }
                        r.reply=Err("host reply exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB".into());
                    }
                    state.reply(&r)?;
                    let frame = self
                        .limits
                        .codec()
                        .encode_json(&v::HostMessage::HostReply(r))?;
                    if !allowed {
                        let (x, mut io) = self.split();
                        let _ = x.send_forbidden_reply(&mut io, &frame, deadline);
                        bail!("forbidden HostCall")
                    }
                    self.boundary(deadline)?;
                    self.send_frame(&frame, deadline)?;
                },
                v::RunnerMessage::Finished(mut f) => {
                    state.finish_with(&mut f, self.limits.ports)?;
                    let mut binding = None;
                    if let Some(record) = f.worker_init.take() {
                        if record.phase == v::Phase::Bind {
                            let mut eval = v::Finished::success(f.exchange_id, v::Value::Unit);
                            std::mem::swap(&mut eval, &mut f);
                            binding = Some(
                                self.finish_terminal(
                                    &mut Charges::default(),
                                    ResultKind::Lifecycle,
                                    eval,
                                    false,
                                )?
                                .lifecycle(false),
                            );
                        }
                        f.output = record.eval.output;
                        f.diagnostics = record.eval.diagnostics;
                    }
                    let outcome = self.finish_terminal(charges, kind, f, acting)?;
                    self.boundary(deadline)?;
                    self.wire = Some(state);
                    self.binding = binding;
                    return Ok(outcome);
                },
            }
        }
    }
}

impl Charges {
    // Verify private spelling before feeding the decoded result through the
    // same grant, role and charge checks as an ordinary Finished.
    fn native_terminal(
        &self,
        state: &v::Session,
        kind: ResultKind,
        prefix: Option<Arm>,
        finished: Finished,
        limits: compat::Limits,
    ) -> Result<v::Finished> {
        use protocol::Field;
        let Finished {
            result,
            output,
            logs,
        } = finished;
        let marked = matches!(output, Field::Compact(_));
        let text = output.decode(limits.ports.display)?;
        let (arm, encoding) = match (prefix, result) {
            (Some(arm), Arm::Prefixed) => (arm, Encoding::Prefix),
            (None, arm) => {
                let compact = matches!(
                    arm,
                    Arm::CompactErr(_)
                        | Arm::CompactEnt(_)
                        | Arm::Ok(
                            Output::CompactEval(_)
                                | Output::CompactValueString(_)
                                | Output::CompactRld0(_)
                                | Output::CompactRld1(_)
                        )
                );
                (
                    arm.decode(limits.eval)?,
                    if compact {
                        Encoding::Compact
                    } else {
                        Encoding::Plain
                    },
                )
            },
            _ => bail!("missing Steel result reference"),
        };
        arm.validate(kind, encoding == Encoding::Prefix, limits.eval)?;
        if let Arm::Ok(Output::Lifecycle(l)) = &arm {
            ensure!(state.is_worker() || !l.busy, "unexpected busy parent");
        }
        let layout = protocol::layout_with(&arm, self.escaped, &text, &logs, limits)?;
        ensure!(
            layout.encoding == encoding && layout.compact_output == marked,
            "noncanonical native terminal"
        );
        let mut terminal = compat::terminal(
            state.current(),
            state.is_worker(),
            state.expects_names(),
            arm,
            text,
            logs,
        )?;
        if state.evaluating_module()
            && matches!(&terminal.value, Ok(v::Value::Eval(values)) if values.values.is_empty())
        {
            terminal.value = Ok(v::Value::Unit);
        }
        ensure!(
            v::measure(&terminal)? > limits.ports.frame - 13,
            "redundant private result"
        );
        Ok(terminal)
    }

    fn finish_public(
        &mut self,
        kind: ResultKind,
        f: v::Finished,
        acting: bool,
        limits: compat::Limits,
    ) -> Result<Outcome<Output, EvalError>> {
        let unchanged = matches!(f.value, Ok(v::Value::Unchanged));
        let finished = compat::finished(f, kind)?;
        if unchanged {
            self.display = 0;
            self.escaped = 0;
            return self.finish_inner(ResultKind::Lifecycle, None, finished, acting, true, limits);
        }
        self.finish_inner(kind, None, finished, acting, true, limits)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl WorkerRuntime {
    /// Matched, closed test profile on the retained test-only image.
    #[doc(hidden)]
    pub fn reduced_test(
        native: bool,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let path = std::path::PathBuf::from(
            std::env::var_os("YINZ_STEEL_HISTORY").context("missing test image")?,
        );
        let owner = Self::test_owner(&path, "steel_history")?;
        let mut command = Command::new(path);
        command.args(compat::Limits::reduced_args());
        let mut runtime = Self::spawn_mode(
            command,
            Box::new(host),
            Reporter::new(Box::new(sink)),
            true,
            native,
            None,
            None,
            compat::Limits::REDUCED,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            transport::Fixture::Normal,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            None,
        )?;
        runtime.owner = Some(owner);
        Ok(runtime)
    }

    /// Verify the retained file and inherited lease independently of the executable name.
    pub fn owned_test(
        binary: &Path,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let owner = Self::test_owner(binary, "yinz")?;
        let mut worker =
            Self::launch_command(Command::new(binary), true, Default::default(), host, sink)?;
        worker.owner = Some(owner);
        Ok(worker)
    }
    pub(super) fn test_owner(binary: &Path, name: &str) -> Result<(std::fs::File, std::fs::File)> {
        use std::{
            fs::File,
            os::{fd::FromRawFd, unix::fs::MetadataExt},
        };
        let path = binary.canonicalize()?;
        let run = std::path::PathBuf::from(
            std::env::var_os("YINZ_TEST_CACHE_ROOT").context("missing run root")?,
        )
        .canonicalize()?;
        ensure!(
            path == run.join("worker").join(name) && binary.symlink_metadata()?.is_file(),
            "wrong retained image"
        );
        let keys: &[&str] = match name {
            "yinz" => &["YINZ_COMPILATION_WORKER", "YINZ_TEST_WORKER_GENERATION"],
            "steel_history" => &["YINZ_STEEL_HISTORY"],
            _ => bail!("unexpected test worker"),
        };
        for key in keys {
            ensure!(
                std::path::PathBuf::from(std::env::var_os(key).context("missing generation")?)
                    .canonicalize()?
                    == path,
                "mismatched generation"
            )
        }
        let receipt = std::fs::read_to_string(path.with_extension("receipt"))?;
        let (ids, tree) = receipt
            .split_once('\n')
            .context("malformed image receipt")?;
        ensure!(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .context("missing tree")?
                .canonicalize()?
                == Path::new(tree),
            "wrong worktree"
        );
        let image = File::open(&path)?;
        let m = image.metadata()?;
        let fd = ids
            .strip_prefix(&format!("{} {} ", m.dev(), m.ino()))
            .context("stale worker receipt")?
            .parse::<i32>()?;
        let expected = File::open(run.with_extension("lease"))?;
        ensure!(
            matches!(expected.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "expired test lease"
        );
        // SAFETY: fcntl returns a new owned descriptor on success.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        ensure!(copy >= 0, "missing inherited lease");
        let lease = unsafe { File::from_raw_fd(copy) };
        let a = lease.metadata()?;
        let b = expected.metadata()?;
        ensure!(a.dev() == b.dev() && a.ino() == b.ino(), "different lease");
        Ok((image, lease))
    }
}
