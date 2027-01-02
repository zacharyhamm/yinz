//! The remote end: a small daemon that turns a pty master descriptor into a
//! byte stream, and back.
//!
//! It is deliberately not a new kind of supervisor. It does exactly what a
//! local server does — `pty_host::client::spawn`, then `recv_fd` — so the
//! supervisor on the far side cannot tell it apart from one, and every existing
//! guarantee about pane lifetime keeps holding. All the broker adds is the one
//! thing ssh cannot carry: it owns the descriptor locally and relays it.
//!
//! One connection per pane. ssh opens a channel per connection to a forwarded
//! socket, so this needs no multiplexing of its own; the accept loop is the
//! whole of it.
//!
//! A pane, though, is *not* one connection. A connection ending is routine over
//! a network and says nothing about the process, so the pane lives in a registry
//! (`session.rs`) and connections attach to and detach from it. A reconnecting
//! server names its pane by token and says how much output it actually took, and
//! the replay picks up exactly there.

use super::env as remote_env;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::thread;
use yinz_ipc::session_ownership::SessionOwnership;
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::TerminalId;

use yinz_agent_runtime::report::ReportLog;
use yinz_runtime::consts::VERSION;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::shared::ensure_secure_dir;
use yinz_sys::child::{ChildSetup, Step};

use super::input::{InputWriter, Queued, FAREWELL};
use super::protocol::{
    self, BrokerToServerMsg, ChildSignal, Frame, HolderCheck, ResumeRefusal, ServerToBrokerMsg,
    MAX_STREAM_PAYLOAD, REMOTE_PROTOCOL_VERSION,
};
use super::questions::wait_for_end;
use super::recovery::{Missing, Recovery};
use super::session::{orphan_timeout, PaneRegistry, PaneSession, ResumeStep};
use crate::pty_host::client::{self as pty_host_client, SpawnParams};
use crate::pty_host::protocol::{check_socket_path_length, SpawnFailureKind, WireWinsize};
use crate::pty_host::secure_socket;
use crate::questions::{deliver, peer_runs_in, HookQuestion, OpenReply, NOT_IN_PANE};

/// A socket shared by the several things that need to write to it: the output
/// pump, the child-exit callback, and the control pump.
pub type Wire = Arc<Mutex<UnixStream>>;

/// How often to look for panes nobody has come back for.
const REAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
const TERMINATION_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long a hook reporting from inside a remote pane will wait on this machine's broker.
///
/// Under both agents' own hook budgets (`CLAUDE_HOOK_TIMEOUT_SECONDS` is 5,
/// `CODEX_HOOK_TIMEOUT_SECONDS` 3) on purpose: this is the route *every* hook event in a
/// remote pane takes, so a wedged broker must cost a bounded wait and let the script exit 0
/// on its own terms, rather than stalling every tool call until the agent kills the hook.
const AGENT_REPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the peer may take over one frame.
///
/// A slow link is not a dead one. `sshd` takes output from a pane in bursts of 128 KB once its own
/// buffers are full. With three busy panes on one link of 128 kbit/s, OpenSSH 9.6 came back to each
/// every 25 seconds, and after up to 47 while the buffers settled. So this gives up no sooner than
/// ssh does, which can take 60 seconds to notice that a link is dead.
///
/// Progress does not extend it, because status, pings and the answer to a release wait for the same
/// wire: a peer that takes a byte now and then must not keep them from it for good.
const WIRE_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often to try a full wire again without being told that it has room.
///
/// Linux reports a full Unix socket as writable only after most of its send buffer has drained, but
/// takes more as soon as any of it has. Waiting for the report alone would mistake a slow peer for a
/// stalled one.
const WIRE_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// How long an attached session has to answer a ping before `CheckHolder` calls it gone.
///
/// The question waits behind output that a slow link has not carried yet, so a live session can
/// take a while. On a link as slow as `WIRE_WRITE_TIMEOUT` allows for, it can even take longer than
/// this. Waiting that long for every pane that printed lately would hold up the usual adoption,
/// of a busy pane whose session is gone, by minutes.
const HOLDER_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long to wait for what a broker says to `CheckHolder`.
///
/// Its ping can wait for a frame that is already on the pane's wire, and then for room of its own,
/// before the session has its time to answer. The rest is for the link that carries the question.
pub(super) const HOLDER_CHECK_TIMEOUT: std::time::Duration = WIRE_WRITE_TIMEOUT
    .saturating_mul(2)
    .saturating_add(HOLDER_ANSWER_TIMEOUT)
    .saturating_add(std::time::Duration::from_secs(15));

/// How often to look, given how long a pane is allowed to sit unclaimed.
///
/// Sweeping every 30 seconds is right for a half-hour timeout and useless for a
/// three-second one, where the sweep interval rather than the timeout would
/// decide when a pane died. Checking a few times per timeout keeps the two in
/// proportion whichever it is.
fn reap_interval(orphan_timeout: std::time::Duration) -> std::time::Duration {
    REAP_INTERVAL
        .min(orphan_timeout / 4)
        .max(std::time::Duration::from_millis(100))
}

pub fn send(wire: &Wire, msg: &BrokerToServerMsg) -> Result<()> {
    write_wire(wire, WIRE_WRITE_TIMEOUT, |writer| {
        protocol::write_control(writer, msg)
    })
}

fn send_output(wire: &Wire, bytes: &[u8], timeout: std::time::Duration) -> Result<()> {
    // Replay can span megabytes; bound each frame without timing out healthy bulk transfers.
    for chunk in bytes.chunks(MAX_STREAM_PAYLOAD) {
        write_wire(wire, timeout, |writer| {
            protocol::write_output(writer, chunk)
        })?;
    }
    Ok(())
}

struct WireWriter<'a> {
    socket: &'a mut UnixStream,
    deadline: std::time::Instant,
    /// Whether any write reached the socket; a frame rejected before writing leaves it intact.
    attempted: bool,
}

impl Write for WireWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        use nix::errno::Errno;
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        use nix::sys::socket::{send, MsgFlags};
        use std::os::fd::{AsFd, AsRawFd};

        // Per-call nonblocking keeps the cloned control reader blocking.
        let flags = MsgFlags::MSG_DONTWAIT;
        #[cfg(not(target_vendor = "apple"))]
        let flags = flags | MsgFlags::MSG_NOSIGNAL;
        self.attempted = true;
        loop {
            let remaining = self
                .deadline
                .saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            match send(self.socket.as_raw_fd(), bytes, flags) {
                Ok(written) => return Ok(written),
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => {
                    let mut ready = [PollFd::new(self.socket.as_fd(), PollFlags::POLLOUT)];
                    let timeout = PollTimeout::try_from(remaining.min(WIRE_RETRY_INTERVAL))
                        .map_err(std::io::Error::other)?;
                    match poll(&mut ready, timeout) {
                        Ok(_) | Err(Errno::EINTR) => {},
                        Err(error) => return Err(error.into()),
                    }
                },
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.flush()
    }
}

fn write_wire(
    wire: &Wire,
    timeout: std::time::Duration,
    write: impl FnOnce(&mut WireWriter<'_>) -> Result<()>,
) -> Result<()> {
    let mut sock = wire
        .lock()
        .to_anyhow()
        .context("failed to lock a remote pane's wire")?;
    let mut writer = WireWriter {
        socket: &mut sock,
        deadline: std::time::Instant::now() + timeout,
        attempted: false,
    };
    let result = write(&mut writer);
    if result.is_err() && writer.attempted {
        // A partial frame cannot be reused; shutdown also wakes the control reader to detach.
        sock.shutdown(std::net::Shutdown::Both)
            .context("failed to shut down a remote pane's broken wire")
            .non_fatal();
    }
    result
}

fn read_control(reader: &mut UnixStream) -> Result<Option<ServerToBrokerMsg>> {
    protocol::read_frame(reader)?
        .as_ref()
        .map(decode_request)
        .transpose()
}

fn decode_request(frame: &Frame) -> Result<ServerToBrokerMsg> {
    match frame {
        // Serde errors can quote the rejected value.
        Frame::Control(_) => frame
            .decode_control()
            .map_err(|_| anyhow!("failed to decode a remote control frame")),
        Frame::Input(_) => Err(anyhow!("expected a control frame, got Input")),
        Frame::Output(_) => Err(anyhow!("expected a control frame, got Output")),
    }
}

/// Why the control pump stopped, which decides the pane's fate.
enum Outcome {
    /// The server asked for the pane to end.
    Terminated,
    /// The server handed the pane over: it is detached, still running, and
    /// waiting for whoever was given its token to `Resume` it.
    ///
    /// Distinct from `Disconnected` in exactly one way that matters — the
    /// detach has already happened by the time `pump_control` returns this,
    /// rather than being its caller's job. See `release_pane`.
    Released,
    /// The connection went away without saying why.
    Disconnected,
}

/// Serve one connection: either a new pane, or a reconnect to an existing one.
pub(super) fn serve_connection(
    socket: UnixStream,
    host_bin: &std::path::Path,
    registry: &Arc<PaneRegistry>,
    report_log: Option<&ReportLog>,
) -> Result<()> {
    serve_connection_with_timeout(socket, host_bin, registry, report_log, WIRE_WRITE_TIMEOUT)
}

/// `replay_timeout` is how long the peer may take over each frame of a replay.
fn serve_connection_with_timeout(
    socket: UnixStream,
    host_bin: &std::path::Path,
    registry: &Arc<PaneRegistry>,
    report_log: Option<&ReportLog>,
    replay_timeout: std::time::Duration,
) -> Result<()> {
    socket
        .set_nonblocking(false)
        .context("failed to put a broker connection into blocking mode")?;
    let mut reader = socket
        .try_clone()
        .context("failed to clone a broker connection")?;
    let wire: Wire = Arc::new(Mutex::new(socket));

    let ServerFeatures {
        windows_input: windowed,
        questions,
        permissions,
    } = handshake(&mut reader, &wire)?;

    let request = read_control(&mut reader)?
        .ok_or_else(|| anyhow!("peer closed before asking for a pane"))?;
    let mut resumed_from = None;
    let (session, generation) = match request {
        ServerToBrokerMsg::Spawn {
            cmd,
            initial_size,
            env,
            terminal_id,
            owner,
        } => start_pane(
            host_bin,
            registry,
            &wire,
            cmd,
            initial_size,
            env,
            TerminalId::new(terminal_id),
            owner,
        )?,
        ServerToBrokerMsg::Resume {
            pane_token,
            received,
            owner,
        } => {
            resumed_from = Some(received);
            claim_pane(registry, &wire, &pane_token, owner)?
        },
        ServerToBrokerMsg::CheckHolder { pane_token } => {
            let holder = registry
                .get(&pane_token)
                .map_or(HolderCheck::Free, |session| {
                    session.check_holder(HOLDER_ANSWER_TIMEOUT)
                });
            send(&wire, &BrokerToServerMsg::HolderChecked { holder })?;
            return Ok(());
        },
        // Answered without taking a pane, and then done. The panes worth asking
        // about are the ones no connection is speaking for, so requiring a pane
        // first would exclude exactly the case this serves.
        ServerToBrokerMsg::ListPanes => {
            send_pane_list(&wire, registry)?;
            return Ok(());
        },
        // From a hook inside one of this broker's panes, on a connection of its
        // own: relayed to whichever server is attached to that pane, and done.
        ServerToBrokerMsg::AgentReport {
            pane_token,
            kind,
            json,
        } => {
            let delivered = relay_agent_report(registry, &pane_token, kind, json, report_log);
            send(&wire, &BrokerToServerMsg::AgentReported { delivered })?;
            return Ok(());
        },
        // Also from a hook, which waits on this connection until somebody answers.
        ServerToBrokerMsg::OpenQuestion {
            pane_token,
            question,
        } => return serve_question(&mut reader, &wire, registry, &pane_token, question),
        other => bail!("expected a spawn or a resume, got {}", other.kind()),
    };

    if questions {
        session.accept_questions(generation, permissions);
        if resumed_from.is_none() && session.offer_questions(generation).is_err() {
            session.detach_if(generation);
        }
    }

    thread::scope(|scope| {
        if let Some(received) = &resumed_from {
            // Beside the control pump, because bringing a session up to date takes as long as its
            // link needs for the output so far, and has no end while the pane prints faster than
            // that. The session has the pane on screen meanwhile, and has to be heard.
            let replay = || {
                if let Err(e) =
                    catch_up_and_attach(&session, &wire, *received, generation, replay_timeout)
                {
                    log::warn!("failed to replay remote pane {}: {e:#}", session.token);
                    // Not left to the control pump, which may be held up by input that the pane
                    // does not read.
                    session.detach_if(generation);
                }
            };
            thread::Builder::new()
                .name("remote-pane-replay".to_owned())
                .spawn_scoped(scope, replay)
                .inspect_err(|_| session.detach_if(generation))
                .context("failed to start a remote pane's replay")?;
        }
        serve_pane(&mut reader, &session, generation, &wire, registry, windowed)
    })
}

/// Keep a hook's question open until it is answered or withdrawn, or the hook goes away.
fn serve_question(
    hook: &mut UnixStream,
    wire: &Wire,
    registry: &Arc<PaneRegistry>,
    pane_token: &str,
    question: HookQuestion,
) -> Result<()> {
    let token = question.token.clone();
    let opened = match registry.get(pane_token) {
        None => Err("this machine's broker does not have the pane".to_owned()),
        Some(session) if !peer_runs_in(hook, session.child_pid) => Err(NOT_IN_PANE.to_owned()),
        Some(session) => session
            .open_question(question)
            .map(|asked| (session, asked)),
    };
    let (session, asked) = match opened {
        Ok(opened) => opened,
        Err(reason) => {
            let refused = Some(reason);
            return send(wire, &BrokerToServerMsg::QuestionReply { refused });
        },
    };
    let ended = send(wire, &BrokerToServerMsg::QuestionReply { refused: None })
        .and_then(|()| wait_for_end(hook, &asked));
    if session.close_question(&token) {
        return ended;
    }
    // Without an answer the connection just ends, which tells the hook that it was withdrawn.
    if let Ok(answer) = asked.answer.try_recv() {
        let delivered = ended.and_then(|()| deliver(hook, &answer));
        session.report_answer(token, delivered.is_ok());
        delivered?;
    }
    Ok(())
}

fn send_pane_list(wire: &Wire, registry: &Arc<PaneRegistry>) -> Result<()> {
    let incomplete = registry
        .recovery
        .as_ref()
        .is_some_and(|recovery| recovery.list_incomplete(registry));
    send(
        wire,
        &BrokerToServerMsg::PaneList {
            entries: registry.entries(),
            incomplete,
        },
    )
}

/// Do what the session attached to a pane asks for, until its connection ends.
fn serve_pane(
    reader: &mut UnixStream,
    session: &Arc<PaneSession>,
    generation: u64,
    wire: &Wire,
    registry: &Arc<PaneRegistry>,
    windowed: bool,
) -> Result<()> {
    let outcome = pump_control(reader, session, generation, wire, registry, windowed);
    match &outcome {
        // An explicit terminate is the *only* thing that ends a pane — dropping
        // the supervisor handle deliberately does not. Without this every closed
        // remote pane would leave its supervisor and its child running here.
        Ok(Outcome::Terminated) => {
            terminate_session(session, registry, wire)?;
        },
        // A connection that merely ended is not a teardown. The pane keeps
        // running and keeps buffering, so a reconnect can continue the stream;
        // `reap_orphans` reclaims one that is never picked back up.
        //
        // Only if this connection is still the one holding the pane. A slow
        // notice of a disconnect that a reconnect has already replaced would
        // otherwise silence the pane and start an orphan clock on it.
        // Already detached, by `release_pane`, before the server was told. Doing
        // it again here would be a no-op in the ordinary case and actively wrong
        // in the one that matters: the resume this handoff exists to allow may
        // already have landed, and `detach_if` only spares it because the
        // generation has moved on. Not relying on that is cheaper than
        // explaining it.
        Ok(Outcome::Released) => {},
        Ok(Outcome::Disconnected) | Err(_) => session.detach_if(generation),
    }
    outcome.map(|_| ())
}

/// End a pane the server asked to end, and tell it so.
///
/// The exit is reported once: the output pump reports it too, the moment the
/// pty drains after the child is gone, and whichever of the two gets there
/// first claims it. A pane whose descendants keep the pty open never drains;
/// that is an ordinary close (a backgrounded job holding the terminal), noted
/// and finished, not an error on the broker.
fn terminate_session(
    session: &Arc<PaneSession>,
    registry: &Arc<PaneRegistry>,
    wire: &Wire,
) -> Result<()> {
    terminate_session_with_drain_timeout(session, registry, wire, TERMINATION_DRAIN_TIMEOUT)
}

fn terminate_session_with_drain_timeout(
    session: &Arc<PaneSession>,
    registry: &Arc<PaneRegistry>,
    wire: &Wire,
    drain_timeout: std::time::Duration,
) -> Result<()> {
    session.terminate();
    let drained = session.wait_for_output_drained(drain_timeout);
    registry.remove(&session.token);
    if !drained {
        log::warn!(
            "remote pane {} did not drain within {drain_timeout:?} after termination; \
             something still holds its terminal open",
            session.token
        );
    }
    if !session.claim_exit_report() {
        return Ok(());
    }
    send(
        wire,
        &BrokerToServerMsg::ChildExited {
            status: session.child_exit().unwrap_or(None),
        },
    )
}

/// What a server said that it can do beyond its protocol version.
struct ServerFeatures {
    /// It keeps to a window for its input.
    windows_input: bool,
    /// It can be offered questions.
    questions: bool,
    /// It can be offered permission requests.
    permissions: bool,
}

fn handshake(reader: &mut UnixStream, wire: &Wire) -> Result<ServerFeatures> {
    let hello = read_control(reader)?.ok_or_else(|| anyhow!("peer closed before saying hello"))?;
    let ServerToBrokerMsg::Hello {
        protocol_version,
        yinz_version,
        windows_input,
        questions,
        permissions,
    } = hello
    else {
        return Err(anyhow!("expected a hello, got {}", hello.kind()));
    };

    // Acknowledged before the version is judged, and deliberately so: this ack is
    // the only way the far side can learn what this broker speaks. Closing on a
    // mismatch instead leaves it reading EOF, which it can only report as "the
    // broker closed the connection" — the version gap, the one thing worth
    // saying, is exactly what goes missing.
    send(
        wire,
        &BrokerToServerMsg::HelloAck {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: VERSION.to_owned(),
            checks_holders: true,
            windows_input: true,
            questions: true,
            permissions: true,
        },
    )?;

    if protocol_version != REMOTE_PROTOCOL_VERSION {
        // Name both sides. A remote box on a different build is the normal
        // case, and "connection refused" would send the user hunting the
        // network rather than the version.
        return Err(anyhow!(
            "remote pane protocol mismatch: this broker speaks v{REMOTE_PROTOCOL_VERSION} \
             (yinz {VERSION}), the server speaks v{protocol_version} (yinz \
             {yinz_version}). Install matching yinz versions on both machines."
        ));
    }
    Ok(ServerFeatures {
        windows_input,
        questions,
        permissions,
    })
}

/// What the quit callback talks to, before and after the session exists.
///
/// One lock rather than two slots. With the exit and the session behind separate
/// locks the callback can find no session, the registration can find no exit,
/// and each concludes the other will deal with it.
#[derive(Clone, Default)]
pub(super) struct ExitSlot(Arc<Mutex<PaneSlot>>);

impl ExitSlot {
    /// What the supervisor's messages are read with. It can fire before there is a session.
    pub(super) fn quit_cb(&self) -> pty_host_client::QuitCb {
        let slot = self.clone();
        Box::new(move |_pane_id, status, _cmd| {
            let session = match slot.0.lock() {
                Ok(mut slot) => match &mut *slot {
                    PaneSlot::Live(session) => session.clone(),
                    PaneSlot::Pending(early) => {
                        *early = Some(status);
                        return;
                    },
                },
                Err(_) => return,
            };
            session.set_child_exit(status);
            // Not sent from here. The child being gone is only half of it; the pty
            // may still have its last words in flight.
            report_exit_if_complete(&session);
        })
    }

    /// Hand the session to the callback, with `attach` done under the same lock. Otherwise the
    /// callback could find a live session that has no wire to use yet.
    pub(super) fn go_live<T>(&self, session: &Arc<PaneSession>, attach: impl FnOnce() -> T) -> T {
        let (early, attached) = match self.0.lock() {
            Ok(mut slot) => {
                let early = match &*slot {
                    PaneSlot::Pending(early) => *early,
                    PaneSlot::Live(_) => None,
                };
                let attached = attach();
                *slot = PaneSlot::Live(session.clone());
                (early, attached)
            },
            Err(_) => (None, attach()),
        };
        if let Some(status) = early {
            session.set_child_exit(status);
        }
        attached
    }
}

enum PaneSlot {
    /// No session yet. `Some(status)` if the child got here first.
    Pending(Option<Option<i32>>),
    Live(Arc<PaneSession>),
}

impl Default for PaneSlot {
    fn default() -> Self {
        Self::Pending(None)
    }
}

/// Tell the server the child exited, if that can be said yet, and only once.
///
/// Called from both things that might learn it last: the quit callback, and the
/// output pump reaching the end of the pty. Whichever arrives second sends.
fn report_exit_if_complete(session: &PaneSession) {
    let Some(status) = session.exit_is_reportable() else {
        return;
    };
    // Nobody is listening. Deliberately without claiming: the resume is what
    // will tell the next server, and it needs the right to send still going.
    let Some(wire) = session.wire() else {
        return;
    };
    if !session.claim_exit_report() {
        return;
    }
    send(&wire, &BrokerToServerMsg::ChildExited { status })
        .context("failed to report a remote child's exit")
        .non_fatal();
}

/// Where the far machine's idea of "the user's shell" comes from.
///
/// Split out from the resolution below so that the order of preference can be
/// tested without arranging for a second user on the machine running the tests.
#[derive(Debug, Default)]
pub(crate) struct ShellSource {
    pub passwd_shell: Option<std::path::PathBuf>,
    pub passwd_home: Option<std::path::PathBuf>,
    pub env_shell: Option<std::path::PathBuf>,
    pub env_home: Option<std::path::PathBuf>,
}

impl ShellSource {
    /// Built from a passwd lookup the caller already did: `start_pane` needs one
    /// for the login environment as well, and there is no reason to ask twice.
    fn from_user(user: &Option<nix::unistd::User>) -> Self {
        ShellSource {
            passwd_shell: user.as_ref().map(|u| u.shell.clone()),
            passwd_home: user.as_ref().map(|u| u.dir.clone()),
            env_shell: std::env::var_os("SHELL").map(std::path::PathBuf::from),
            env_home: std::env::var_os("HOME").map(std::path::PathBuf::from),
        }
    }
}

/// Turn "the default shell of whoever I am" into a command, here, and say what
/// `argv[0]` it wants.
///
/// The passwd entry leads because it is the only authority that does not depend
/// on how this broker was started: `$SHELL` in its environment is whatever the
/// first bootstrap ssh session happened to inherit and then froze, and the
/// asking machine's `$SHELL` is a path on the wrong filesystem — it never
/// crossed the wire at all. This is the order sshd effectively lands on, for
/// the same reasons.
pub(crate) fn resolve_default_shell(
    cmd: &mut yinz_types::input::command::RunCommand,
    source: &ShellSource,
) -> Option<String> {
    if !cmd.is_remote_default_shell() {
        return None;
    }
    let shell = source
        .passwd_shell
        .clone()
        .into_iter()
        .chain(source.env_shell.clone())
        .find(|s| !s.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::PathBuf::from("/bin/sh"));
    if cmd.cwd.is_none() {
        // No cwd asked for means "wherever ssh would have put me".
        cmd.cwd = source
            .passwd_home
            .clone()
            .or_else(|| source.env_home.clone())
            .filter(|d| !d.as_os_str().is_empty());
    }
    // A login shell is a shell whose argv[0] begins with '-', and that single
    // character is the whole mechanism: it is what makes bash read
    // ~/.bash_profile and ash read ~/.profile. It matters more here than it
    // would locally: `remote::env` composes the environment ssh would have
    // handed a login, and the profile is what the far machine gets to say on top
    // of it — a prompt, and whatever PATH it would rather have.
    let arg0 = format!(
        "-{}",
        shell
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sh".to_owned())
    );
    cmd.command = shell;
    cmd.args.clear();
    Some(arg0)
}

/// Tell the server why its pane cannot start. Only the kind is safe to log here.
///
/// Closing the connection without a word would look like a link that failed. The server then
/// replaces the link, which disconnects every other pane it has on this machine.
fn refuse_spawn<T>(wire: &Wire, e: anyhow::Error) -> Result<T> {
    // `CommandNotFound` has to survive the trip: eight sites in pty.rs
    // downcast for it, and the local pre-flight `command_exists` check
    // that normally produces it is meaningless for a command that lives
    // on *this* machine. Nothing is lost — the supervisor re-checks
    // before forking and reports `SpawnFailureKind::CommandNotFound`,
    // which `client::spawn` turns back into this error. The check simply
    // happens on the machine that has the command.
    let kind = match e.downcast_ref::<YinzError>() {
        Some(YinzError::CommandNotFound { .. }) => SpawnFailureKind::CommandNotFound,
        _ => SpawnFailureKind::Other,
    };
    send(
        wire,
        &BrokerToServerMsg::SpawnFailed {
            kind,
            message: format!("{e:#}"),
        },
    )?;
    Err(anyhow!("remote pane spawn failed: {kind:?}"))
}

fn start_pane(
    host_bin: &std::path::Path,
    registry: &Arc<PaneRegistry>,
    wire: &Wire,
    cmd: yinz_types::input::command::RunCommand,
    initial_size: Option<WireWinsize>,
    carried_env: Vec<(String, String)>,
    terminal_id: TerminalId,
    owner: Option<String>,
) -> Result<(Arc<PaneSession>, u64)> {
    // One passwd lookup answers two different questions: which shell this user
    // has, and what a login on this machine is handed for an environment. They
    // have different fallback rules - see `remote::env::LoginSource` - but there
    // is no reason to ask the system twice.
    let user = nix::unistd::User::from_uid(nix::unistd::Uid::effective())
        .ok()
        .flatten();

    // Before anything looks at the command: a default-shell pane arrives with
    // none, because only this machine can say what it should be.
    let mut cmd = cmd;
    let arg0 = resolve_default_shell(&mut cmd, &ShellSource::from_user(&user));
    crate::command::resolve_agent_launcher(host_bin, &mut cmd.command, &mut cmd.args)
        .or_else(|e| refuse_spawn(wire, e))?;

    // Recomputed here, per pane, from *this* machine's passwd entry. Nothing is
    // inherited from the broker: its environment is a frozen copy of whichever
    // ssh session happened to start it, possibly another login, hours ago, and
    // shared by every pane and every session that reaches this machine.
    let mut env = remote_env::compose(&remote_env::LoginSource::from_user(&user), carried_env);
    remote_env::replace_missing_term(&mut env, |name| std::env::var_os(name));
    // The pane's token, so a hook running inside it can name it to this broker
    // (`report_agent_hook`). Minted before the spawn for exactly that reason.
    let token = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
    env.push((PANE_TOKEN_ENV.to_owned(), token.clone()));

    let pending = match pty_host_client::spawn(SpawnParams {
        host_bin,
        terminal_id,
        session_name: None,
        cmd: cmd.clone(),
        // Never sent across a machine boundary — the flag words and control
        // character indices are platform constants. See the note on `Spawn`.
        termios: None,
        initial_size,
        arg0,
        env,
        // Every remote pane, not just a default-shell one. An explicit command
        // gets no login shell and so no profile, which makes it the case that
        // needs a composed environment most - `ssh host cmd` is handed one too.
        login_session: true,
        // Deliberately off: nothing reports a remote pane's suspension back to
        // the asking server, so a `^Z` that really stopped the child would leave
        // a pane nobody could wake. Without job control the signal is discarded,
        // which is what remote panes have always done.
        job_control: false,
        broker_pane: Some(token.clone()),
    }) {
        Ok(pending) => pending,
        Err(e) => return refuse_spawn(wire, e),
    };

    // `finish` starts the thread that watches for the child, so the callback is
    // live from here on — before there is a session to record against. A child
    // that exits in that window leaves its status in `Pending`, and the
    // registration below picks it up.
    let exit = ExitSlot::default();
    let mut spawned = pending.finish(
        exit.quit_cb(),
        // Remote panes do not report suspension: the asking server is on another
        // machine and has no way to resume the child, so there would be nothing to
        // do with the news. See `docs/` and the plan for what covering them entails.
        None,
    );
    if !spawned.handle.is_watched() {
        // Nobody would ever hear that the command has exited.
        spawned.handle.terminate();
        return refuse_spawn(
            wire,
            anyhow!("this machine has no thread left to watch the pane's process"),
        );
    }

    let session = Arc::new(PaneSession::new(
        token.clone(),
        argv_of(&cmd),
        spawned.handle,
        spawned.master,
        spawned.child_pid,
    ));
    registry.insert(session.clone());

    // Before the wire is attached, so nothing can reach the server ahead of the
    // message that tells it the pane exists.
    if let Err(e) = send(
        wire,
        &BrokerToServerMsg::Spawned {
            pane_token: token.clone(),
        },
    ) {
        // Otherwise the pane sits in the registry attached to nobody, and with
        // no orphan clock running it is never reclaimed either.
        registry.remove(&token);
        session.terminate();
        return Err(e);
    }

    let generation = exit.go_live(&session, || session.attach(wire.clone(), owner));

    if let Err(e) =
        start_output_pump(session.clone()).and_then(|()| start_status_pump(session.clone()))
    {
        // A pane nothing is reading is not a pane. Ending it here is better than
        // leaving a live child on this machine that the server can never see.
        registry.remove(&token);
        session.terminate();
        return Err(e);
    }
    // The pump may already have drained a pty whose child was gone before any of
    // this ran, and the callback that would have said so found no session.
    report_exit_if_complete(&session);
    Ok((session, generation))
}

/// The command of a pane as `ListPanes` describes it.
///
/// Built from the resolved command rather than `cmd.to_string()`: a default-shell pane still
/// carries the flag that makes `Display` answer "login shell on <host>", and the whole point of
/// listing panes on a host is to say which shell that turned out to be.
pub(super) fn argv_of(cmd: &yinz_types::input::command::RunCommand) -> Vec<String> {
    std::iter::once(cmd.command.to_string_lossy().into_owned())
        .chain(cmd.args.iter().cloned())
        .collect()
}

/// Give a pane to a resuming connection, which [`catch_up_and_attach`] then has to bring up to date.
///
/// Claimed before anything is sent, so a second resume is refused from here on — but not yet
/// writable by the pumps, which would let new output overtake the catch-up.
///
/// From here the pane is spoken for, so nothing may return without either finishing the attach or
/// giving the claim back. A pane abandoned mid-resume would refuse every later reconnect and,
/// having had its orphan clock cleared, never be reclaimed either.
fn claim_pane(
    registry: &Arc<PaneRegistry>,
    wire: &Wire,
    token: &str,
    owner: Option<String>,
) -> Result<(Arc<PaneSession>, u64)> {
    let known = registry.get(token);
    // Not known may only mean not found yet: the broker that had the pane can have died a moment
    // ago, or its supervisor was too busy to answer when this one looked.
    let missing = match (&known, &registry.recovery) {
        (None, Some(recovery)) => recovery.look_for(registry, token),
        _ => Missing::Gone,
    };
    let session = match known.or_else(|| registry.get(token)) {
        Some(session) if !session.is_terminated() => session,
        _ if matches!(missing, Missing::Unclear) => {
            let reason = format!(
                "the broker cannot yet tell whether pane {token} is still running. Older \
                 supervisors may require local recovery. In a Yinz session on the remote host, \
                 run `yinz pty-host list`, then `yinz pty-host adopt ID` with the listed ID"
            );
            // The refusal that means `ask again`, to every version. Without an answer the peer
            // would take the link for broken and rebuild it under its other panes.
            let kind = ResumeRefusal::AlreadyAttached;
            log::warn!("{reason}");
            send(wire, &BrokerToServerMsg::ResumeRefused { kind, reason })?;
            return Err(anyhow!("could not account for pane {token}"));
        },
        _ => {
            // Refused rather than silently starting a fresh pane: the server
            // believes it still has this one on screen, and giving it a
            // different process under the same pane would be worse than saying
            // no.
            send(
                wire,
                &BrokerToServerMsg::ResumeRefused {
                    kind: ResumeRefusal::Unknown,
                    reason: format!(
                        "this broker no longer holds pane {token}; it was reclaimed or never \
                         existed here"
                    ),
                },
            )?;
            return Err(anyhow!("refused a resume for unknown pane {token}"));
        },
    };
    match session.try_begin_attach(wire, owner) {
        Ok(generation) => Ok((session, generation)),
        Err(kind) => {
            let reason = match kind {
                ResumeRefusal::AlreadyAttached => {
                    format!("pane {token} already has a server attached")
                },
                ResumeRefusal::Unknown => {
                    format!("pane {token} was reclaimed and is being terminated")
                },
                ResumeRefusal::AdoptedElsewhere => {
                    format!("another session has adopted pane {token}")
                },
            };
            send(wire, &BrokerToServerMsg::ResumeRefused { kind, reason })?;
            Err(anyhow!("refused a resume for pane {token}: {kind:?}"))
        },
    }
}

/// Let a pane go without ending it, and say so once it is really gone.
///
/// The ordering is the entire point, and it is the opposite of the disconnect
/// path's. There, the detach happens in `serve_pane` *after* this
/// connection's read has returned, which is the earliest the broker can know the
/// connection is over. A server handing a pane to another session cannot wait on
/// "the earliest the broker notices": it has to be able to give the token away
/// and know the next `Resume` will not be refused as a double attach.
///
/// So the detach happens here, before the ack, and `Outcome::Released` tells
/// `serve_pane` not to do it again — `detach_if` is generation-guarded, so
/// a second call would be harmless, but a resume that has already landed in
/// between would have bumped the generation and the guard is the only thing
/// stopping us from silencing it.
///
/// The pane itself is untouched: still in the registry, still running, still
/// buffering into its ring. The orphan clock starts, which is correct — a
/// handoff nobody completes is exactly an abandoned pane.
///
/// `input` has been stopped. The server counts what it is not told of as lost, so the last report
/// goes out before the acknowledgement, and after the detach, which keeps new output off the wire.
fn release_pane(
    session: &Arc<PaneSession>,
    generation: u64,
    wire: &Wire,
    input: InputWriter,
) -> Result<()> {
    session.detach_if(generation);
    input.finish_reports();
    // Sent on the wire this connection still owns, even though the pane no
    // longer points at it: `send` writes to the socket, and detaching only means
    // the pumps will not.
    send(wire, &BrokerToServerMsg::Released).context("failed to acknowledge a released remote pane")
}

/// Bring a resuming connection up to date and hand it the pane, unless it loses its claim meanwhile.
fn catch_up_and_attach(
    session: &Arc<PaneSession>,
    wire: &Wire,
    received: u64,
    generation: u64,
    timeout: std::time::Duration,
) -> Result<()> {
    let (replay, dropped, at_least) = session.begin_replay(received);
    send(wire, &BrokerToServerMsg::Resumed { dropped, at_least })?;
    // Ahead of the replay: until the answer is in, the session before could still get the pane.
    if session.owner_is_unsettled(generation) {
        send(wire, &BrokerToServerMsg::Ping)?;
    }
    let mut sent_upto = received + dropped;
    if !send_replay(session, wire, &replay, generation, timeout)? {
        return Ok(());
    }
    sent_upto += replay.len() as u64;
    // Whatever the pane produced while that was in flight, and so on until it
    // has nothing left to say. Each round is only what the previous round's
    // sending took, so this converges quickly; a pane that outruns it forever is
    // a backpressure problem, not a replay one.
    loop {
        match session.resume_step(sent_upto, wire, generation) {
            ResumeStep::Replay { bytes, dropped } => {
                if dropped > 0 {
                    send(wire, &BrokerToServerMsg::OutputGap { dropped })?;
                }
                sent_upto += dropped + bytes.len() as u64;
                if !send_replay(session, wire, &bytes, generation, timeout)? {
                    return Ok(());
                }
            },
            ResumeStep::Attached => break,
            ResumeStep::Superseded => return Ok(()),
        }
    }

    // A child that exited while nobody was attached still has to be reported, or
    // the pane would sit there looking alive. After the replay, so the server
    // has the output before it is told there will be no more, and only once the
    // pty is drained, so there really is no more.
    if let Some(status) = session.exit_is_reportable() {
        session.claim_exit_report();
        send(wire, &BrokerToServerMsg::ChildExited { status })?;
    }
    // A reconnecting server has no cached status at all — it is a fresh
    // `RemoteConn`. The ticker only reports changes, so without this a pane
    // whose cwd and command are steady would look unknown until something about
    // it happened to change.
    let mut probe = super::status::probe(session.master(), session.child_pid);
    probe.detected_theme = session
        .detected_theme
        .lock()
        .ok()
        .and_then(|state| state.clone());
    send(wire, &probe.into_report(None))?;
    // The project a pane belongs to is discovered once, on a cwd change that may
    // have happened long before this reconnect. Replaying it means the pane is
    // attributed straight away rather than at whatever point it next moves.
    if let Some((git, refresh_token)) = session.git_probe() {
        send(wire, &git_report(&git, refresh_token))?;
    }
    session.offer_questions(generation)
}

/// Send output to a connection for as long as it holds the pane, and return whether it still does.
/// One that has released it waits for the acknowledgement, which cannot get at the wire past a long
/// replay.
fn send_replay(
    session: &PaneSession,
    wire: &Wire,
    bytes: &[u8],
    generation: u64,
    timeout: std::time::Duration,
) -> Result<bool> {
    for chunk in bytes.chunks(MAX_STREAM_PAYLOAD) {
        if !session.is_held_by(generation) {
            return Ok(false);
        }
        send_output(wire, chunk, timeout)?;
    }
    Ok(true)
}

fn git_report(git: &super::status::GitProbe, refresh_token: Option<String>) -> BrokerToServerMsg {
    use crate::pty_host::protocol::encode_buffered;
    BrokerToServerMsg::GitProbe {
        refresh_token,
        cwd: git.cwd.clone(),
        exit_code: git.exit_code,
        metadata_base64: encode_buffered(&git.metadata),
        config_base64: encode_buffered(&git.config),
    }
}

/// How often to look at the pane's process.
///
/// Matches the server's own `UPDATE_AND_REPORT_CWDS_INTERVAL_MS`, so a remote
/// pane's information is no staler than a local one's.
const STATUS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// How often to ask Git about the pane's folder again, on top of asking whenever
/// the folder changes.
///
/// A checkout's *identity* cannot change under it, but its branch can, and
/// nothing about the pane says when: `git checkout` in place moves the branch
/// without moving the folder, so a cwd-triggered probe alone would report a
/// branch that is wrong for as long as the pane sits there. Matches
/// `agent-service`'s own `GIT_REFRESH_SECONDS`, which is the cadence the local
/// half of the same job already runs at.
///
/// Not shorter: each pane has its own pump, so this is two `git` processes per
/// remote pane per interval, duplicated between panes that share a folder.
const GIT_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Overrides `GIT_REFRESH_INTERVAL`, so a test can watch a branch change be
/// picked up without waiting a minute for it. Same shape, and the same reason,
/// as `ORPHAN_TIMEOUT_ENV`.
pub const GIT_REFRESH_ENV: &str = "YINZ_REMOTE_GIT_REFRESH_SECS";

fn git_refresh_interval() -> std::time::Duration {
    match std::env::var(GIT_REFRESH_ENV) {
        Ok(secs) => match secs.parse::<u64>() {
            Ok(secs) if secs > 0 => std::time::Duration::from_secs(secs),
            _ => {
                log::warn!("ignoring {GIT_REFRESH_ENV}: expected a positive number of seconds");
                GIT_REFRESH_INTERVAL
            },
        },
        Err(_) => GIT_REFRESH_INTERVAL,
    }
}

/// When to run the Git probe again, and whether the answer is worth sending.
///
/// Pulled out of the pump's loop so it can be tested at all: inside a
/// `loop { sleep }` the refresh interval is only reachable by waiting for it.
pub struct GitProbePump {
    refresh_token: Option<String>,
    last: Option<super::status::GitProbe>,
    since_refresh: std::time::Duration,
    interval: std::time::Duration,
}

impl GitProbePump {
    pub fn new(interval: std::time::Duration) -> Self {
        GitProbePump {
            refresh_token: None,
            last: None,
            since_refresh: std::time::Duration::ZERO,
            interval,
        }
    }

    /// Advance by `elapsed`, and return the probe if this tick ran one.
    ///
    /// Two triggers. A folder change probes at once — it is the only thing that
    /// can change which *checkout* a pane is in — and the interval probes
    /// whatever else may have moved under an unchanging folder.
    ///
    /// `changed` is reported separately from having run, because the two have
    /// different consumers: every probe is worth *caching*, since that cache is
    /// what a reconnecting server is handed, but only a changed one is worth
    /// *sending*. An idle pane in an unchanging checkout therefore stays silent,
    /// which is the property this pane's only traffic is built around.
    ///
    /// The whole `GitProbe` is compared rather than any parsed part of it: a
    /// branch change shows up in `metadata` and a fetch that rewrites a remote
    /// url shows up in `config`, and comparing the raw struct catches both
    /// without knowing which is which.
    pub fn tick(
        &mut self,
        cwd: &str,
        elapsed: std::time::Duration,
        probe: impl Fn(&str) -> super::status::GitProbe,
    ) -> Option<Probed> {
        self.tick_with_refresh(cwd, None, elapsed, probe)
    }

    pub fn tick_with_refresh(
        &mut self,
        cwd: &str,
        refresh_token: Option<&str>,
        elapsed: std::time::Duration,
        probe: impl Fn(&str) -> super::status::GitProbe,
    ) -> Option<Probed> {
        let refresh = refresh_token != self.refresh_token.as_deref();
        self.since_refresh += elapsed;
        let moved = self.last.as_ref().map(|last| last.cwd.as_str()) != Some(cwd);
        let due = self.since_refresh >= self.interval;
        if !moved && !due && !refresh {
            return None;
        }
        self.since_refresh = std::time::Duration::ZERO;
        let git = probe(cwd);
        let changed = refresh || self.last.as_ref() != Some(&git);
        self.refresh_token = refresh_token.map(str::to_owned);
        self.last = Some(git.clone());
        Some(Probed {
            probe: git,
            changed,
        })
    }
}

/// One run of the Git probe: what it said, and whether that is news.
pub struct Probed {
    pub probe: super::status::GitProbe,
    pub changed: bool,
}

/// Watch the pane's process and report what changes.
///
/// Pushed rather than polled: the alternative is the server asking, from
/// `update_and_report_cwds` on the pty thread, over a link that may be dead.
/// Pushing means a disconnected pane reports stale-but-plausible data instead of
/// stalling the thread that drives every other pane.
pub(super) fn start_status_pump(session: Arc<PaneSession>) -> Result<()> {
    let replies = session.theme_replies();
    thread::Builder::new()
        .name("remote-pane-status".to_owned())
        .spawn(move || {
            let mut last: Option<super::status::Probe> = None;
            let mut detector = crate::agent_theme::detected::Detector::default();
            let mut git = GitProbePump::new(git_refresh_interval());
            let mut next_scan = std::time::Instant::now() + STATUS_INTERVAL;
            loop {
                thread::sleep(std::time::Duration::from_millis(100));
                if session.is_terminated()
                    || (session.child_exit().is_some()
                        && last.as_ref().is_some_and(|p| p.child_group_terminated))
                {
                    return;
                }
                let pid = super::status::foreground_pid(session.master(), session.child_pid)
                    .unwrap_or(session.child_pid)
                    .get();
                let full_scan = std::time::Instant::now() >= next_scan;
                // Replay owns the wire until attachment. Leave replies queued through a takeover.
                let reply = session
                    .wire()
                    .and_then(|_| replies.lock().ok()?.0.front().cloned());
                if !full_scan && reply.is_none() && !detector.needs_poll(pid) {
                    continue;
                }
                if full_scan {
                    next_scan = std::time::Instant::now() + STATUS_INTERVAL;
                }
                let mut probe = super::status::probe(session.master(), session.child_pid);
                // A queued reply may belong to a job that exited before this
                // poll. Never attach it to the newly sampled process group.
                probe.detected_theme =
                    detector.poll(Some(pid), crate::agent_theme::ExecutionTarget::Remote);
                if let Ok(mut state) = session.detected_theme.lock() {
                    // The server may have enriched this launch with terminal-color
                    // observations. A repeated resolver result cannot erase them.
                    let enriched = state
                        .as_ref()
                        .zip(probe.detected_theme.as_ref())
                        .is_some_and(|(cached, current)| {
                            cached.launch_id == current.launch_id
                                && cached.snapshot.as_ref().is_some_and(|snapshot| {
                                    !snapshot.is_detection_pending() || current.snapshot.is_none()
                                })
                        });
                    if enriched {
                        probe.detected_theme = state.clone();
                    } else {
                        *state = probe.detected_theme.clone();
                    }
                }

                if full_scan
                    && let Some((cwd, refresh_token)) = session.git_probe_target()
                    && let Some(ran) = git.tick_with_refresh(
                        &cwd,
                        refresh_token.as_deref(),
                        STATUS_INTERVAL,
                        super::status::probe_git,
                    )
                {
                    // Cached whether or not it is sent: this cache is what
                    // `catch_up_and_attach` replays to a server that has
                    // just reconnected and has no probe of its own.
                    session.set_git_probe(ran.probe.clone(), refresh_token.clone());
                    if ran.changed
                        && let Some(wire) = session.wire()
                    {
                        let _ = send(&wire, &git_report(&ran.probe, refresh_token));
                    }
                }

                // Only on change: this is a keystroke-free pane's only traffic,
                // and an idle agent should not keep an ssh channel busy.
                if reply.is_none() && last.as_ref() == Some(&probe) {
                    continue;
                }
                if let Some((wire, generation)) = session.wire_and_generation() {
                    let report = probe.clone().into_report(reply);
                    if send(&wire, &report).is_err() {
                        session.detach_if(generation);
                        continue;
                    }
                    if let BrokerToServerMsg::StatusReport {
                        resolved_theme: Some(sent),
                        ..
                    } = report
                        && let Ok(mut queued) = replies.lock()
                        && session.is_held_by(generation)
                        && queued.0.front() == Some(&sent)
                    {
                        queued.take_launch();
                    }
                }
                if probe.child_group_terminated && session.child_exit().is_some() {
                    return;
                }
                last = Some(probe);
            }
        })
        .context("failed to start a remote pane's status pump")?;
    Ok(())
}

/// Read the pty and fan it out: always into the replay buffer, and onto the
/// wire when a server is attached.
pub(super) fn start_output_pump(session: Arc<PaneSession>) -> Result<()> {
    start_output_pump_with_timeout(session, WIRE_WRITE_TIMEOUT)
}

fn start_output_pump_with_timeout(
    session: Arc<PaneSession>,
    timeout: std::time::Duration,
) -> Result<()> {
    thread::Builder::new()
        .name("remote-pane-output".to_owned())
        .spawn(move || {
            let mut buf = [0u8; MAX_STREAM_PAYLOAD];
            loop {
                match nix::unistd::read(session.master(), &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        // Buffer first, always. If the send fails or there is
                        // nobody to send to, these are exactly the bytes a
                        // reconnect will need.
                        if let Some((wire, generation)) = session.append_output(chunk)
                            && send_output(&wire, chunk, timeout).is_err()
                        {
                            // The server went away mid-write. Not a
                            // teardown: keep the pane and keep buffering.
                            session.detach_if(generation);
                        }
                    },
                    Err(nix::errno::Errno::EINTR) => continue,
                    // The master does not block: see `PaneSession::make_master_nonblocking`.
                    Err(nix::errno::Errno::EAGAIN) => {
                        wait_for_output(session.master());
                    },
                    // `EIO` rather than EOF is what a master gives once the last
                    // slave is closed, so this is the ordinary end, not a fault.
                    Err(_) => break,
                }
            }
            // The pty is finished, so anything the child wrote has been read and
            // buffered. Only now can its exit be reported without cutting the
            // last of its output off.
            session.mark_output_drained();
            report_exit_if_complete(&session);
        })
        .context("failed to start a remote pane's output pump")?;
    Ok(())
}

/// Return once a pty has something to read, or has come to its end.
fn wait_for_output(master: std::os::fd::BorrowedFd<'_>) {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    let mut ready = [PollFd::new(master, PollFlags::POLLIN)];
    match poll(&mut ready, PollTimeout::NONE) {
        Ok(_) | Err(nix::errno::Errno::EINTR) => {},
        Err(e) => {
            log::warn!("failed to wait for a remote pane's output: {e}");
            thread::sleep(ERROR_PAUSE);
        },
    }
}

fn pump_control(
    reader: &mut UnixStream,
    session: &Arc<PaneSession>,
    generation: u64,
    wire: &Wire,
    registry: &Arc<PaneRegistry>,
    windowed: bool,
) -> Result<Outcome> {
    let mut input = InputWriter::start(session, generation, wire, windowed)?;
    let outcome = pump_frames(reader, session, generation, wire, registry, &input);
    // Before the pane is free, so that nothing typed here follows the next owner's input.
    input.stop(match &outcome {
        Ok(Outcome::Terminated) => std::time::Duration::ZERO,
        Ok(Outcome::Released | Outcome::Disconnected) | Err(_) => FAREWELL,
    });
    if let Ok(Outcome::Released) = &outcome {
        release_pane(session, generation, wire, input)?;
    }
    outcome
}

fn pump_frames(
    reader: &mut UnixStream,
    session: &Arc<PaneSession>,
    generation: u64,
    wire: &Wire,
    registry: &Arc<PaneRegistry>,
    input: &InputWriter,
) -> Result<Outcome> {
    let child_pid = session.child_pid;
    let mut settled = false;
    loop {
        let frame = match protocol::read_frame(reader)? {
            Some(frame) => frame,
            None => return Ok(Outcome::Disconnected),
        };
        // What a replaced connection still had in flight is older than what its successor has said
        // since, and the successor's session was told that it did not arrive.
        if session.is_superseded(generation) {
            return Ok(Outcome::Disconnected);
        }
        session.note_heard(generation);
        match frame {
            Frame::Input(bytes) => {
                if input.push(bytes)? == Queued::Superseded {
                    return Ok(Outcome::Disconnected);
                }
            },
            Frame::Output(_) => {
                return Err(anyhow!("a server sent an output frame to a broker"));
            },
            Frame::Control(_) => {
                match decode_request(&frame)? {
                    ServerToBrokerMsg::Resize { size, temporary } => {
                        session
                            .resize(
                                &nix::pty::Winsize {
                                    ws_col: size.cols,
                                    ws_row: size.rows,
                                    ws_xpixel: size.width_in_pixels,
                                    ws_ypixel: size.height_in_pixels,
                                },
                                temporary,
                            )
                            .context("failed to resize remote pane")
                            .non_fatal();
                    },
                    ServerToBrokerMsg::GetGitProbe { cwd, refresh_token } => {
                        if cwd.is_empty() {
                            return Err(anyhow!("git probe directory is empty"));
                        }
                        session.request_git_probe(cwd, refresh_token);
                    },
                    ServerToBrokerMsg::AgentTheme(event) => {
                        session
                            .retain_agent_theme(event)
                            .context("retain remote agent palette")
                            .non_fatal();
                    },
                    ServerToBrokerMsg::SignalChild(signal) => {
                        signal_child(child_pid, signal);
                    },
                    ServerToBrokerMsg::AnswerQuestion { token, answer } => {
                        session.answer_question(token, answer);
                    },
                    ServerToBrokerMsg::Terminate => return Ok(Outcome::Terminated),
                    ServerToBrokerMsg::Release => return Ok(Outcome::Released),
                    ServerToBrokerMsg::ListPanes => {
                        send_pane_list(wire, registry)?;
                    },
                    // Being heard is the whole answer.
                    ServerToBrokerMsg::Pong => {},
                    // A second hello, spawn or resume on a live pane means the
                    // peer is confused, but the pane is fine; say so and carry on.
                    other => {
                        log::warn!("unexpected message on a live remote pane: {}", other.kind());
                    },
                }
            },
        }
        // Not after a release, which is also how a session gives back a pane it has no place for.
        if !settled {
            session.settle_owner(generation);
            settled = true;
        }
    }
}

/// Resolve a symbolic signal against the child this broker owns.
///
/// The pid never crosses the wire in either direction, which is the point: a pid
/// from the server's machine would name an unrelated process here, and this
/// child's pid would name an unrelated process there.
fn signal_child(child_pid: ProcessId, signal: ChildSignal) {
    let sig = match signal {
        ChildSignal::Hup => nix::sys::signal::Signal::SIGHUP,
        ChildSignal::Int => nix::sys::signal::Signal::SIGINT,
        ChildSignal::Kill => nix::sys::signal::Signal::SIGKILL,
        // Aimed at the process group, like the local `send_sigcont` — see there
        // for why the leader alone is not enough. Unreachable today: no remote
        // pane ever reports a suspend, so nothing asks for this.
        ChildSignal::Cont => nix::sys::signal::Signal::SIGCONT,
    };
    crate::pty_host::terminal::signal_group_or_leader(child_pid, sig)
        .context("failed to signal remote pane")
        .non_fatal();
}

// --- daemon entry points ---

/// The argv flag that turns this binary into a broker, mirroring
/// `PTY_HOST_FLAG`. Recognised only as argv\[1\], so `main` can branch before
/// clap and the logger.
pub const PTY_BROKER_FLAG: &str = "--pty-broker";

pub fn broker_invocation() -> Option<String> {
    broker_invocation_from_args(std::env::args())
}

/// The environment variable a remote pane's process finds its broker token in.
///
/// Read by `report_agent_hook` below, and by the hook script `yinz hooks install`
/// writes: it is how a hook running on the far side of the transport knows there is no
/// session on this machine to report to, and which pane the broker should relay it to.
pub const PANE_TOKEN_ENV: &str = "YINZ_REMOTE_PANE_TOKEN";

/// Send a hook's event on the named pane's own channel, if a server is attached
/// to it. A pane nobody is attached to has no one to tell; the event is
/// dropped rather than queued, as a local hook's would be with no session.
fn relay_agent_report(
    registry: &Arc<PaneRegistry>,
    pane_token: &str,
    kind: String,
    json: String,
    report_log: Option<&ReportLog>,
) -> bool {
    let mut trace = yinz_agent_runtime::report::ReportTrace::new(
        std::time::Instant::now(),
        report_log.cloned(),
    );
    trace.kind = kind.clone();
    trace.payload_bytes = json.len();
    if let Ok(event) = yinz_types::agent::hook_model::AgentHook::from_json(&json) {
        trace.event = event.hook_event_name().to_owned();
    }
    trace.enter("relay_resolve");
    let result = (|| {
        let session = registry
            .get(pane_token)
            .context("no pane for remote report")?;
        let wire = session.wire().context("no owner for remote report")?;
        trace.enter("relay_lock");
        write_wire(&wire, WIRE_WRITE_TIMEOUT, |writer| {
            trace.enter("relay_write");
            protocol::write_control(writer, &BrokerToServerMsg::AgentReport { kind, json })
        })
    })();
    trace.finish(result.is_ok());
    result.is_ok()
}

fn valid_agent_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 32
        && kind
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

/// `yinz --pty-broker report <kind>`: the hook command a coding agent runs
/// inside a remote pane. Reads the event from stdin and hands it to this
/// machine's broker, which relays it to the pane's server on the pane's own
/// channel, where it is trusted because it came over the transport rather
/// than out of the pane's bytes.
/// One native hook payload off the intake, bounded by what a provider sends.
///
/// The broadcast cap bounds the *normalized* event, not these bytes: a prompt
/// `agent prompt` accepted arrives whole inside `UserPromptSubmit`, so this reads
/// up to [`NATIVE_HOOK_MAX_BYTES`](yinz_types::agent::NATIVE_HOOK_MAX_BYTES) and
/// lets the report's own parse and prune cut it to broadcast size. Rejecting here
/// would discard the acknowledgement before the prune could preserve its
/// fingerprint, and a large final message before it could complete the turn.
fn read_native_hook(reader: &mut impl Read) -> Result<Vec<u8>> {
    let mut json = Vec::new();
    reader
        .take(yinz_types::agent::NATIVE_HOOK_MAX_BYTES as u64 + 1)
        .read_to_end(&mut json)?;
    if json.len() > yinz_types::agent::NATIVE_HOOK_MAX_BYTES {
        return Err(anyhow!("agent hook event exceeds the native payload limit"));
    }
    Ok(json)
}

/// `yinz --pty-broker report`, with this machine's paths resolved by the process.
pub fn report_agent_hook(
    started: std::time::Instant,
    paths: &yinz_runtime::RuntimePaths,
) -> Result<()> {
    let observer = crate::claude_turn::ObserverPaths::new(paths);
    let mut trace =
        yinz_agent_runtime::report::ReportTrace::new(started, Some(observer.report_log()));
    let result = (|| {
        let kind = std::env::args()
            .nth(3)
            .unwrap_or_else(|| "claude".to_owned());
        if !valid_agent_kind(&kind) {
            return Err(anyhow!("invalid remote agent kind"));
        }
        trace.kind = kind.clone();
        trace.enter("stdin_parse");
        let pane_token = std::env::var(PANE_TOKEN_ENV).with_context(|| {
            format!("{PANE_TOKEN_ENV} is not set; this is not a pane of a Yinz remote broker")
        })?;
        let json = String::from_utf8(read_native_hook(&mut std::io::stdin())?)
            .context("agent hook JSON is not UTF-8")?;
        let (event, _) = yinz_agent_runtime::hooks::parse_hook_event(&kind, json.clone())
            .context("invalid agent hook JSON")?;
        trace.event = event.hook_event_name().to_owned();
        trace.payload_bytes = json.len();
        let socket = broker_socket_path(paths.socket_dir());
        report_agent_hook_to_traced(&socket, &pane_token, &kind, &json, &mut trace)?;
        crate::claude_turn::start(
            &kind,
            &event,
            crate::claude_turn::Route::Remote { socket, pane_token },
            &observer,
        )
    })();
    trace.finish(result.is_ok());
    result
}

/// The report itself, against a given broker socket: a fresh connection, the
/// handshake every connection starts with, the report, and the broker's word
/// on whether anyone was there to get it.
///
/// Every step is bounded by [`AGENT_REPORT_TIMEOUT`]: an agent is waiting on this, and a
/// broker that has stopped answering must not be able to hold up the pane's work.
/// `report_log` receives the report's diagnostics, as the local reporter's do.
pub fn report_agent_hook_to(
    socket: &std::path::Path,
    pane_token: &str,
    kind: &str,
    json: &str,
    report_log: Option<ReportLog>,
) -> Result<()> {
    let mut trace =
        yinz_agent_runtime::report::ReportTrace::new(std::time::Instant::now(), report_log);
    trace.kind = kind.to_owned();
    trace.payload_bytes = json.len();
    let result = report_agent_hook_to_traced(socket, pane_token, kind, json, &mut trace);
    trace.finish(result.is_ok());
    result
}

fn report_agent_hook_to_traced(
    socket: &std::path::Path,
    pane_token: &str,
    kind: &str,
    json: &str,
    trace: &mut yinz_agent_runtime::report::ReportTrace,
) -> Result<()> {
    let (event, json) = yinz_agent_runtime::hooks::parse_hook_event(kind, json.to_owned())
        .context("invalid agent hook JSON")?;
    let json = event.broadcast_json(json);
    trace.enter("connect");
    let mut stream = connect_from_hook(socket)?;
    trace.enter("handshake_write");
    protocol::write_control(&mut stream, &hook_hello())?;
    let mut reader = stream
        .try_clone()
        .context("failed to clone the broker connection")?;
    trace.enter("handshake_reply");
    match read_broker_control(&mut reader)? {
        Some(BrokerToServerMsg::HelloAck {
            protocol_version, ..
        }) if protocol_version == REMOTE_PROTOCOL_VERSION => {},
        other => return Err(anyhow!("unexpected broker handshake: {other:?}")),
    }
    trace.enter("write");
    protocol::write_control(
        &mut stream,
        &ServerToBrokerMsg::AgentReport {
            pane_token: pane_token.to_owned(),
            kind: kind.to_owned(),
            json: json.to_owned(),
        },
    )?;
    trace.enter("reply");
    match read_broker_control(&mut reader)? {
        Some(BrokerToServerMsg::AgentReported { delivered: true }) => Ok(()),
        Some(BrokerToServerMsg::AgentReported { delivered: false }) => Err(anyhow!(
            "no session is attached to this pane, so the report had nowhere to go"
        )),
        other => Err(anyhow!("unexpected answer to an agent report: {other:?}")),
    }
}

/// A connection from a hook to this machine's broker, with every step bounded.
fn connect_from_hook(socket: &std::path::Path) -> Result<UnixStream> {
    let stream = UnixStream::connect(socket)
        .with_context(|| format!("no remote pane broker at {}", socket.display()))?;
    stream
        .set_read_timeout(Some(AGENT_REPORT_TIMEOUT))
        .context("failed to bound a hook's connection")?;
    stream
        .set_write_timeout(Some(AGENT_REPORT_TIMEOUT))
        .context("failed to bound a hook's connection")?;
    Ok(stream)
}

fn hook_hello() -> ServerToBrokerMsg {
    ServerToBrokerMsg::Hello {
        protocol_version: REMOTE_PROTOCOL_VERSION,
        yinz_version: VERSION.to_owned(),
        windows_input: false,
        questions: false,
        permissions: false,
    }
}

/// Ask from a hook inside the pane named by `pane_token`, over a broker of this machine whose
/// sockets are under `sockets`. The answer arrives on the returned connection.
pub(crate) fn open_question(
    sockets: &std::path::Path,
    pane_token: &str,
    question: HookQuestion,
) -> Result<(UnixStream, OpenReply)> {
    let mut stream = connect_from_hook(&broker_socket_path(sockets))?;
    protocol::write_control(&mut stream, &hook_hello())?;
    match read_broker_control(&mut stream)? {
        Some(BrokerToServerMsg::HelloAck {
            protocol_version,
            questions: true,
            permissions,
            ..
        }) if protocol_version == REMOTE_PROTOCOL_VERSION
            && (permissions || question.permission.is_none()) => {},
        Some(BrokerToServerMsg::HelloAck { .. }) => {
            return Err(anyhow!(
                "the broker of this pane runs a Yinz that cannot take {}",
                question.plural()
            ));
        },
        other => return Err(anyhow!("unexpected broker handshake: {other:?}")),
    }
    protocol::write_control(
        &mut stream,
        &ServerToBrokerMsg::OpenQuestion {
            pane_token: pane_token.to_owned(),
            question,
        },
    )?;
    match read_broker_control(&mut stream)? {
        Some(BrokerToServerMsg::QuestionReply { refused: None }) => {
            Ok((stream, OpenReply::Registered))
        },
        Some(BrokerToServerMsg::QuestionReply {
            refused: Some(reason),
        }) => Ok((stream, OpenReply::Refused(reason))),
        other => Err(anyhow!("unexpected answer to a question: {other:?}")),
    }
}

fn read_broker_control(reader: &mut UnixStream) -> Result<Option<BrokerToServerMsg>> {
    match protocol::read_frame(reader)? {
        None => Ok(None),
        Some(frame @ Frame::Control(_)) => frame.decode_control().map(Some),
        Some(_) => Err(anyhow!("expected a control frame from the broker")),
    }
}

fn broker_invocation_from_args<I: IntoIterator<Item = String>>(args: I) -> Option<String> {
    let mut args = args.into_iter();
    let _bin = args.next();
    if args.next().as_deref() != Some(PTY_BROKER_FLAG) {
        return None;
    }
    Some(args.next().unwrap_or_default())
}

/// Where this machine's broker listens.
///
/// Computed here and never on the connecting side: the socket dir resolves
/// differently per platform, and the connecting machine cannot know which
/// applies. `ensure` prints this back over ssh for exactly that reason.
///
/// The protocol version is in the name because `ensure` cannot ask a running
/// broker what it speaks — it prints *its own* constant, so a daemon left over
/// from a build before a version bump would be adopted by a newer binary and
/// answer a handshake it does not understand. A version in the path means a new
/// binary simply starts its own broker alongside the old one, which keeps
/// serving the panes it already has until they exit.
pub fn broker_socket_path(sockets: &std::path::Path) -> std::path::PathBuf {
    sockets.join(yinz_ipc::consts::pty_broker_socket_name(
        REMOTE_PROTOCOL_VERSION,
    ))
}

/// Brokers under different socket roots can share a log directory, but must rotate independently.
pub fn broker_log_file(paths: &yinz_runtime::RuntimePaths) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};

    let socket = broker_socket_path(paths.socket_dir());
    // The directory may not exist yet, and logging must not prevent startup.
    let absolute = std::path::absolute(&socket).unwrap_or(socket);
    let key: String = Sha256::digest(absolute.as_os_str().as_encoded_bytes())[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    paths
        .log_dir()
        .join(format!("pty-broker-v{REMOTE_PROTOCOL_VERSION}-{key}.log"))
}

/// `yinz --pty-broker ensure` — make sure a broker is up and say where.
///
/// Prints one JSON line and exits. Output is the contract with `ssh::bootstrap`,
/// so it goes to stdout and nothing else may.
pub fn ensure(paths: &yinz_runtime::RuntimePaths) -> Result<()> {
    let socket = broker_socket_path(paths.socket_dir());
    ensure_socket(&socket, &broker_log_file(paths), spawn_detached_broker)?;

    println!(
        "{}",
        serde_json::json!({
            "socket": socket.to_string_lossy(),
            "protocol_version": REMOTE_PROTOCOL_VERSION,
            "yinz_version": VERSION,
        })
    );
    Ok(())
}

fn ensure_socket(
    socket: &std::path::Path,
    log_file: &std::path::Path,
    start: impl FnOnce(&std::path::Path) -> Result<()>,
) -> Result<()> {
    check_socket_path_length(socket, 0)?;
    if !broker_is_reachable(socket)? {
        start(socket)?;
        await_socket(socket)
            .with_context(|| format!("check the broker log at {}", log_file.display()))?;
    }
    Ok(())
}

fn broker_is_reachable(socket: &std::path::Path) -> Result<bool> {
    match yinz_ipc::consts::ipc_connect(socket) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        },
        Err(error) => Err(error)
            .with_context(|| format!("failed to connect to broker at {}", socket.display())),
    }
}

fn spawn_detached_broker(socket: &std::path::Path) -> Result<()> {
    let exe = std::env::current_exe().context("could not resolve our own binary")?;
    let mut command = std::process::Command::new(exe);
    command
        .arg(PTY_BROKER_FLAG)
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Its own session, so it outlives the ssh that started it. Without this
        // the broker — and every pane on this machine — would die with the
        // bootstrap connection.
        .child_setup([Step::NewSession]);
    command
        .spawn()
        .with_context(|| format!("failed to start a broker listening on {}", socket.display()))?;
    Ok(())
}

fn await_socket(socket: &std::path::Path) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if broker_is_reachable(socket)? {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Err(anyhow!(
        "a broker was started but never began listening on {}",
        socket.display()
    ))
}

/// `yinz --pty-broker serve` — the daemon itself.
pub fn serve_forever(paths: &yinz_runtime::RuntimePaths) -> Result<()> {
    if yinz_runtime::logging::configure_logger_at(paths, &broker_log_file(paths)).is_ok() {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Formatted panic messages can contain the request that triggered them.
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .unwrap_or("dynamic message omitted");
            let location = info
                .location()
                .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
            log::error!("broker panicked at {location}: {message}");
            previous(info);
        }));
    }
    run_broker(paths).inspect_err(|error| log::error!("broker startup failed: {error:#}"))
}

fn run_broker(paths: &yinz_runtime::RuntimePaths) -> Result<()> {
    let socket = broker_socket_path(paths.socket_dir());
    let Some((_ownership, listener)) = bind_broker(&socket)? else {
        return Ok(());
    };
    let host_bin = std::env::current_exe().context("could not resolve our own binary")?;
    let log = crate::claude_turn::ObserverPaths::new(paths).report_log();
    let recovery = Recovery::new(paths.socket_dir().to_path_buf());
    serve(listener, host_bin, Some(recovery), Some(log))
}

fn bind_broker(socket: &std::path::Path) -> Result<Option<(SessionOwnership, UnixListener)>> {
    check_socket_path_length(socket, 0)?;
    if let Some(parent) = socket.parent() {
        ensure_secure_dir(parent)?;
    }
    let Some(ownership) = SessionOwnership::acquire(socket)
        .with_context(|| format!("failed to claim broker socket {}", socket.display()))?
    else {
        return Ok(None);
    };
    let listener = ownership
        .bind()
        .with_context(|| format!("failed to bind {}", socket.display()))?;
    let interprocess::local_socket::Listener::UdSocket(listener) = listener;
    // Owner only: this socket starts processes as us.
    secure_socket(socket, 0o600)?;
    Ok(Some((ownership, listener.into())))
}

/// How long to pause after a failure that would only repeat at once.
const ERROR_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

type ConnectionWork = Box<dyn FnOnce() + Send>;

/// Accept panes until the listener dies.
///
/// `recovery` finds the panes of a broker that died before this one; in-process tests can pass
/// `None`. `report_log` receives relayed hook reports' diagnostics.
pub(super) fn serve(
    listener: UnixListener,
    host_bin: std::path::PathBuf,
    recovery: Option<Recovery>,
    report_log: Option<ReportLog>,
) -> Result<()> {
    serve_with(listener, host_bin, recovery, report_log, |work| {
        thread::Builder::new()
            .name("remote-pane".to_owned())
            .spawn(work)
            .map(|_| ())
    })
}

fn serve_with(
    listener: UnixListener,
    host_bin: std::path::PathBuf,
    recovery: Option<Recovery>,
    report_log: Option<ReportLog>,
    start_thread: impl Fn(ConnectionWork) -> std::io::Result<()>,
) -> Result<()> {
    let registry = Arc::new(PaneRegistry::with_recovery(recovery));

    let reaper_registry = registry.clone();
    thread::Builder::new()
        .name("remote-pane-reaper".to_owned())
        .spawn(move || {
            // Read once: the timeout cannot change under a running broker, and
            // the sweep interval is derived from it.
            let timeout = orphan_timeout();
            let interval = reap_interval(timeout);
            loop {
                thread::sleep(interval);
                reaper_registry.reap_orphans(timeout);
            }
        })
        .context("failed to start the remote pane reaper")?;

    // Before anybody is answered, or the first to ask would be told that its pane is gone.
    // Connections wait in the backlog meanwhile.
    if let Some(recovery) = &registry.recovery {
        recovery.pick_up_panes(&registry);
    }

    // Every pane of every session on this machine hangs on this loop, so nothing that goes wrong
    // with one connection may end it.
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                log::warn!("broker accept failed: {e}");
                thread::sleep(ERROR_PAUSE);
                continue;
            },
        };
        let host_bin = host_bin.clone();
        let registry = registry.clone();
        let report_log = report_log.clone();
        let started = start_thread(Box::new(move || {
            if let Err(e) = serve_connection(stream, &host_bin, &registry, report_log.as_ref()) {
                log::warn!("remote pane connection ended: {e:#}");
            }
        }));
        if let Err(e) = started {
            // The stream went with the work, so the peer sees its connection close and tries again.
            log::warn!("dropped a broker connection, because no thread could be started: {e}");
            thread::sleep(ERROR_PAUSE);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_broker_tests.rs"]
mod pty_host_remote_broker_tests;
