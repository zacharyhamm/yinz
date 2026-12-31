use crate::{
    capture::{fail, Display},
    v1::*,
    Error, Plugin,
};
use std::io::{self, Read, Write};
use yinz_plugin_protocol::postcard::{
    CallbackSuccess, Codec, ExpectedReply, Handshake, Request, Startup, CAPABILITY,
    MESSAGE_CAPABILITY,
};

pub(crate) trait Transport: Read + Write {
    type Output: Display;
    fn postcard(&self) -> bool {
        false
    }
    fn capture(&self, limit: usize) -> io::Result<Self::Output>;
    fn boundary(&mut self) -> io::Result<()>;
    fn reclaim_memory() {}
}

fn receive(io: &mut impl Transport, codec: &Codec) -> Result<Option<HostMessage>, Error> {
    let mut first = [0];
    match io.read(&mut first).map_err(Error::wire)? {
        0 => Ok(None),
        _ => {
            #[cfg(all(
                feature = "test-support",
                any(target_os = "linux", target_os = "macos")
            ))]
            let _decode = crate::delivery_probe::receive();
            let payload = CODEC
                .read_payload(&mut first.as_slice().chain(&mut *io))
                .map_err(Error::wire)?;
            let message = codec.decode_host(&payload).map_err(Error::wire)?;
            #[cfg(all(
                feature = "test-support",
                any(target_os = "linux", target_os = "macos")
            ))]
            drop(_decode);
            io.boundary().map_err(Error::wire)?;
            Ok(Some(message))
        },
    }
}
fn send(io: &mut impl Transport, frame: &[u8]) -> Result<(), Error> {
    io.boundary()
        .and_then(|()| io.write_all(frame))
        .and_then(|()| io.flush())
        .map_err(Error::wire)
}

pub(crate) struct Wire<T> {
    pub io: T,
    pub session: Session,
    codec: Codec,
    pub limits: PortLimits,
    pub ceiling: u64,
    failure: Option<Error>,
}

fn successor(current: u64, ceiling: u64) -> Option<u64> {
    current.checked_add(1).filter(|id| *id <= ceiling)
}

impl<T: Transport> Wire<T> {
    pub fn open<P: Plugin>(mut io: T, workers: bool) -> Result<(Self, Initialize), Error> {
        let Some(HostMessage::Hello(hello)) = receive(&mut io, &Codec::Json)? else {
            return Err(Error::wire("expected Hello"));
        };
        hello.validate().map_err(Error::wire)?;
        let mut capabilities = P::CAPABILITIES.names();
        capabilities.push(yinz_plugin_protocol::PROVIDER_ENVIRONMENT.into());
        if workers {
            capabilities.extend(["workers", "describe", "describe-names"].map(String::from));
        }
        if io.postcard() {
            capabilities.extend([CAPABILITY, MESSAGE_CAPABILITY].map(String::from));
        }
        let ready = Ready {
            exchange_id: 1,
            version: VERSION,
            runner: Identity {
                name: env!("CARGO_PKG_NAME").into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            capabilities,
        };
        let mut session = Session::negotiate(&hello, ready.clone()).map_err(Error::wire)?;
        send(
            &mut io,
            &CODEC
                .encode_json(&RunnerMessage::Ready(ready))
                .map_err(Error::wire)?,
        )?;
        let start = Startup::read(&mut io, Handshake::after_ready(session.ready()))
            .map_err(|_| Error::wire("invalid startup frame"))?;
        io.boundary().map_err(Error::wire)?;
        let (codec, init) = match start {
            Startup::Initialize(init) => (Codec::Json, init),
            Startup::Response(frame, selection) => {
                send(&mut io, &frame)?;
                // A runner negotiates once. Release the temporary layouts and inventories
                // before the plugin starts allocating long-lived state.
                drop(frame);
                T::reclaim_memory();
                if let Some(negotiated) = &selection {
                    negotiated.restrict_capabilities(&mut session);
                }
                let codec = selection.into();
                let Some(HostMessage::Initialize(init)) = receive(&mut io, &codec)? else {
                    return Err(Error::wire("expected Initialize"));
                };
                (codec, init)
            },
        };
        session.initialize(&init).map_err(Error::wire)?;
        let wire = Self {
            io,
            session,
            codec,
            limits: PORTS,
            ceiling: u64::MAX,
            failure: None,
        };
        Ok((wire, init))
    }
    fn check(&self) -> Result<(), Error> {
        match &self.failure {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
    fn begin_exchange(&mut self) -> Result<(), Error> {
        self.check()?;
        self.failure = Some(Error::wire("incomplete exchange"));
        Ok(())
    }
    pub fn next(&mut self) -> Result<Option<Call>, Error> {
        self.begin_exchange()?;
        let call = match receive(&mut self.io, &self.codec)? {
            None => {
                self.failure = None;
                return Ok(None);
            },
            Some(HostMessage::Call(call)) => call,
            _ => return Err(Error::wire("expected Call")),
        };
        if successor(self.session.current(), self.ceiling) != Some(call.exchange_id) {
            return Err(Error::wire("invalid call grant"));
        }
        match call.operation {
            Operation::Describe(_) | Operation::DescribeMap { .. } => self
                .session
                .ready()
                .require("describe")
                .map_err(Error::wire)?,
            Operation::DescribeNames => self
                .session
                .ready()
                .require("describe-names")
                .map_err(Error::wire)?,
            _ => {},
        }
        self.session.call(&call).map_err(Error::wire)?;
        self.failure = None;
        Ok(Some(call))
    }
    /// A terminal consumes the current grant, even at the ceiling. Only
    /// staging failures can be replaced. Never retry a write or a flush.
    pub fn finish(&mut self, finished: Finished) -> Result<bool, Error> {
        self.begin_exchange()?;
        let mut f = finished;
        let mut shortened = false;
        loop {
            let mut staged = self.session.clone();
            self.codec
                .finish(&mut staged, &mut f, self.limits)
                .map_err(Error::wire)?;
            let success = f.value.is_ok();
            let message = RunnerMessage::Finished(f);
            let error = match self.codec.encode_runner(&message, self.limits.frame) {
                Ok(frame) => {
                    send(&mut self.io, &frame)?;
                    self.session = staged;
                    self.failure = None;
                    return Ok(success);
                },
                Err(e) => e,
            };
            let RunnerMessage::Finished(mut retry) = message else {
                return Err(Error::wire(error));
            };
            // A short error keeps both captures whenever possible. Display
            // can exceed the frame by itself after JSON escaping, whereas
            // even a fully escaped diagnostic port fits the production cap.
            if !shortened {
                shortened = true;
                fail(&mut retry, "result exceeds frame limit".into());
            } else if retry.output != Port::default() {
                retry.output = Port::default();
                fail(&mut retry, "frame limit exceeded, output discarded".into());
            } else if retry.diagnostics != Port::default() {
                retry.diagnostics = Port::default();
                fail(
                    &mut retry,
                    "frame limit exceeded, captures discarded".into(),
                );
            } else {
                return Err(Error::wire(error));
            }
            f = retry;
        }
    }
}

/// The payload can be staged before its subscription. The session still
/// validates the actual grant at send time, after the subscription reply.
pub(crate) struct Prepared {
    call: HostCall<ExpectedReply>,
    frame: Vec<u8>,
}

pub(crate) trait Callback {
    fn check(&self) -> Result<(), Error>;
    fn frame_limit(&self) -> usize;
    fn prepare(
        &self,
        actor: &Actor,
        command: Request,
        permission_id: Option<String>,
        after_subscription: bool,
    ) -> Result<Prepared, Error>;
    fn exchange(&mut self, prepared: Prepared) -> Result<CallbackSuccess, Error>;
    fn raw_success(&mut self, success: CallbackSuccess) -> Result<Json, Error>;
    fn callback(
        &mut self,
        actor: &Actor,
        command: Request,
        permission_id: Option<String>,
    ) -> Result<CallbackSuccess, Error> {
        let prepared = self.prepare(actor, command, permission_id, false)?;
        self.exchange(prepared)
    }
}
impl<T: Transport> Callback for Wire<T> {
    fn check(&self) -> Result<(), Error> {
        Wire::check(self)
    }
    fn frame_limit(&self) -> usize {
        self.limits.frame
    }
    fn raw_success(&mut self, success: CallbackSuccess) -> Result<Json, Error> {
        // The envelope can be valid while the deferred payload still fails
        // JSON decoding. Raw callers treat that as a terminal wire error.
        success
            .raw()
            .map_err(Error::wire)
            .inspect_err(|e| self.failure = Some(e.clone()))
    }
    fn prepare(
        &self,
        actor: &Actor,
        command: Request,
        permission_id: Option<String>,
        after_subscription: bool,
    ) -> Result<Prepared, Error> {
        self.check()?;
        if !self.session.allows_host() {
            return Err(Error::local("no callback authority"));
        }
        let mut exchange_id = self.session.current();
        if after_subscription {
            exchange_id = successor(exchange_id, self.ceiling).ok_or(Error::GrantExhausted)?;
        }
        successor(exchange_id, self.ceiling).ok_or(Error::GrantExhausted)?;
        let (call, frame) = self
            .codec
            .prepare_callback(
                &self.session,
                HostCall {
                    exchange_id,
                    actor: Some(Some(actor.clone())),
                    command,
                    permission_id,
                },
                self.limits.frame,
            )
            .map_err(Error::local)?;
        Ok(Prepared { call, frame })
    }
    fn exchange(&mut self, Prepared { call, frame }: Prepared) -> Result<CallbackSuccess, Error> {
        self.check()?;
        let next = successor(call.exchange_id, self.ceiling).ok_or(Error::GrantExhausted)?;
        let mut staged = self.session.clone();
        if !staged.host_call(&call).map_err(Error::local)? {
            return Err(Error::local("forbidden callback"));
        }

        // Even a hook which catches an error cannot write again until a
        // complete reply has transferred ownership of the next grant.
        self.begin_exchange()?;
        let mut exchange = || -> Result<HostReply<CallbackSuccess>, Error> {
            send(&mut self.io, &frame)?;
            let payload = CODEC.read_payload(&mut self.io).map_err(Error::wire)?;
            let reply = self
                .codec
                .decode_answer(&payload, &call.command)
                .map_err(Error::wire)?;
            self.io.boundary().map_err(Error::wire)?;
            if reply.next_id != next {
                return Err(Error::wire("invalid reply successor"));
            }
            staged.accept_reply(&reply).map_err(Error::wire)?;
            Ok(reply)
        };
        let reply = exchange().inspect_err(|e| self.failure = Some(e.clone()))?;
        self.session = staged;
        self.failure = None;
        reply.reply.map_err(Error::Host)
    }
}
#[cfg(test)]
#[path = "unit/wire.rs"]
mod tests;
