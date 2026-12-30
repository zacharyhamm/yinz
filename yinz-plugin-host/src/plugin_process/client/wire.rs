use super::*;

use yinz_plugin_protocol::v1 as v;

pub struct Initialization {
    pub plugin: v::Plugin,
    pub role: v::Role,
    pub server: v::ServerMetadata,
}
impl WorkerRuntime {
    fn boundary(&mut self, deadline: Instant) -> Result<()> {
        let (x, mut io) = self.split();
        x.boundary(&mut io, deadline)
    }
    fn read_public(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        let (x, mut io) = self.split();
        x.receive(&mut io, deadline, v::CODEC)
    }
    pub(super) fn negotiate(&mut self, deadline: Instant, offer_postcard: bool) -> Result<()> {
        let hello = v::Hello::default();
        let mut bytes = vec![];
        let result = (|| {
            let frame = v::CODEC.encode_json(&v::HostMessage::Hello(hello.clone()))?;
            self.boundary(deadline)?;
            self.send_frame(&frame, deadline)?;
            bytes = self.read_public(deadline)?;
            let v::RunnerMessage::Ready(ready) =
                serde_json::from_slice(&bytes).context("decode runner Ready")?
            else {
                bail!("expected Ready")
            };
            let state = v::Session::negotiate(&hello, ready)?;
            self.boundary(deadline)?;
            let handshake = postcard::Handshake::after_ready(state.ready());
            self.wire = Some(state);
            if offer_postcard && let Some(handshake) = handshake {
                let offer = handshake.offer().context("stage Postcard offer")?;
                self.send_frame(&offer, deadline)?;
                let (x, mut io) = self.split();
                let payload =
                    x.receive(&mut io, deadline, v::FrameCodec::new(postcard::MAX_CONTROL))?;
                let choice = handshake
                    .accept_payload(&payload)
                    .map_err(|_| anyhow!("invalid Postcard selection or decline"))?;
                self.boundary(deadline)?;
                if let Some(selection) = &choice {
                    selection.restrict_capabilities(self.wire.as_mut().context("missing Ready")?);
                }
                self.codec = choice.into();
            }
            Ok(())
        })();
        result.with_context(|| hello.diagnostic(&bytes))
    }
    pub fn ready(&self) -> Option<&v::Ready> {
        self.wire.as_ref().map(v::Session::ready)
    }
    pub(super) fn initialize_staged(
        &mut self,
        mut state: v::Session,
        init: v::Initialize,
        deadline: Instant,
    ) -> Result<Outcome<(), EvalError>> {
        state.initialize(&init)?;
        let message = v::HostMessage::Initialize(init);
        let frame = self
            .codec
            .encode_host(&message)
            .context("stage Initialize")
            .inspect_err(|_| self.poison())?;
        let outcome = self.public_exchange(
            state,
            frame,
            deadline,
            ResultKind::Initialize,
            &mut Charges::default(),
        );
        if !matches!(&outcome,Ok(result) if result.result.is_ok())
            || self.wire.as_ref().is_some_and(v::Session::failed)
        {
            self.poison()
        } else {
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

    pub(super) fn stage_call(&self, call: v::Call) -> Result<Vec<u8>> {
        let mut message = v::HostMessage::Call(call);
        self.codec.encode_host(&message).or_else(|error| {
            // Before the first write only the body can change. Keep the
            // validated actor, operation, group, generation and grant.
            if matches!(self.codec, postcard::Codec::Postcard(_))
                && let v::HostMessage::Call(call) = &mut message
                && let v::Operation::Update(event) | v::Operation::Event(event) =
                    &mut call.operation
                && let Some(failure) = crate::event::postcard_failure(&event.event)?
            {
                event.event = failure;
                return self
                    .codec
                    .encode_host(&message)
                    .context("stage completion failure");
            }
            Err(error)
        })
    }

    pub(super) fn public_exchange(
        &mut self,
        mut state: v::Session,
        frame: Vec<u8>,
        mut deadline: Instant,
        kind: ResultKind,
        charges: &mut Charges,
    ) -> Result<Outcome<Output, EvalError>> {
        self.send_frame(&frame, deadline)?;
        loop {
            let payload = self.read_public(deadline)?;
            // The fixed failure fields occupy less than 256 bytes. Only a
            // near-limit request can have a context too large to return.
            let near_limit = payload.len() > postcard::MAX_JSON - 256;
            let response = self
                .codec
                .decode_runner(&payload)
                .context("decode runner response")?;
            drop(payload);
            match response {
                v::RunnerMessage::Ready(_) => bail!("unexpected Ready"),
                v::RunnerMessage::HostCall(c) => {
                    let allowed = state.host_call(&c)?;
                    let reply = if allowed {
                        self.boundary(deadline)?;
                        let start = self.now();
                        #[cfg(test)]
                        if let Some(observer) = &self.observer {
                            observer(Observation::HostStart(start));
                        }
                        let result = if near_limit
                            && let postcard::Codec::Postcard(selection) = &self.codec
                        {
                            crate::event::check_postcard_completion(
                                &c.command,
                                selection,
                                state.is_worker(),
                            )
                        } else {
                            Ok(())
                        }
                        .and_then(|()| (self.host)(c.actor.flatten(), c.permission_id, c.command));
                        let end = self.now();
                        #[cfg(test)]
                        if let Some(observer) = &self.observer {
                            observer(Observation::HostEnd(end));
                        }
                        deadline += end.duration_since(start);
                        result.map_err(|e| format!("{e:#}"))
                    } else {
                        Err("host commands are unavailable during module initialization".into())
                    };
                    let next_id = state.next_id()?;
                    let response = |reply| {
                        v::HostMessage::HostReply(v::HostReply {
                            exchange_id: c.exchange_id,
                            next_id,
                            reply,
                        })
                    };
                    let mut message = response(reply);
                    // Only a local staging failure permits substitution. The
                    // command already ran and must never be dispatched again.
                    let frame = match self.codec.encode_host(&message) {
                        Ok(frame) => frame,
                        Err(_) => {
                            let reason = match self.codec {
                                postcard::Codec::Json => "host reply exceeds worker transport limit: serialize runner frame: runner frame exceeds 96 MiB",
                                postcard::Codec::Postcard(_) => "host reply exceeds Postcard transport limits",
                            };
                            message = response(Err(reason.into()));
                            self.codec
                                .encode_host(&message)
                                .context("stage reply error")?
                        },
                    };
                    let v::HostMessage::HostReply(r) = message else {
                        unreachable!()
                    };
                    state.reply(&r)?;
                    if !allowed {
                        let (x, mut io) = self.split();
                        let _ = x.send_forbidden_reply(&mut io, &frame, deadline);
                        bail!("forbidden HostCall")
                    }
                    self.boundary(deadline)?;
                    self.send_frame(&frame, deadline)?;
                },
                v::RunnerMessage::Finished(mut f) => {
                    self.codec.finish(&mut state, &mut f, v::PORTS)?;
                    let mut binding = None;
                    if let Some(record) = f.worker_init.take() {
                        if record.phase == v::Phase::Bind {
                            let id = f.exchange_id;
                            let eval =
                                std::mem::replace(&mut f, v::Finished::success(id, v::Value::Unit));
                            binding = Some(
                                Charges::default()
                                    .ordinary(ResultKind::Lifecycle, eval)?
                                    .ordinary()
                                    .map_result(|r| match r? {
                                        Output::Lifecycle(s) => Ok(s),
                                        _ => bail!("expected lifecycle result"),
                                    }),
                            );
                        }
                        f.output = record.eval.output;
                        f.diagnostics = record.eval.diagnostics;
                    }
                    let outcome = charges.ordinary(kind, f)?;
                    self.boundary(deadline)?;
                    self.wire = Some(state);
                    self.binding = binding;
                    return Ok(outcome);
                },
            }
        }
    }
}
