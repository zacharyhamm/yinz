use anyhow;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};
use std::{fs, io};
use yinz_ipc::probe::SessionProbe;
use yinz_ipc::probe::{classify_probe_connect_error, classify_probe_reply};
use yinz_runtime::session_checkpoint::SessionCheckpoint;
use yinz_types::internal_ids::SessionName;
use {
    yinz_ipc::consts::is_ipc_socket, yinz_ipc::consts::is_session_socket_name,
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::IpcSenderWithContext, yinz_ipc::ipc::ServerToClientMsg,
    yinz_runtime::RuntimePaths, yinz_types::data::SessionInfo, yinz_types::input::layout::Layout,
};
use {yinz_runtime::errors::prelude::Context, yinz_runtime::errors::prelude::LoggableError};

/// Probe every candidate socket at once and keep the ones that answered.
///
/// Serially, the cost of enumeration is the number of sessions times
/// `PROBE_TIMEOUT` in the worst case — on a machine with a dozen long-lived
/// sessions that is seconds of latency on every `yinz ls`, and it grows with
/// the number of sessions a user happens to have left running. Probes are
/// independent and spend all their time blocked on a socket, so the whole set
/// costs one timeout instead of N.
///
/// Order is not preserved; both callers below impose their own.
fn probe_sockets<T: Send>(
    paths: &RuntimePaths,
    candidates: Vec<(SessionName, T)>,
) -> Result<Vec<(SessionName, T)>, io::ErrorKind> {
    // Only a server that answers is listed. An unresponsive one is not offered
    // for attaching — attaching to it would hang — but it is not forgotten
    // either: `session_status` still reports it, so nothing creates a new
    // session over its socket, and `probe_sockets_with_status` below still
    // shows it to a person running `yinz ls`.
    Ok(probe_sockets_with_status(paths, candidates)?
        .into_iter()
        .filter(|(_, _, status)| matches!(status, SessionProbe::Alive))
        .map(|(name, extra, _)| (name, extra))
        .collect())
}

/// The same sweep, keeping what each probe found instead of discarding it.
///
/// `yinz ls` and `yinz kill-all-sessions` want this: listing must show a
/// wedged session, and killing must still attempt it. Other callers are choosing
/// a session to attach to or a name to create, where "answered" is the only
/// useful answer.
fn probe_sockets_with_status<T: Send>(
    paths: &RuntimePaths,
    candidates: Vec<(SessionName, T)>,
) -> Result<Vec<(SessionName, T, SessionProbe)>, io::ErrorKind> {
    probe_sockets_with(candidates, |name| session_status(paths, name))
}

fn probe_sockets_with<T: Send>(
    candidates: Vec<(SessionName, T)>,
    probe: impl Fn(&SessionName) -> Result<SessionProbe, io::ErrorKind> + Sync,
) -> Result<Vec<(SessionName, T, SessionProbe)>, io::ErrorKind> {
    #[cfg(all(test, unix))]
    let before_spawn = tests::before_probe_spawn;
    #[cfg(not(all(test, unix)))]
    let before_spawn = |_| Ok(());
    sweep_with(candidates, probe, before_spawn)
}

/// Exercise partial startup of the real scoped socket sweep with controlled I/O.
#[cfg(feature = "attachment-test-support")]
pub fn probe_sweep_for_test(
    probe: impl Fn(&SessionName) -> Result<SessionProbe, io::ErrorKind> + Sync,
    before_spawn: impl Fn(usize) -> io::Result<()>,
) -> Result<(), io::ErrorKind> {
    sweep_with(
        vec![
            (SessionName::new("first"), ()),
            (SessionName::new("second"), ()),
        ],
        probe,
        before_spawn,
    )
    .map(|_| ())
}

fn sweep_with<T: Send>(
    candidates: Vec<(SessionName, T)>,
    probe: impl Fn(&SessionName) -> Result<SessionProbe, io::ErrorKind> + Sync,
    before_spawn: impl Fn(usize) -> io::Result<()>,
) -> Result<Vec<(SessionName, T, SessionProbe)>, io::ErrorKind> {
    std::thread::scope(|scope| {
        let mut workers = Vec::with_capacity(candidates.len());
        let mut started = Ok(());
        let probe = &probe;
        for (name, extra) in candidates {
            let worker = before_spawn(workers.len()).and_then(|()| {
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    let status = probe(&name).unwrap_or(SessionProbe::Unresponsive);
                    (name, extra, status)
                })
            });
            match worker {
                Ok(worker) => workers.push(worker),
                Err(error) => {
                    started = Err(error.kind());
                    break;
                },
            }
        }
        // Preserve caller order and omit panicked probes. A partial sweep cannot
        // establish absence, even when every worker that did start succeeded.
        let rows = workers
            .into_iter()
            .filter_map(|worker| worker.join().ok())
            .collect();
        started.map(|()| rows)
    })
}

#[derive(Clone, Copy)]
struct SocketTimes {
    modified: Option<SystemTime>,
    age: Duration,
}

/// Every candidate socket in the session directory, with its ordering and display times.
///
/// Shared by the indexed and age-based discovery sweeps.
fn session_socket_candidates(
    paths: &RuntimePaths,
) -> Result<Vec<(SessionName, SocketTimes)>, io::ErrorKind> {
    session_socket_candidates_in(paths.socket_dir())
}

fn session_socket_candidates_in(
    sock_dir: &Path,
) -> Result<Vec<(SessionName, SocketTimes)>, io::ErrorKind> {
    let files = match fs::read_dir(sock_dir) {
        Ok(files) => files,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.kind()),
    };
    // Individual entries can disappear during enumeration. A missing timestamp
    // still allows a candidate to answer and be ranked after known timestamps.
    Ok(files
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if !is_session_socket_name(&name) || !is_ipc_socket(&entry.file_type().ok()?) {
                return None;
            }
            let metadata = entry.metadata().ok();
            let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
            // Keep display age based on creation time where the filesystem supplies it.
            let age = metadata
                .and_then(|meta| meta.created().ok())
                .or(modified)
                .and_then(|time| time.elapsed().ok())
                .unwrap_or_default();
            Some((
                SessionName::new(name),
                SocketTimes {
                    modified,
                    age: Duration::from_secs(age.as_secs()),
                },
            ))
        })
        .collect())
}

pub fn get_sessions(paths: &RuntimePaths) -> Result<Vec<(SessionName, Duration)>, io::ErrorKind> {
    Ok(probe_sockets(paths, session_socket_candidates(paths)?)?
        .into_iter()
        .map(|(name, times)| (name, times.age))
        .collect())
}

/// Every session with a socket, answering or not.
///
/// Deliberately separate from `get_sessions` rather than a widening of it: the
/// callers of that one are picking a session to attach to or a name to create
/// over, and handing them a wedged session would have them hang on it or build
/// on top of a live server. Listing and kill-all are the callers that need the
/// whole picture.
pub fn get_sessions_with_status(
    paths: &RuntimePaths,
) -> Result<Vec<(SessionName, Duration, SessionProbe)>, io::ErrorKind> {
    Ok(
        probe_sockets_with_status(paths, session_socket_candidates(paths)?)?
            .into_iter()
            .map(|(name, times, status)| (name, times.age, status))
            .collect(),
    )
}

pub fn get_resurrectable_sessions(paths: &RuntimePaths) -> Vec<(SessionName, Duration)> {
    match fs::read_dir(paths.session_info_dir()) {
        Ok(files_in_session_info_folder) => {
            let files_that_are_folders = files_in_session_info_folder
                .filter_map(|f| f.ok().map(|f| f.path()))
                .filter(|f| f.is_dir());
            files_that_are_folders
                .filter_map(|folder_name| {
                    let checkpoint = SessionCheckpoint::read(&folder_name).to_log().ok()?;
                    let layout_file_name = checkpoint.layout_path();
                    // Try to get creation time, fall back to modification time on platforms where it's not supported (e.g., musl)
                    let ctime = std::fs::metadata(&layout_file_name)
                        .ok()
                        .and_then(|metadata| {
                            metadata.created().ok().or_else(|| metadata.modified().ok())
                        });
                    let elapsed_duration = ctime
                        .map(|ctime| {
                            Duration::from_secs(ctime.elapsed().ok().unwrap_or_default().as_secs())
                        })
                        .unwrap_or_default();
                    let session_name = folder_name
                        .file_name()
                        .map(|f| std::path::PathBuf::from(f).display().to_string())?;
                    if std::path::Path::new(&layout_file_name).exists() {
                        Some((SessionName::new(session_name), elapsed_duration))
                    } else {
                        None
                    }
                })
                .collect()
        },
        Err(e) => {
            log::error!(
                "Failed to read session_info cache folder: \"{:?}\": {:?}",
                paths.session_info_dir(),
                e
            );
            vec![]
        },
    }
}

pub fn get_resurrectable_session_names(paths: &RuntimePaths) -> Vec<SessionName> {
    match fs::read_dir(paths.session_info_dir()) {
        Ok(files_in_session_info_folder) => {
            let files_that_are_folders = files_in_session_info_folder
                .filter_map(|f| f.ok().map(|f| f.path()))
                .filter(|f| f.is_dir());
            files_that_are_folders
                .filter_map(|folder_name| {
                    let checkpoint = SessionCheckpoint::read(&folder_name).to_log().ok()?;
                    let resurrection_layout_file = checkpoint.layout_path();
                    if std::path::Path::new(&resurrection_layout_file).exists() {
                        folder_name
                            .file_name()
                            .map(|f| SessionName::new(f.to_string_lossy()))
                    } else {
                        None
                    }
                })
                .collect()
        },
        Err(e) => {
            log::error!(
                "Failed to read session_info cache folder: \"{:?}\": {:?}",
                paths.session_info_dir(),
                e
            );
            vec![]
        },
    }
}

pub fn get_sessions_sorted_by_mtime(paths: &RuntimePaths) -> anyhow::Result<Vec<SessionName>> {
    Ok(get_responding_sessions_in_index_order(paths)
        .map_err(io::Error::from)
        .context("read session socket directory")?
        .into_iter()
        .map(|(name, _)| name)
        .collect())
}

pub fn get_responding_sessions_in_index_order(
    paths: &RuntimePaths,
) -> Result<Vec<(SessionName, Duration)>, io::ErrorKind> {
    Ok(responding_sessions(
        get_sessions_with_status_in_index_order(paths)?,
    ))
}

/// One discovery sweep shared by the indexed selectors and the explicit list.
pub fn get_sessions_with_status_in_index_order(
    paths: &RuntimePaths,
) -> Result<Vec<(SessionName, Duration, SessionProbe)>, io::ErrorKind> {
    Ok(session_index_order(probe_sockets_with_status(
        paths,
        session_socket_candidates(paths)?,
    )?))
}

fn session_index_order(
    mut sessions: Vec<(SessionName, SocketTimes, SessionProbe)>,
) -> Vec<(SessionName, Duration, SessionProbe)> {
    sessions.sort_by(|(a, a_times, _), (b, b_times, _)| {
        let a_mtime = a_times.modified;
        let b_mtime = b_times.modified;
        (a_mtime.is_none(), a_mtime, a.as_str()).cmp(&(b_mtime.is_none(), b_mtime, b.as_str()))
    });
    sessions
        .into_iter()
        .map(|(name, times, status)| (name, times.age, status))
        .collect()
}

fn responding_sessions(
    sessions: Vec<(SessionName, Duration, SessionProbe)>,
) -> Vec<(SessionName, Duration)> {
    sessions
        .into_iter()
        .filter_map(|(name, age, status)| (status == SessionProbe::Alive).then_some((name, age)))
        .collect()
}

/// How long to wait for a server to answer a liveness probe.
///
/// A wedged server is not a dead one: it accepts the connection and then never
/// replies, because the reply comes from a main loop that has stopped turning.
/// Without a deadline the probe below blocks forever, and since every
/// enumeration path funnels through it, one wedged session hangs `yinz`,
/// `yinz attach`, `yinz ls` and `yinz action` — for unrelated sessions
/// too, and for a brand new session that has nothing to do with any of them.
///
/// Generous rather than tight: this is a loopback socket answering a constant,
/// so a healthy server replies in well under a millisecond even under load. The
/// margin is for a machine thrashing, not for a slow reply.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Probe a session socket to check if a server is alive.
///
/// "Alive" here means *answering*, which is the property callers actually need —
/// a server that cannot reply to `ConnStatus` cannot accept a client either.
#[cfg(unix)]
pub fn named_socket_status(
    paths: &RuntimePaths,
    name: &SessionName,
    deadline: Option<Instant>,
) -> Result<SessionProbe, io::ErrorKind> {
    let path = paths.socket_dir().join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !is_ipc_socket(&metadata.file_type()) => {
            return Err(io::ErrorKind::AlreadyExists)
        },
        Ok(_) => {},
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(SessionProbe::Absent),
        Err(error) => return Err(error.kind()),
    }
    probe_socket(&path, deadline)
}

#[cfg(unix)]
fn probe_socket(
    path: &std::path::Path,
    deadline: Option<Instant>,
) -> Result<SessionProbe, io::ErrorKind> {
    let stream = match yinz_ipc::consts::ipc_connect(path) {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => return Err(error.kind()),
        Err(error) => return classify_probe_connect_error(error.kind()),
    };
    let end = Instant::now() + PROBE_TIMEOUT;
    let end = deadline.map_or(end, |limit| limit.min(end));
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    if sender
        .send_client_msg_until(ClientToServerMsg::ConnStatus, end)
        .is_err()
    {
        return Ok(SessionProbe::Unresponsive);
    }
    let mut receiver: IpcReceiverWithContext<ServerToClientMsg> =
        sender.get_receiver().map_err(|error| error.kind())?;
    let reply = receiver.recv_server_msg_until(end);
    Ok(if Instant::now() > end {
        SessionProbe::Unresponsive
    } else {
        classify_probe_reply(reply)
    })
}

/// Compatibility view for inventory and ordinary session selection.
pub fn session_status(
    paths: &RuntimePaths,
    name: &SessionName,
) -> Result<SessionProbe, io::ErrorKind> {
    let path = paths.socket_dir().join(name);
    match fs::metadata(&path) {
        #[cfg(unix)]
        Ok(metadata) if is_ipc_socket(&metadata.file_type()) => match probe_socket(&path, None) {
            Err(io::ErrorKind::ConnectionRefused) => Ok(SessionProbe::Absent),
            status => status,
        },
        #[cfg(not(unix))]
        Ok(metadata) if is_ipc_socket(&metadata.file_type()) => Ok(SessionProbe::Alive),
        Ok(_) => Ok(SessionProbe::Absent),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SessionProbe::Absent),
        Err(error) => Err(error.kind()),
    }
}

/// Ask a session's server to shut itself down.
///
/// Returns whether the request was delivered. It can fail for the reason that
/// makes killing worth doing in the first place: a server too wedged to accept
/// a connection cannot be told anything, and `ipc_connect` gives up on it after
/// `IPC_CONNECT_TIMEOUT`. Reporting that rather than exiting here lets the
/// caller say something useful about a server that has to be killed from
/// outside.
pub fn kill_session(paths: &RuntimePaths, name: &SessionName) -> io::Result<()> {
    use yinz_ipc::consts::ipc_connect;
    let path = &paths.socket_dir().join(name);
    let stream = ipc_connect(path)?;
    IpcSenderWithContext::<ClientToServerMsg>::new(stream)
        .send_client_msg(ClientToServerMsg::KillSession)
        .map_err(|e| io::Error::other(format!("{e:?}")))
}

/// How long `session_left` gives a server that was told to shut down.
///
/// A few probes' worth. A server that is turning unlinks its socket within
/// milliseconds of the request, and one that is not will not do so however
/// long this waits; the margin is for a thrashing machine, as `PROBE_TIMEOUT`'s
/// is.
pub const KILL_CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether a session's socket went away, polled for up to `within`.
///
/// For after a `KillSession` was delivered to a server a probe had already
/// found unresponsive. Delivery proves nothing there: the router that accepted
/// the frame only hands it on to the main loop, which is the loop whose
/// silence made the probe say so. The server unlinks its socket on the way
/// out, so the socket going is the shutdown having happened, and its staying
/// is the request sitting in a queue nobody is draining.
pub fn session_left(
    paths: &RuntimePaths,
    name: &SessionName,
    within: Duration,
) -> Result<bool, io::ErrorKind> {
    let deadline = Instant::now() + within;
    loop {
        if session_status(paths, name)? == SessionProbe::Absent {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn delete_session(paths: &RuntimePaths, name: &SessionName, force: bool) -> io::Result<()> {
    validate_session_name(name.as_str())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let folder = paths.session_info_folder(name);
    let socket = paths.socket_dir().join(name);
    if force {
        delete_session_after_shutdown(&folder, &socket, session_status(paths, name), || {
            yinz_ipc::ipc::kill_session_with_completion(&socket)
        })
    } else {
        delete_session_folder(&folder, &socket, false, None)
    }
}

fn delete_session_after_shutdown(
    folder: &Path,
    socket: &Path,
    status: Result<SessionProbe, io::ErrorKind>,
    shutdown: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match status? {
        SessionProbe::Absent => {},
        SessionProbe::Alive | SessionProbe::Unresponsive => {
            shutdown().map_err(|error| {
                io::Error::other(format!("session shutdown was not confirmed: {error}"))
            })?;
        },
        SessionProbe::Denied => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot confirm session shutdown: probing is not permitted",
            ));
        },
    }
    delete_session_folder(folder, socket, true, None)
}

pub fn saved_generation(paths: &RuntimePaths, name: &SessionName) -> io::Result<String> {
    validate_session_name(name.as_str()).map_err(io::Error::other)?;
    checkpoint_generation(&paths.session_info_folder(name))
}

fn checkpoint_generation(folder: &Path) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let checkpoint = SessionCheckpoint::read(folder).map_err(io::Error::other)?;
    let layout = checkpoint.layout_path();
    let metadata = fs::metadata(&layout)?;
    // Publications replace the checkpoint directory. Legacy flat layouts can change in place.
    let directory = layout
        .parent()
        .ok_or_else(|| io::Error::other("missing checkpoint directory"))?;
    if directory == folder {
        return Ok(format!(
            "flat:{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        ));
    }
    directory
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("invalid checkpoint generation"))
}

pub fn delete_confirmed_session(
    paths: &RuntimePaths,
    name: &SessionName,
    generation: &str,
) -> io::Result<()> {
    validate_session_name(name.as_str()).map_err(io::Error::other)?;
    delete_session_folder(
        &paths.session_info_folder(name),
        &paths.socket_dir().join(name),
        false,
        Some(generation),
    )
}

fn delete_session_folder(
    folder: &Path,
    socket: &Path,
    wait_for_shutdown: bool,
    expected: Option<&str>,
) -> io::Result<()> {
    use yinz_ipc::session_ownership::SessionOwnership;

    // Retain the name claim through removal so startup and rename cannot reuse it midway.
    let _ownership = if wait_for_shutdown {
        SessionOwnership::acquire_for_startup(socket)
    } else {
        SessionOwnership::acquire(socket)
    }
    .map_err(io::Error::other)?
    .ok_or_else(|| {
        io::Error::other("session is still owned; refusing to delete its saved state")
    })?;
    // Older servers may not hold a name claim. A failed probe must not authorize deletion.
    match yinz_ipc::consts::ipc_connect(socket) {
        Ok(_) => Err(io::Error::other(
            "session is still running; refusing to delete its saved state",
        )),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            if let Some(expected) = expected
                && checkpoint_generation(folder)? != expected
            {
                return Err(io::Error::other("Saved session changed — confirm again"));
            }
            fs::remove_dir_all(folder)
        },
        Err(error) => Err(error),
    }
}

#[derive(Debug, Clone)]
pub enum SessionNameMatch {
    AmbiguousPrefix(Vec<SessionName>),
    UniquePrefix(SessionName),
    Exact(SessionName),
    None,
}

pub fn match_session_name(
    paths: &RuntimePaths,
    prefix: &str,
) -> Result<SessionNameMatch, io::ErrorKind> {
    let sessions = get_sessions(paths)?;

    let filtered_sessions: Vec<_> = sessions
        .iter()
        .filter(|s| s.0.as_str().starts_with(prefix))
        .collect();

    if filtered_sessions.iter().any(|s| s.0.as_str() == prefix) {
        return Ok(SessionNameMatch::Exact(prefix.into()));
    }

    Ok({
        match &filtered_sessions[..] {
            [] => SessionNameMatch::None,
            [s] => SessionNameMatch::UniquePrefix(s.0.clone()),
            _ => SessionNameMatch::AmbiguousPrefix(
                filtered_sessions.into_iter().map(|s| s.0.clone()).collect(),
            ),
        }
    })
}

/// Whether a server by this name is up and answering.
///
/// `false` covers both an absent server and an unresponsive one; a caller about
/// to create or resurrect a session must use `session_status` and refuse on
/// `Unresponsive`, or it will spawn a second server over a live socket.
pub fn session_exists(paths: &RuntimePaths, name: &SessionName) -> Result<bool, io::ErrorKind> {
    session_status(paths, name).map(|status| status == SessionProbe::Alive)
}

// if the session is resurrecable, the returned layout is the one to be used to resurrect it
pub fn resurrection_layout(
    paths: &RuntimePaths,
    session_name_to_resurrect: &SessionName,
) -> Result<Option<Layout>, String> {
    let checkpoint = SessionCheckpoint::read(&paths.session_info_folder(session_name_to_resurrect))
        .map_err(|error| format!("{error:#}"))?;
    let layout_file_name = checkpoint.layout_path();
    let raw_layout = match std::fs::read_to_string(&layout_file_name) {
        Ok(raw_layout) => raw_layout,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to read resurrection layout {}: {e}",
                layout_file_name.display()
            ))
        },
    };
    match yinz_config::kdl::layout::from_kdl(
        &raw_layout,
        Some(layout_file_name.display().to_string()),
        None,
        None,
    ) {
        Ok(layout) => Ok(Some(layout)),
        Err(e) => {
            log::error!(
                "Failed to parse resurrection layout file {}: {}",
                layout_file_name.display(),
                e.diagnostic_message()
            );
            Err(format!(
                "Failed to parse resurrection layout file {}: {}.",
                layout_file_name.display(),
                e.diagnostic_message()
            ))
        },
    }
}

pub fn validate_session_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err(
            "Session name cannot be empty. Please provide a specific session name.".to_string(),
        );
    }
    if name == "."
        || name == ".."
        || name == yinz_ipc::consts::SESSION_OWNERSHIP_DIR
        || name == yinz_ipc::consts::SESSION_CREATION_LOCK_DIR
    {
        return Err(format!("Invalid session name: \"{}\".", name));
    }
    if name.contains('/') {
        return Err("Session name cannot contain '/'.".to_string());
    }
    if !is_session_socket_name(name) {
        return Err(format!(
            "\"{name}\" is the pty broker's socket, not a session. It keeps panes alive \
             across server restarts; do not kill or delete it."
        ));
    }
    Ok(())
}

pub fn read_live_session_states(
    current_session_name: &SessionName,
    sock_dir: &Path,
    session_info_cache_dir: &Path,
) -> BTreeMap<SessionName, SessionInfo> {
    let mut other_session_names: Vec<(SessionName, Duration)> = vec![];
    let mut session_infos_on_machine = BTreeMap::new();
    if let Ok(files) = fs::read_dir(sock_dir) {
        files.for_each(|file| {
            if let Ok(file) = file
                && let Ok(file_name) = file.file_name().into_string()
                && is_session_socket_name(&file_name)
                && file
                    .file_type()
                    .map(|file_type| is_ipc_socket(&file_type))
                    .unwrap_or(false)
            {
                let creation_time = std::fs::metadata(file.path())
                    .ok()
                    .and_then(|f| f.created().ok().or_else(|| f.modified().ok()))
                    .and_then(|d| d.elapsed().ok())
                    .unwrap_or_default();
                other_session_names.push((SessionName::new(file_name), creation_time));
            }
        });
    }

    // Start every probe before joining so BSD stale-socket retries overlap.
    let probes: Vec<_> = other_session_names
        .into_iter()
        .map(|(session_name, creation_time)| {
            let socket_path = sock_dir.join(&session_name);
            std::thread::spawn(move || {
                if let Err(error) = yinz_ipc::consts::ipc_connect(&socket_path)
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    )
                {
                    return None;
                }
                Some((session_name, creation_time))
            })
        })
        .collect();
    for (session_name, creation_time) in probes
        .into_iter()
        .filter_map(|probe| probe.join().ok().flatten())
    {
        if let Ok(mut session_info) =
            read_session_state(current_session_name, &session_name, session_info_cache_dir)
        {
            session_info.creation_time = creation_time;
            session_infos_on_machine.insert(session_name, session_info);
        }
    }
    session_infos_on_machine
}

/// What a session last saved about itself. It can have stopped since.
pub fn read_session_state(
    current_session_name: &SessionName,
    session_name: &SessionName,
    session_info_cache_dir: &Path,
) -> anyhow::Result<SessionInfo> {
    let checkpoint = SessionCheckpoint::read(&session_info_cache_dir.join(session_name))?;
    let raw_session_info = fs::read_to_string(checkpoint.metadata_path())
        .context("failed to read session checkpoint metadata")?;
    crate::metadata::session_info::from_string(&raw_session_info, current_session_name)
        .map_err(|error| anyhow::anyhow!("failed to parse session checkpoint metadata: {error}"))
}

pub fn read_live_session_states_default_dirs(
    paths: &RuntimePaths,
    current_session_name: &SessionName,
) -> BTreeMap<SessionName, SessionInfo> {
    read_live_session_states(
        current_session_name,
        paths.socket_dir(),
        paths.session_info_dir(),
    )
}

pub fn generate_unique_session_name(
    paths: &RuntimePaths,
) -> Result<Option<SessionName>, io::ErrorKind> {
    use yinz_runtime::logging::startup_stage;
    let sessions =
        startup_stage("session.probe_existing", || get_sessions(paths)).map(|sessions| {
            sessions
                .iter()
                .map(|s| s.0.clone())
                .collect::<Vec<SessionName>>()
        });
    let dead_sessions = startup_stage("session.read_checkpoints", || {
        get_resurrectable_session_names(paths)
    });
    let sessions = sessions?;

    let name = get_name_generator()
        .take(1000)
        .map(SessionName::new)
        .find(|name| !sessions.contains(name) && !dead_sessions.contains(name));

    {
        Ok(name)
    }
}

/// Create a new random name generator
///
/// Used to provide a memorable handle for a session when users don't specify a session name when the session is
/// created.
///
/// Uses the list of adjectives and nouns defined below, with the intention of avoiding unfortunate
/// and offensive combinations. Care should be taken when adding or removing to either list due to the birthday paradox/
/// hash collisions, e.g. with 4096 unique names, the likelihood of a collision in 10 session names is 1%.
pub fn get_name_generator() -> impl Iterator<Item = String> {
    names::Generator::new(ADJECTIVES, NOUNS, names::Name::Plain)
}

/// Generates a random human-readable name using curated adjectives and nouns.
/// Returns a single name in the format: AdjectiveNoun (e.g., "BraveRustacean")
pub fn generate_random_name() -> String {
    get_name_generator().next().unwrap()
}

const ADJECTIVES: &[&str] = &[
    "adamant",
    "adept",
    "adventurous",
    "arcadian",
    "auspicious",
    "awesome",
    "blossoming",
    "brave",
    "charming",
    "chatty",
    "circular",
    "considerate",
    "cubic",
    "curious",
    "delighted",
    "didactic",
    "diligent",
    "effulgent",
    "erudite",
    "excellent",
    "exquisite",
    "fabulous",
    "fascinating",
    "friendly",
    "glowing",
    "gracious",
    "gregarious",
    "hopeful",
    "implacable",
    "inventive",
    "joyous",
    "judicious",
    "jumping",
    "kind",
    "likable",
    "loyal",
    "lucky",
    "marvellous",
    "mellifluous",
    "nautical",
    "oblong",
    "outstanding",
    "polished",
    "polite",
    "profound",
    "quadratic",
    "quiet",
    "rectangular",
    "remarkable",
    "rusty",
    "sensible",
    "sincere",
    "sparkling",
    "splendid",
    "stellar",
    "tenacious",
    "tremendous",
    "triangular",
    "undulating",
    "unflappable",
    "unique",
    "verdant",
    "vitreous",
    "wise",
    "zippy",
];

const NOUNS: &[&str] = &[
    "aardvark",
    "accordion",
    "apple",
    "apricot",
    "bee",
    "brachiosaur",
    "cactus",
    "capsicum",
    "clarinet",
    "cowbell",
    "crab",
    "cuckoo",
    "cymbal",
    "diplodocus",
    "donkey",
    "drum",
    "duck",
    "echidna",
    "elephant",
    "foxglove",
    "galaxy",
    "glockenspiel",
    "goose",
    "hill",
    "horse",
    "iguanodon",
    "jellyfish",
    "kangaroo",
    "lake",
    "lemon",
    "lemur",
    "magpie",
    "megalodon",
    "mountain",
    "mouse",
    "muskrat",
    "newt",
    "oboe",
    "ocelot",
    "orange",
    "panda",
    "peach",
    "pepper",
    "petunia",
    "pheasant",
    "piano",
    "pigeon",
    "platypus",
    "quasar",
    "rhinoceros",
    "river",
    "rustacean",
    "salamander",
    "sitar",
    "stegosaurus",
    "tambourine",
    "tiger",
    "tomato",
    "triceratops",
    "ukulele",
    "viola",
    "weasel",
    "xylophone",
    "yak",
    "zebra",
];

#[cfg(all(test, unix))]
#[path = "unit/sessions_tests.rs"]
mod tests;

/// Interrupted sessions that can safely be offered for resurrection.
pub fn recovery_candidates(
    paths: &RuntimePaths,
) -> anyhow::Result<Vec<yinz_runtime::session_recovery::Candidate>> {
    let mut candidates = Vec::new();
    for (name, age, status) in probe_sockets_with_status(paths, get_resurrectable_sessions(paths))
        .map_err(io::Error::from)
        .context("probe recovery candidates")?
    {
        if status != SessionProbe::Absent {
            continue;
        }
        let directory = paths.session_info_folder(&name);
        if let Some(run) = yinz_runtime::session_recovery::pending(&directory)?
            && resurrection_layout(paths, &name).is_ok_and(|layout| layout.is_some())
        {
            candidates.push(yinz_runtime::session_recovery::Candidate {
                name: name.to_string(),
                run,
                age,
            });
        }
    }
    candidates.sort_by(|a, b| a.age.cmp(&b.age).then_with(|| a.name.cmp(&b.name)));
    Ok(candidates)
}

pub fn dismiss_recovery(
    paths: &RuntimePaths,
    candidates: &[yinz_runtime::session_recovery::Candidate],
) -> anyhow::Result<()> {
    for candidate in candidates {
        let name = SessionName::new(candidate.name.clone());
        if name.as_str().is_empty()
            || name.as_str().contains('/')
            || name.as_str() == "."
            || name.as_str() == ".."
        {
            anyhow::bail!("invalid recovery session name");
        }
        yinz_runtime::session_recovery::acknowledge(
            &paths.session_info_folder(&name),
            &candidate.run,
        )?;
    }
    Ok(())
}
