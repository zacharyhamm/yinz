//! Clients and drivers for the private graphical publisher fixtures. Every helper here is an
//! independent desktop client or a raw control driver; none reuses the publisher's serving
//! code.
use super::lease;
pub use super::lease::{DesktopIdentity, LeaseState, LeaseStatus, ProcessIdentity, PublisherLease};
use super::protocol::{self, Frame, FrameReader, Kind};
use super::{PublisherHandle, SettleOutcome};
use crate::input::clipboard::ClipboardTarget;
use crate::input::clipboard_context::{self, Binding, DesktopContext, DisplayEnv, WindowBackend};
use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, Property, Window,
            WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};
use yinz_runtime::errors::prelude::*;

/// A clipboard binding derived from a real connection to a fixture display, through the same
/// derivation a window uses for its own connection, with the display server behind it.
#[derive(Clone, Debug)]
pub struct FixtureBinding(pub(crate) Binding, pub(crate) Option<ProcessIdentity>);

impl FixtureBinding {
    pub fn x11(display: &str) -> Result<Self> {
        let (connection, _) =
            x11rb::connect(Some(display)).context("connect the fixture binding to X11")?;
        let fd = connection.stream().as_fd();
        let peer = clipboard_context::peer_of(fd);
        let server = super::display_server_of(fd);
        let env = DisplayEnv {
            display: Some(display.into()),
            ..Default::default()
        };
        Ok(Self(
            clipboard_context::derive(WindowBackend::X11, peer, &env, None),
            server,
        ))
    }

    pub fn wayland(runtime_dir: &Path, name: &str) -> Result<Self> {
        let stream = UnixStream::connect(runtime_dir.join(name))
            .context("connect the fixture binding to Wayland")?;
        let connection = wayland_client::Connection::from_socket(stream)
            .context("open the fixture Wayland connection")?;
        let display = connection.backend();
        let fd = display.poll_fd();
        let peer = clipboard_context::peer_of(fd);
        let server = super::display_server_of(fd);
        let globals = clipboard_context::probe_wayland(&connection);
        let env = DisplayEnv {
            wayland_display: Some(name.into()),
            runtime_dir: Some(runtime_dir.into()),
            ..Default::default()
        };
        Ok(Self(
            clipboard_context::derive(WindowBackend::Wayland, peer, &env, Some(globals)),
            server,
        ))
    }

    pub fn refused(reason: &str) -> Self {
        Self(Binding::Refused(reason.into()), None)
    }

    pub fn describe(&self) -> serde_json::Value {
        match &self.0 {
            Binding::Bound(context) => serde_json::to_value(context).unwrap_or_default(),
            Binding::Refused(reason) => serde_json::json!({ "refused": reason }),
        }
    }

    pub(crate) fn context(&self) -> Result<&DesktopContext> {
        match &self.0 {
            Binding::Bound(context) => Ok(context),
            Binding::Refused(reason) => bail!("the fixture binding was refused: {reason}"),
        }
    }

    /// The identity a window on this binding presents to a lease claim.
    pub fn desktop(&self) -> Result<DesktopIdentity> {
        Ok(DesktopIdentity {
            context: self.context()?.clone(),
            server: self
                .1
                .context("the fixture display server cannot be identified")?,
        })
    }
}

/// A raw publisher process driven frame by frame, as a misbehaving or scripted controller.
pub struct RawPublisher {
    control: UnixStream,
    reader: FrameReader,
    pid: nix::unistd::Pid,
    reaped: bool,
}

/// One reply from a raw publisher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ready { pid: u32 },
    Written { id: u32, outcome: u8 },
    Lost { target: ClipboardTarget },
    Settled { owned: u8 },
    Idle { last: u32 },
    Refused(String),
}

impl RawPublisher {
    pub fn spawn(executable: &Path, binding: &FixtureBinding) -> Result<Self> {
        let context = binding.context()?.clone();
        let (mut control, peer) = UnixStream::pair().context("create raw publisher channel")?;
        let mut command = Command::new(executable);
        command
            .arg(super::ARG)
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .env_remove("WAYLAND_SOCKET");
        match &context {
            DesktopContext::X11 { display } => {
                command
                    .env("DISPLAY", display)
                    .env_remove("WAYLAND_DISPLAY");
            },
            DesktopContext::Wayland { socket, .. } => {
                command.env("WAYLAND_DISPLAY", socket).env_remove("DISPLAY");
            },
        }
        // SAFETY: setsid is async-signal-safe and touches only the forked child.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid()
                    .map(drop)
                    .map_err(std::io::Error::from)
            });
        }
        let child = command.spawn().context("start a raw clipboard publisher")?;
        let pid = nix::unistd::Pid::from_raw(child.id() as i32);
        drop(child);
        control
            .set_nonblocking(true)
            .context("make raw publisher control nonblocking")?;
        protocol::write_frame(
            &mut control,
            &protocol::hello(&context)?,
            Instant::now() + protocol::FRAME_DEADLINE,
        )?;
        let mut publisher = Self {
            control,
            reader: FrameReader::default(),
            pid,
            reaped: false,
        };
        match publisher.reply(Duration::from_secs(5))? {
            Reply::Ready { pid: reported } if reported == pid.as_raw() as u32 => Ok(publisher),
            other => bail!("raw publisher did not start: {other:?}"),
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid.as_raw() as u32
    }

    pub fn write(&mut self, target: ClipboardTarget, id: u32, text: &str) -> Result<()> {
        protocol::write_frame(
            &mut self.control,
            &Frame::new(
                Kind::Write,
                protocol::target_byte(target),
                id,
                text.as_bytes().to_vec(),
            ),
            Instant::now() + Duration::from_secs(5),
        )
    }

    /// Send a Write header announcing `announced` bytes but only `sent` of them.
    pub fn partial_write(
        &mut self,
        target: ClipboardTarget,
        id: u32,
        announced: usize,
        sent: &[u8],
    ) -> Result<()> {
        let header =
            protocol::encode_header(Kind::Write, protocol::target_byte(target), id, announced);
        protocol::write_parts(
            &mut self.control,
            &[&header, sent],
            Instant::now() + Duration::from_secs(5),
        )
    }

    pub fn settle(&mut self) -> Result<()> {
        protocol::write_frame(
            &mut self.control,
            &Frame::new(Kind::Settle, 0, 0, vec![]),
            Instant::now() + Duration::from_secs(5),
        )
    }

    pub fn shutdown(&mut self) -> Result<()> {
        protocol::write_frame(
            &mut self.control,
            &Frame::new(Kind::Shutdown, 0, 0, vec![]),
            Instant::now() + Duration::from_secs(5),
        )
    }

    pub fn reply(&mut self, timeout: Duration) -> Result<Reply> {
        let frame = protocol::read_frame(
            &mut self.control,
            &mut self.reader,
            Instant::now() + timeout,
        )?;
        Ok(match frame.kind {
            Kind::Ready => Reply::Ready { pid: frame.id },
            Kind::Written => Reply::Written {
                id: frame.id,
                outcome: frame.payload.first().copied().unwrap_or(2),
            },
            Kind::Lost => Reply::Lost {
                target: protocol::decode_target(frame.target).context("lost target")?,
            },
            Kind::Settled => Reply::Settled {
                owned: frame.payload.first().copied().unwrap_or(0),
            },
            Kind::Idle => Reply::Idle { last: frame.id },
            Kind::Refused => Reply::Refused(String::from_utf8_lossy(&frame.payload).into()),
            other => bail!("unexpected publisher reply {other:?}"),
        })
    }

    /// The next reply other than Idle.
    pub fn reply_skipping_idle(&mut self, timeout: Duration) -> Result<Reply> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.reply(deadline.saturating_duration_since(Instant::now()))? {
                Reply::Idle { .. } => {},
                other => return Ok(other),
            }
        }
    }

    /// Close the control channel without Shutdown.
    pub fn close(&mut self) {
        let _ = self.control.shutdown(std::net::Shutdown::Both);
    }

    /// Whether the publisher exited within `timeout`; reaps it.
    pub fn wait_exit(&mut self, timeout: Duration) -> bool {
        self.reaped = wait_exit(self.pid, timeout);
        self.reaped
    }

    /// Open descriptors of the publisher process.
    pub fn fd_count(&self) -> Result<usize> {
        fd_count(self.pid())
    }
}

impl Drop for RawPublisher {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = nix::sys::signal::kill(self.pid, nix::sys::signal::Signal::SIGKILL);
            let _ = nix::sys::wait::waitpid(self.pid, None);
        }
    }
}

fn wait_exit(pid: nix::unistd::Pid, timeout: Duration) -> bool {
    use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
    let deadline = Instant::now() + timeout;
    loop {
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            },
            Ok(WaitStatus::StillAlive) => return false,
            Err(nix::errno::Errno::EINTR) => {},
            _ => return true,
        }
    }
}

/// Open descriptors of process `pid`.
pub fn fd_count(pid: u32) -> Result<usize> {
    Ok(std::fs::read_dir(format!("/proc/{pid}/fd"))
        .context("list publisher descriptors")?
        .count())
}

/// Whether process `pid` still exists (including as a zombie).
pub fn process_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// The window's controller, driven directly for the #333 lease seams.
pub struct FixtureHandle(Option<PublisherHandle>);

/// A provisional claim on a fixture lease.
pub struct FixtureClaim(lease::Provisional);

impl FixtureClaim {
    pub fn pid(&self) -> u32 {
        self.0.pid()
    }

    pub fn owned(&self) -> Vec<ClipboardTarget> {
        self.0.owned()
    }

    /// Activate and control the publisher from here.
    pub fn activate(self, binding: &FixtureBinding) -> Result<FixtureHandle> {
        Ok(FixtureHandle(Some(
            self.0.activate(binding.context()?.clone())?,
        )))
    }

    /// Activate and install the leased publisher in a window's `clipboard`; its held copies
    /// go to it.
    pub(crate) fn adopt_into(
        self,
        clipboard: &mut crate::input::clipboard::Clipboard,
        binding: &FixtureBinding,
    ) -> Result<()> {
        let context = binding.context()?.clone();
        let handle = self.0.activate(context.clone())?;
        clipboard.adopt(handle, context);
        Ok(())
    }
}

impl FixtureHandle {
    pub fn new(executable: &Path, binding: &FixtureBinding) -> Result<Self> {
        let context = binding.context()?.clone();
        Ok(Self(Some(PublisherHandle::new(
            executable.into(),
            context,
        )?)))
    }

    fn handle(&self) -> &PublisherHandle {
        self.0.as_ref().expect("live fixture handle")
    }

    pub fn copy(&self, target: ClipboardTarget, text: &str) {
        self.handle().submit(target, text);
    }

    pub fn pid(&self) -> Option<u32> {
        self.handle().pid()
    }

    /// Whether a copy is held for a prepared lease.
    pub fn held(&self) -> bool {
        self.handle().held()
    }

    /// Settle within `timeout`; the owned targets, or a description of the failure.
    pub fn settle(&self, timeout: Duration) -> std::result::Result<Vec<ClipboardTarget>, String> {
        match self.handle().settle(Instant::now() + timeout) {
            SettleOutcome::Settled { owned } => Ok(owned),
            other => Err(format!("{other:?}")),
        }
    }

    pub fn prepare(
        &self,
        operation: uuid::Uuid,
        grace: Duration,
        endpoint_root: &Path,
    ) -> Result<PublisherLease> {
        self.handle().prepare_lease(
            operation,
            grace,
            endpoint_root,
            Instant::now() + Duration::from_secs(5),
        )
    }

    pub fn cancel(&self) -> Result<()> {
        self.handle()
            .cancel_lease(Instant::now() + Duration::from_secs(5))
    }

    /// Release for exec, then drop the controller without Shutdown.
    pub fn release(
        mut self,
        record: &Path,
        source_client: u32,
    ) -> std::result::Result<(), (Self, anyhow::Error)> {
        let handle = self.0.take().expect("live fixture handle");
        match handle.release_for_exec(
            record,
            yinz_types::data::ClientId::new(source_client),
            Instant::now() + Duration::from_secs(5),
        ) {
            Ok(()) => Ok(()),
            Err(error) => Err((Self(Some(handle)), error)),
        }
    }

    pub fn close_recovery(&self) -> Result<()> {
        self.handle()
            .close_recovery(Instant::now() + Duration::from_secs(5))
    }
}

/// Claim `lease` for `ticket` from a window on `desktop`.
pub fn claim_lease(
    lease: &PublisherLease,
    ticket: &yinz_client::update::resume::AttemptTicket,
    desktop: &DesktopIdentity,
) -> Result<FixtureClaim> {
    lease::claim(lease, ticket, desktop).map(FixtureClaim)
}

/// The lease's state as the publisher reports it.
pub fn lease_status(lease: &PublisherLease) -> Result<LeaseStatus> {
    lease::status(lease)
}

/// The typed refusal in a lease error, as its JSON name.
pub fn lease_refusal(error: &anyhow::Error) -> Option<String> {
    lease::refusal(error)
        .and_then(|refusal| serde_json::to_value(refusal).ok())
        .map(|value| match value {
            serde_json::Value::String(name) => name,
            other => other.to_string(),
        })
}

/// What an independent X11 reader saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X11Read {
    pub text: Option<String>,
    /// Whether the owner answered with an INCR property.
    pub incr: bool,
    /// This reader connection's core maximum request length, in bytes.
    pub core_limit: usize,
}

struct Reader {
    connection: RustConnection,
    window: Window,
    property: Atom,
    incr: Atom,
    utf8: Atom,
    clipboard: Atom,
}

impl Reader {
    fn connect(display: &str) -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(Some(display)).context("connect a fixture X11 client")?;
        let root = connection.setup().roots[screen].root;
        let window = connection.generate_id()?;
        connection
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        let atom = |name: &[u8]| -> Result<Atom> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        Ok(Self {
            property: atom(b"YINZ_FIXTURE_READ")?,
            incr: atom(b"INCR")?,
            utf8: atom(b"UTF8_STRING")?,
            clipboard: atom(b"CLIPBOARD")?,
            connection,
            window,
        })
    }

    fn selection(&self, target: ClipboardTarget) -> Atom {
        match target {
            ClipboardTarget::Regular => self.clipboard,
            ClipboardTarget::Primary => AtomEnum::PRIMARY.into(),
        }
    }

    fn next_event(&self, deadline: Instant) -> Result<Event> {
        loop {
            if let Some(event) = self.connection.poll_for_event()? {
                return Ok(event);
            }
            anyhow::ensure!(Instant::now() < deadline, "fixture X11 client timed out");
            protocol::wait(
                self.connection.stream(),
                nix::poll::PollFlags::POLLIN,
                deadline,
            )?;
        }
    }

    fn request(&self, target: ClipboardTarget) -> Result<()> {
        self.connection
            .delete_property(self.window, self.property)?;
        self.connection.convert_selection(
            self.window,
            self.selection(target),
            self.utf8,
            self.property,
            x11rb::CURRENT_TIME,
        )?;
        self.connection.flush()?;
        Ok(())
    }

    fn take_property(&self) -> Result<x11rb::protocol::xproto::GetPropertyReply> {
        Ok(self
            .connection
            .get_property(
                true,
                self.window,
                self.property,
                AtomEnum::ANY,
                0,
                u32::MAX / 4,
            )?
            .reply()?)
    }

    fn read(&self, target: ClipboardTarget, timeout: Duration) -> Result<X11Read> {
        let deadline = Instant::now() + timeout;
        let core_limit = usize::from(self.connection.setup().maximum_request_length) * 4;
        self.request(target)?;
        let notify = loop {
            if let Event::SelectionNotify(event) = self.next_event(deadline)?
                && event.requestor == self.window
            {
                break event;
            }
        };
        if notify.property == x11rb::NONE {
            return Ok(X11Read {
                text: None,
                incr: false,
                core_limit,
            });
        }
        let first = self.take_property()?;
        if first.type_ != self.incr {
            return Ok(X11Read {
                text: Some(String::from_utf8(first.value).context("fixture read UTF-8")?),
                incr: false,
                core_limit,
            });
        }
        let mut bytes = Vec::new();
        loop {
            match self.next_event(deadline)? {
                Event::PropertyNotify(event)
                    if event.window == self.window
                        && event.atom == self.property
                        && event.state == Property::NEW_VALUE =>
                {
                    let chunk = self.take_property()?;
                    if chunk.value.is_empty() {
                        break;
                    }
                    bytes.extend_from_slice(&chunk.value);
                },
                _ => {},
            }
        }
        Ok(X11Read {
            text: Some(String::from_utf8(bytes).context("fixture INCR read UTF-8")?),
            incr: true,
            core_limit,
        })
    }
}

/// Read `target` on `display` as an independent client.
pub fn x11_read(display: &str, target: ClipboardTarget, timeout: Duration) -> Result<X11Read> {
    Reader::connect(display)?.read(target, timeout)
}

/// The owner window of `target` on `display`, 0 for none.
pub fn x11_owner(display: &str, target: ClipboardTarget) -> Result<u32> {
    let reader = Reader::connect(display)?;
    Ok(reader
        .connection
        .get_selection_owner(reader.selection(target))?
        .reply()?
        .owner)
}

/// Start reading `target`, take the INCR announcement and then never delete the property,
/// holding the connection for `hold`. Returns whether the owner started INCR.
pub fn x11_stall_incr(display: &str, target: ClipboardTarget, hold: Duration) -> Result<bool> {
    let reader = Reader::connect(display)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    reader.request(target)?;
    let notify = loop {
        if let Event::SelectionNotify(event) = reader.next_event(deadline)?
            && event.requestor == reader.window
        {
            break event;
        }
    };
    let incr = notify.property != x11rb::NONE
        && reader
            .connection
            .get_property(false, reader.window, reader.property, AtomEnum::ANY, 0, 1)?
            .reply()?
            .type_
            == reader.incr;
    std::thread::sleep(hold);
    Ok(incr)
}

/// Take `target` on `display` as a competing owner, which serves nothing.
pub fn x11_take(display: &str, target: ClipboardTarget) -> Result<()> {
    x11_hold(display, target).map(drop)
}

/// An independent X11 owner of a selection, until dropped.
pub struct X11Owner(Reader);

impl X11Owner {
    pub fn window(&self) -> u32 {
        self.0.window
    }
}

/// Take `target` as an independent X11 client and keep it.
pub fn x11_hold(display: &str, target: ClipboardTarget) -> Result<X11Owner> {
    let reader = Reader::connect(display)?;
    reader.connection.change_property8(
        x11rb::protocol::xproto::PropMode::APPEND,
        reader.window,
        reader.property,
        AtomEnum::STRING,
        &[],
    )?;
    reader.connection.flush()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let time = loop {
        if let Event::PropertyNotify(event) = reader.next_event(deadline)?
            && event.window == reader.window
        {
            break event.time;
        }
    };
    let selection = reader.selection(target);
    reader
        .connection
        .set_selection_owner(reader.window, selection, time)?;
    let owner = reader
        .connection
        .get_selection_owner(selection)?
        .reply()?
        .owner;
    anyhow::ensure!(
        owner == reader.window,
        "the competing owner did not take the selection"
    );
    Ok(X11Owner(reader))
}

/// Whether child `pid` exited within `timeout`; reaps it. Only for this process's children.
pub fn wait_child_exit(pid: u32, timeout: Duration) -> bool {
    wait_exit(nix::unistd::Pid::from_raw(pid as i32), timeout)
}

/// A lease-carrying window's clipboard (#333): the production [`Clipboard`] marked as awaiting
/// adoption before it binds, so copies made while its claim is provisional are held and no
/// competing owner starts.
pub struct LeaseWindow(crate::input::clipboard::Clipboard);

impl LeaseWindow {
    pub fn new(binding: &FixtureBinding, executable: &Path) -> Self {
        let mut clipboard = crate::input::clipboard::Clipboard::in_memory();
        clipboard.serve_from(executable.to_owned());
        clipboard.await_adoption();
        clipboard.bind(binding.0.clone(), binding.1, true);
        Self(clipboard)
    }

    /// The identity this window presents to a claim, from its own display connection.
    pub fn desktop(&self) -> Option<DesktopIdentity> {
        self.0.desktop_identity()
    }

    pub fn copy(&mut self, target: ClipboardTarget, text: &str) {
        self.0.write(target, text);
    }

    pub fn holding(&self) -> bool {
        self.0.holding()
    }

    /// Activate `claim` and install the leased publisher; held copies go to it.
    pub fn adopt(&mut self, claim: FixtureClaim, binding: &FixtureBinding) -> Result<()> {
        claim.adopt_into(&mut self.0, binding)
    }

    fn handle(&self) -> Result<&PublisherHandle> {
        self.0
            .publisher()
            .context("the lease window has no adopted publisher")
    }

    pub fn publisher_pid(&self) -> Option<u32> {
        self.0.publisher().and_then(PublisherHandle::pid)
    }

    pub fn settle(&self, timeout: Duration) -> std::result::Result<Vec<ClipboardTarget>, String> {
        match self
            .handle()
            .map_err(|error| format!("{error:#}"))?
            .settle(Instant::now() + timeout)
        {
            SettleOutcome::Settled { owned } => Ok(owned),
            other => Err(format!("{other:?}")),
        }
    }

    pub fn close_recovery(&self) -> Result<()> {
        self.handle()?
            .close_recovery(Instant::now() + Duration::from_secs(5))
    }
}

/// Write #361's bound record for a leased native state: the leased CLI fixture state, renamed
/// to `operation` and `source_client`, carrying `lease` and `observation` as the regular
/// selection's recorded text. Written by the production bound writer, so an oversized
/// observation is shed.
pub fn write_leased_record(
    root: &Path,
    operation: uuid::Uuid,
    source_client: u32,
    lease: &PublisherLease,
    observation: &str,
    executables: yinz_client::update::resume::Executables,
) -> Result<yinz_client::update::resume::BoundRecord> {
    let mut state: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../src/unit/fixtures/client-resume-native-leased-state.json"
    ))
    .context("parse the leased fixture state")?;
    state["operation"] = serde_json::to_value(operation)?;
    state["source_client"] = source_client.into();
    state["grant"]["operation"] = serde_json::to_value(operation)?;
    state["grant"]["source_client"] = source_client.into();
    state["clipboard"]["regular"] = serde_json::json!({ "text": observation });
    state["clipboard_lease"] = serde_json::to_value(lease)?;
    let state: crate::resume::NativeResume =
        serde_json::from_value(state).context("decode the leased fixture state")?;
    state.write_bound_in(root, executables)
}

/// The lease and recorded regular observation in a bound record, through the production
/// bound decoder.
pub fn bound_lease(
    input: &yinz_client::update::resume::NativeInput,
) -> Result<(Option<PublisherLease>, serde_json::Value)> {
    let state = crate::resume::NativeResume::decode_bound(input)?;
    let observation = serde_json::to_value(&state.clipboard.regular)?;
    Ok((state.clipboard_lease, observation))
}
