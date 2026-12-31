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
    pub(super) fn negotiate(
        &mut self,
        deadline: Instant,
        policy: runner::PostcardPolicy,
    ) -> Result<()> {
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
            let offer_postcard = policy.offer(state.ready());
            let handshake = postcard::Handshake::after_ready(state.ready());
            self.wire = Some(state);
            if offer_postcard && let Some(handshake) = handshake {
                let offer = handshake.offer().context("stage Postcard offer")?;
                self.send_frame(&offer, deadline)?;
                let (x, mut io) = self.split();
                let payload =
                    x.receive(&mut io, deadline, v::FrameCodec::new(handshake.limit()))?;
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

    pub(super) fn stage_call(&self, mut call: v::Call) -> Result<Vec<u8>> {
        if let Some(ready) = self.ready() {
            yinz_plugin_protocol::prepare_provider_event(&self.codec, ready, &mut call.operation);
        }
        let mut message = v::HostMessage::Call(call);
        self.codec.encode_host(&message).or_else(|error| {
            // Before the first write only the body can change. Keep the
            // validated actor, operation, group, generation and grant.
            if matches!(self.codec, postcard::Codec::Postcard(_))
                && let v::HostMessage::Call(call) = &mut message
                && crate::event::postcard_failure(&mut call.operation)?
            {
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
            let response = self
                .codec
                .decode_response(&payload)
                .context("decode runner response")?;
            match response {
                postcard::Response::HostCall(c) => {
                    let origin = c.command.origin();
                    let allowed = state.host_call(&c)?;
                    let next_id = state.next_id()?;
                    let reply = if allowed {
                        self.boundary(deadline)?;
                        let start = self.now();
                        #[cfg(test)]
                        if let Some(observer) = &self.observer {
                            observer(Observation::HostStart(start));
                        }
                        let command = self.codec.pending(&state, c.command);
                        let result = (self.host)(c.actor.flatten(), c.permission_id, command);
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
                    let id = c.exchange_id;
                    let mut success = reply.is_ok();
                    let staged = match reply {
                        Ok(value) => {
                            let value = value.for_runner(&self.codec, state.ready());
                            self.codec.encode_success(id, next_id, value)
                        },
                        Err(error) => self.codec.encode_denial_for(origin, id, next_id, error),
                    };
                    // Substitution is local to staging. Never repeat the effect or a write.
                    let frame = match staged {
                        Ok(frame) => frame,
                        Err(_) => {
                            success = false;
                            let reason = match self.codec {
                                postcard::Codec::Json => "host reply exceeds worker transport limit: serialize runner frame: runner frame exceeds 96 MiB",
                                postcard::Codec::Postcard(_) => "host reply exceeds Postcard transport limits",
                            };
                            self.codec
                                .encode_denial_for(origin, id, next_id, reason.into())
                                .context("stage reply error")?
                        },
                    };
                    state.complete_reply(id, next_id, success)?;
                    if !allowed {
                        let (x, mut io) = self.split();
                        let _ = x.send_forbidden_reply(&mut io, &frame, deadline);
                        bail!("forbidden HostCall")
                    }
                    self.boundary(deadline)?;
                    self.send_frame(&frame, deadline)?;
                },
                postcard::Response::Finished(mut f) => {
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
