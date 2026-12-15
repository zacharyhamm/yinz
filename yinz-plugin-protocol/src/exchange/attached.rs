//! A live Steel session has a single reader and writer, even while an
//! interrupt handle on another thread retires the process.
use super::{steel::SteelIo, *};
use std::process::ExitStatus;
use std::sync::{Mutex, MutexGuard};

#[derive(Clone)]
pub struct RetirementHandle {
    owner: Arc<Mutex<ProcessSupervisor>>,
    stopped: Interrupt,
}

impl RetirementHandle {
    pub(super) fn new(owner: ProcessSupervisor) -> Self {
        Self {
            owner: Arc::new(Mutex::new(owner)),
            stopped: Interrupt::default(),
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, ProcessSupervisor> {
        self.owner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Once latched, a fresh transfer must be refused.
    pub fn stopped(&self) -> bool {
        self.stopped.is_interrupted()
    }

    /// Inspect only a completed cleanup. Never probe or retry on refused admission.
    pub fn reaped_status(&self) -> Option<ExitStatus> {
        self.lock().reaped_status()
    }

    /// Synchronous even between operations. A pending reap retains its
    /// consuming mode and authority across cleanup attempts.
    pub fn retire(&self) -> Retirement {
        self.stopped.interrupt();
        let mut owner = self.lock();
        #[cfg(feature = "test-support")]
        if let Some(observer) = owner.observer.clone() {
            observer.entry(false);
            let report = if owner.reaped_status().is_some() {
                observer.cached(&mut || owner.retire())
            } else {
                owner.retire()
            };
            observer.outcome(&report);
            return report;
        }
        owner.retire()
    }

    /// Probe between exchanges using the same supervisor and terminal latch as I/O.
    pub fn status(&self) -> Result<(), AttachedError> {
        let mut owner = self.owner.lock().map_err(|_| AttachedError::Poisoned)?;
        #[cfg(feature = "test-support")]
        if let Some(observer) = &owner.observer {
            observer.entry(true);
        }
        let result = owner.attached_status();
        if !matches!(result, Ok(None)) {
            self.stopped.interrupt();
        }
        match result {
            Ok(None) if !self.stopped.is_interrupted() => Ok(()),
            Ok(None) => Err(AttachedError::Interrupted),
            Ok(Some(status)) => Err(AttachedError::Exited(status)),
            Err(e) => Err(AttachedError::Status(e)),
        }
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn running(&self) -> io::Result<Option<ExitStatus>> {
        self.lock().attached_status()
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn inspect<T>(&self, f: impl FnOnce(&mut std::process::Child) -> T) -> T {
        f(self.lock().child())
    }
}

/// The typed caller needs the original error, without a shared terminal
/// wrapper. A zero read/write is distinct from a hard I/O error.
#[derive(Debug)]
pub enum AttachedError {
    Frame(FrameError),
    Diagnostic(anyhow::Error),
    Eof,
    Closed,
    Poll(io::Error),
    Status(io::Error),
    Exited(ExitStatus),
    Poisoned,
    Deadline,
    Interrupted,
}

/// Scoped access for a single diagnostic drain.
pub struct DiagnosticPipe<'a> {
    pub stderr: &'a mut ChildStderr,
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub stdout: &'a mut ChildStdout,
}

/// Steel owns the record parser and retains its terminal cause between calls.
pub trait SteelHooks {
    fn live(&mut self, pipe: DiagnosticPipe<'_>) -> anyhow::Result<()>;
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    fn observe(&mut self, _event: Transfer<'_>) -> anyhow::Result<()> {
        Ok(())
    }
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    fn write_limit(&self) -> usize {
        usize::MAX
    }
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    fn fault(&mut self, _stream: Option<PipeStream>) -> io::Result<()> {
        Ok(())
    }
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    fn reserve(
        &mut self,
        _length: usize,
        _growth: usize,
        _capacity: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        Ok(())
    }
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub enum Transfer<'a> {
    Send(Instant),
    Receive(Instant),
    Write(i32, &'a [u8], &'a io::Result<usize>),
    Read(usize, &'a io::Result<usize>, &'a ChildStderr),
    Retained(&'a [u8], usize, usize, &'a ChildStdout),
    Time(Instant, Instant),
    Header(FrameSize),
    Parsed(usize, usize),
    Poll(bool, &'a [libc::pollfd; 3], i32, i32, Instant, Instant),
}

/// Exclusive live transport for a typed Steel session. The caller must retire
/// on a failed transfer or failed typed decode before releasing the pipes.
pub struct AttachedExchange {
    exchange: FrameExchange,
    pending: Vec<u8>,
    unparsed: bool,
    guarded: bool,
    native: bool,
    control: [u8; 20],
    control_used: usize,
}

impl FrameExchange {
    /// Consume a fresh Steel exchange before transferring the first frame.
    pub fn attach(self) -> Result<(AttachedExchange, RetirementHandle), AttachedError> {
        if self.policy != Policy::Steel || !self.fresh {
            return Err(AttachedError::Interrupted);
        }
        let handle = self.owner.clone();
        handle.lock().attached = true;
        Ok((
            AttachedExchange {
                exchange: self,
                pending: Vec::with_capacity(8192),
                unparsed: false,
                guarded: false,
                native: false,
                control: [0; 20],
                control_used: 0,
            },
            handle,
        ))
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn spawn_observed(
        command: Command,
        codec: FrameCodec,
        spawn: impl FnOnce(&mut Command) -> io::Result<std::process::Child>,
        observe: impl FnOnce(u32) -> Arc<dyn crate::supervisor::NativeObserver>,
    ) -> Result<Self, SetupError> {
        let runner = ProcessSupervisor::acquire(
            command,
            spawn,
            #[cfg(test)]
            None,
            |pid| Some(observe(pid)),
        )?;
        Ok(Self::from_runner(runner, codec, Policy::Steel))
    }
}

impl AttachedExchange {
    /// One negotiated record. The inner frame retains the original codec limit.
    pub fn send_native(
        &mut self,
        header: &[u8; 20],
        actor: Option<&[u8; 25]>,
        payload: &[u8],
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<(), AttachedError> {
        let size = self
            .exchange
            .codec
            .checked_size(payload.len())
            .map_err(AttachedError::Frame)?;
        let mut prefix = [0u8; 49];
        prefix[..20].copy_from_slice(header);
        let offset = if let Some(a) = actor {
            prefix[20..45].copy_from_slice(a);
            45
        } else {
            20
        };
        prefix[offset..offset + 4].copy_from_slice(&size.header());
        Operation {
            session: self,
            deadline,
            hooks,
        }
        .send_parts(&prefix[..offset + 4], payload, 0)
    }

    /// Read either public framing or a negotiated Steel correlation header.
    pub fn receive_native(
        &mut self,
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<(Option<[u8; 20]>, Vec<u8>), AttachedError> {
        self.native = true;
        let bytes = self.receive(deadline, hooks)?;
        self.native = false;
        let control = (self.control_used == 20).then_some(self.control);
        self.control_used = 0;
        Ok((control, bytes))
    }

    /// Opt into the typed turn boundary. Raw exchanges keep their read-ahead policy.
    pub fn boundary(
        &mut self,
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<(), AttachedError> {
        self.guarded = true;
        let mut op = Operation {
            session: self,
            hooks,
            deadline,
        };
        op.check_stop()?;
        op.time()?;
        op.quiet()
    }

    pub fn send(
        &mut self,
        payload: &[u8],
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<(), AttachedError> {
        self.send_from(payload, deadline, hooks, 0)
    }

    /// One final diagnostic after a forbidden HostCall. The caller must retire
    /// without reading or granting another turn, even if this write fails.
    pub fn send_forbidden_reply(
        &mut self,
        payload: &[u8],
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<(), AttachedError> {
        let guarded = std::mem::replace(&mut self.guarded, false);
        let result = self.send(payload, deadline, hooks);
        self.guarded = guarded;
        result
    }

    /// Same-build Steel requests only. The prelude is outside the JSON budget.
    pub fn send_acting(
        &mut self,
        prelude: &[u8; 25],
        payload: &[u8],
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<(), AttachedError> {
        let size = self
            .exchange
            .codec
            .checked_size(payload.len())
            .map_err(AttachedError::Frame)?;
        size.frame_len()
            .checked_add(prelude.len())
            .ok_or(AttachedError::Frame(FrameError::UnrepresentableLength))?;
        let mut header = [0; 25 + HEADER_LEN];
        header[..25].copy_from_slice(prelude);
        header[25..].copy_from_slice(&size.header());
        Operation {
            session: self,
            deadline,
            hooks,
        }
        .send_parts(&header, payload, 0)
    }

    fn send_from(
        &mut self,
        payload: &[u8],
        deadline: Instant,
        hooks: &mut impl SteelHooks,
        offset: usize,
    ) -> Result<(), AttachedError> {
        let size = self
            .exchange
            .codec
            .checked_size(payload.len())
            .map_err(AttachedError::Frame)?;
        Operation {
            session: self,
            deadline,
            hooks,
        }
        .send(payload, size, offset)
    }

    pub fn receive(
        &mut self,
        deadline: Instant,
        hooks: &mut impl SteelHooks,
    ) -> Result<Vec<u8>, AttachedError> {
        let mut op = Operation {
            session: self,
            deadline,
            hooks,
        };
        #[cfg(feature = "test-support")]
        op.hooks
            .observe(Transfer::Receive(deadline))
            .map_err(AttachedError::Diagnostic)?;
        op.check_stop()?;
        if let Some(frame) = op.parse()? {
            return Ok(frame);
        }
        op.receive()
    }

    /// Borrow for bounded diagnostic drains on EOF, exit or after retirement.
    pub fn diagnostics(&mut self) -> DiagnosticPipe<'_> {
        DiagnosticPipe {
            stderr: self.exchange.stderr.as_mut().expect("attached stderr"),
            #[cfg(feature = "test-support")]
            stdout: self.exchange.output.as_mut().expect("attached stdout"),
        }
    }
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
impl AttachedExchange {
    pub fn resume_send(
        &mut self,
        payload: &[u8],
        deadline: Instant,
        hooks: &mut impl SteelHooks,
        offset: usize,
    ) -> Result<(), AttachedError> {
        self.send_from(payload, deadline, hooks, offset)
    }
    pub fn pipes(&mut self) -> (&mut ChildStdin, &mut ChildStdout, &mut ChildStderr) {
        let x = &mut self.exchange;
        (
            x.input.as_mut().unwrap(),
            x.output.as_mut().unwrap(),
            x.stderr.as_mut().unwrap(),
        )
    }
    pub fn pending(&self) -> &Vec<u8> {
        &self.pending
    }
    pub fn seed(&mut self, bytes: &[u8]) {
        assert!(bytes.len() <= 8192);
        self.exchange.cursor = Cursor::default();
        self.pending.clear();
        self.pending.extend_from_slice(bytes);
        self.unparsed = true;
    }
    pub fn cursor(&self) -> (usize, usize, Option<usize>) {
        let c = &self.exchange.cursor;
        (c.used, c.body.len(), c.length)
    }
    pub fn body_capacity(&self) -> usize {
        self.exchange.cursor.body.capacity()
    }
}

struct Operation<'a, H> {
    session: &'a mut AttachedExchange,
    hooks: &'a mut H,
    deadline: Instant,
}

impl<H: SteelHooks> Operation<'_, H> {
    fn quiet(&mut self) -> Result<(), AttachedError> {
        let x = &mut self.session.exchange;
        let c = &x.cursor;
        let surplus =
            || AttachedError::Diagnostic(anyhow::anyhow!("unexpected bytes at runner boundary"));
        if self.session.control_used != 0
            || self.session.unparsed
            || !self.session.pending.is_empty()
            || c.used != 0
            || c.length.is_some()
            || !c.body.is_empty()
        {
            return Err(surplus());
        }
        for _ in 0..16 {
            match x.read_stdout(&mut [0; 1]) {
                Ok(0) => return Err(AttachedError::Eof),
                Ok(_) => return Err(surplus()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(AttachedError::Frame(FrameError::ReadHeader(e))),
            }
        }
        Err(AttachedError::Interrupted)
    }
    fn check_stop(&self) -> Result<(), AttachedError> {
        let owner = &self.session.exchange.owner;
        if owner.stopped.is_interrupted() {
            owner.status()?;
        }
        Ok(())
    }

    fn time(&mut self) -> Result<(), AttachedError> {
        #[cfg(not(feature = "test-support"))]
        let now = Instant::now();
        #[cfg(feature = "test-support")]
        let now = self.hooks.now();
        #[cfg(feature = "test-support")]
        self.hooks
            .observe(Transfer::Time(now, self.deadline))
            .map_err(AttachedError::Diagnostic)?;
        if now >= self.deadline {
            return Err(AttachedError::Deadline);
        }
        Ok(())
    }

    fn alive(&mut self) -> Result<(), AttachedError> {
        self.drain()?;
        self.time()?;
        self.session.exchange.owner.status()
    }

    fn poll(&mut self, writing: bool) -> Result<(), AttachedError> {
        let x = &self.session.exchange;
        let mut fds = [
            libc::pollfd {
                fd: if writing {
                    x.input.as_ref().unwrap().as_raw_fd()
                } else {
                    -1
                },
                events: libc::POLLOUT,
                revents: 0,
            },
            libc::pollfd {
                fd: x.output.as_ref().unwrap().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: x.stderr.as_ref().unwrap().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let start = Instant::now();
        let timeout = self
            .deadline
            .saturating_duration_since(start)
            .as_millis()
            .min(10) as i32;
        #[cfg(feature = "test-support")]
        self.hooks.fault(None).map_err(AttachedError::Poll)?;
        let result = x.poll(
            &mut fds,
            &[PipeStream::Stdin, PipeStream::Stdout, PipeStream::Stderr],
            timeout,
            self.deadline,
        );
        #[cfg(feature = "test-support")]
        self.hooks
            .observe(Transfer::Poll(
                writing,
                &fds,
                timeout,
                result.as_ref().map_or(-1, |n| *n as i32),
                start,
                self.deadline,
            ))
            .map_err(AttachedError::Diagnostic)?;
        match result {
            Err(e) if e.kind() != io::ErrorKind::Interrupted => Err(AttachedError::Poll(e)),
            _ => Ok(()),
        }
    }

    // Interpret only admitted bytes. The pending chunk stays intact until a
    // header has passed validation. A header alone requires no body storage.
    fn parse(&mut self) -> Result<Option<Vec<u8>>, AttachedError> {
        let x = &mut self.session.exchange;
        let pending = &mut self.session.pending;
        if !self.session.unparsed {
            return Ok(None);
        }
        if self.session.native && x.cursor.length.is_none() && self.session.control_used < 20 {
            let mut used = self.session.control_used;
            let mut n = 0;
            while used < 20 && n < pending.len() {
                self.session.control[used] = pending[n];
                used += 1;
                n += 1;
                if used == 4 && &self.session.control[..4] != b"YZC1" {
                    x.retain(&self.session.control[..4]);
                    used = 0;
                    break;
                }
            }
            pending.drain(..n);
            self.session.control_used = used;
            if (1..20).contains(&used) {
                self.session.unparsed = false;
                return Ok(None);
            }
        }
        let mut consumed = 0;
        if x.cursor.length.is_none() {
            let n = (HEADER_LEN - x.cursor.used).min(pending.len());
            x.retain(&pending[..n]);
            consumed = n;
            if x.cursor.used == HEADER_LEN {
                let size = x
                    .codec
                    .decode_header(x.cursor.header)
                    .map_err(AttachedError::Frame)?;
                #[cfg(feature = "test-support")]
                self.hooks
                    .observe(Transfer::Header(size))
                    .map_err(AttachedError::Diagnostic)?;
                x.cursor.length = Some(size.payload_len());
            }
        }
        if let Some(len) = x.cursor.length {
            let n = (len - x.cursor.body.len()).min(pending.len() - consumed);
            if x.cursor.body.capacity() - x.cursor.body.len() < n {
                #[cfg(feature = "test-support")]
                self.hooks
                    .reserve(len, n, x.cursor.body.capacity())
                    .map_err(|e| AttachedError::Frame(FrameError::ReadReserve(e)))?;
                x.cursor
                    .body
                    .try_reserve(n)
                    .map_err(|e| AttachedError::Frame(FrameError::ReadReserve(e)))?;
            }
            x.retain(&pending[consumed..consumed + n]);
            consumed += n;
        }
        #[cfg(feature = "test-support")]
        self.hooks
            .observe(Transfer::Parsed(x.cursor.used, x.cursor.body.len()))
            .map_err(AttachedError::Diagnostic)?;
        if x.cursor.ready() {
            pending.drain(..consumed);
            self.session.unparsed = !pending.is_empty();
            return Ok(Some(std::mem::take(&mut x.cursor).body));
        }
        // Keep a lone header visible while waiting for the first body read.
        // The next positive read replaces this chunk. Progress lives in Cursor.
        self.session.unparsed = false;
        if !x.cursor.body.is_empty() {
            pending.clear();
        }
        Ok(None)
    }
}

impl<H: SteelHooks> SteelIo for Operation<'_, H> {
    type Failure = AttachedError;
    fn pre_write(&mut self) -> Result<(), AttachedError> {
        #[cfg(feature = "test-support")]
        self.hooks
            .observe(Transfer::Send(self.deadline))
            .map_err(AttachedError::Diagnostic)?;
        self.check_stop()?;
        self.alive()?;
        if self.session.guarded {
            self.quiet()?;
        }
        self.check_stop()
    }
    fn write_part(&mut self, header: &[u8], payload: &[u8], offset: usize) -> io::Result<usize> {
        let x = &mut self.session.exchange;
        #[cfg(feature = "test-support")]
        self.hooks.fault(Some(PipeStream::Stdin))?;
        #[cfg(feature = "test-support")]
        let (header, payload) = {
            let end = offset.saturating_add(self.hooks.write_limit());
            (
                &header[..end.min(header.len())],
                &payload[..end.saturating_sub(header.len()).min(payload.len())],
            )
        };
        let result = x.write_part(header, payload, offset);
        #[cfg(feature = "test-support")]
        self.hooks
            .observe(Transfer::Write(
                x.input.as_ref().unwrap().as_raw_fd(),
                FrameExchange::part(header, payload, offset),
                &result,
            ))
            .expect("write observation");
        result
    }
    fn write_error(&self, error: Option<io::Error>) -> AttachedError {
        error.map_or(AttachedError::Closed, |e| {
            AttachedError::Frame(FrameError::Write(e))
        })
    }
    fn wait_write(&mut self) -> Result<(), AttachedError> {
        self.poll(true)
    }
    fn drain(&mut self) -> Result<(), AttachedError> {
        self.hooks
            .live(self.session.diagnostics())
            .map_err(AttachedError::Diagnostic)
    }
    fn read(&mut self) -> Result<Progress, AttachedError> {
        let x = &mut self.session.exchange;
        let mut bytes = [0; 8192];
        #[cfg(feature = "test-support")]
        let result = self
            .hooks
            .fault(Some(PipeStream::Stdout))
            .and_then(|()| x.read_stdout(&mut bytes));
        #[cfg(not(feature = "test-support"))]
        let result = x.read_stdout(&mut bytes);
        #[cfg(feature = "test-support")]
        self.hooks
            .observe(Transfer::Read(
                bytes.len(),
                &result,
                x.stderr.as_ref().unwrap(),
            ))
            .map_err(AttachedError::Diagnostic)?;
        match result {
            Ok(0) => Ok(Progress::Eof),
            Ok(n) => {
                self.session.pending.clear();
                self.session.pending.extend_from_slice(&bytes[..n]);
                self.session.unparsed = true;
                #[cfg(feature = "test-support")]
                self.hooks
                    .observe(Transfer::Retained(
                        &self.session.pending,
                        x.cursor.used,
                        x.cursor.body.len(),
                        x.output.as_ref().unwrap(),
                    ))
                    .map_err(AttachedError::Diagnostic)?;
                Ok(Progress::Continue)
            },
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(Progress::Continue),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(Progress::Blocked),
            Err(e) => Err(AttachedError::Frame(if x.cursor.length.is_some() {
                FrameError::ReadBody(e)
            } else {
                FrameError::ReadHeader(e)
            })),
        }
    }
    fn eof(&mut self) -> AttachedError {
        AttachedError::Eof
    }
    fn blocked(&mut self) -> Result<bool, AttachedError> {
        self.alive()?;
        self.poll(false)?;
        Ok(true)
    }
    fn checkpoint(&mut self) -> Result<Option<Vec<u8>>, AttachedError> {
        self.drain()?;
        self.time()?;
        self.check_stop()?;
        self.parse()
    }
}
