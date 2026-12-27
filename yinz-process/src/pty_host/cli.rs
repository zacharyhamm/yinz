//! `yinz pty-host list|kill` — the window into supervisors that outlived their
//! session.
//!
//! Not a nicety. A server that is `kill -9`'d (or OOM-killed) deliberately leaves
//! its supervisors running. Only two things reclaim them: these commands, and
//! `yinz kill-session <name>`, which sweeps the unattached supervisors labelled
//! with the session it kills (`terminate_orphans_of_session`). Without those the
//! only evidence a pane survived is a stray process in `ps`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use yinz_types::internal_ids::{SessionName, SupervisorId};
use yinz_types::units::UnixSeconds;

use super::remote::protocol::HolderCheck;
use yinz_runtime::errors::prelude::*;
use yinz_types::input::command::RunCommand;
use {yinz_types::data::RemotePaneHandoff, yinz_types::data::WarpedPane};

use super::client;
use super::protocol::{self, HostStatus};

/// A supervisor's socket, paired with whatever it had to say for itself.
struct Entry {
    path: PathBuf,
    status: HostStatus,
}

/// Collect every live supervisor, unlinking sockets whose owner is gone.
///
/// A stale socket is the normal residue of a `SIGKILL`'d supervisor, so garbage
/// collecting here rather than reporting it keeps the listing honest.
fn collect(sockets: &Path) -> Result<Vec<Entry>> {
    collect_from(&protocol::socket_dir(sockets))
}

/// The directory is a parameter so this is reachable from a test without
/// enumerating — and garbage collecting — the sockets of whatever sessions the
/// developer running the suite happens to have open.
fn collect_from(dir: &Path) -> Result<Vec<Entry>> {
    collect_from_checked(dir, false)
}

fn collect_from_checked(dir: &Path, strict: bool) -> Result<Vec<Entry>> {
    let read_dir = match std::fs::read_dir(dir) {
        Ok(read_dir) => read_dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(e).with_context(|| format!("failed to read {}", dir.display()));
        },
    };

    let mut entries = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("sock") {
            continue;
        }
        // Probe before querying, and only garbage collect on a refused connect.
        // That is the one error that proves nobody is listening; a timeout just
        // means the supervisor is busy, and unlinking then would put a live pane
        // permanently out of reach of this command.
        if client::socket_is_dead(&path) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        match client::query(&path) {
            Err(e) if strict => return Err(e),
            Ok(status) => entries.push(Entry { path, status }),
            Err(e) => {
                // Logged rather than printed: this also runs inside the server,
                // on behalf of a plugin, where a stray stderr write would land
                // in whatever pty the server happens to be holding.
                log::warn!("could not query {}: {e:#}", path.display());
            },
        }
    }
    entries.sort_by(|a, b| {
        a.status
            .session_name
            .cmp(&b.status.session_name)
            .then(a.status.terminal_id.cmp(&b.status.terminal_id))
    });
    Ok(entries)
}

/// Every live supervisor's status, for callers that want the data rather than
/// the table `list` prints.
/// Every supervisor under `sockets`, the local socket dir. The other commands here take the
/// same directory.
pub fn statuses(sockets: &Path) -> Result<Vec<HostStatus>> {
    Ok(collect(sockets)?
        .into_iter()
        .map(|entry| entry.status)
        .collect())
}

/// Current and former sessions of commands still running under `sockets`.
#[derive(Default)]
pub struct ProcessSessions {
    pub current: BTreeSet<SessionName>,
    pub previous: BTreeSet<SessionName>,
    pub adopted: BTreeSet<(SessionName, u32)>,
}

/// Fails when a supervisor does not answer, unlike [`statuses`]: the caller asks in order to
/// learn that nothing is left, and a missing answer does not show that.
pub fn sessions_with_processes(sockets: &Path) -> Result<ProcessSessions> {
    sessions_with_processes_in(&protocol::socket_dir(sockets))
}

pub(crate) fn sessions_with_processes_in(dir: &Path) -> Result<ProcessSessions> {
    let mut sessions = ProcessSessions::default();
    for entry in collect_from_checked(dir, true)? {
        let status = entry.status;
        // A broker's panes name no session: they belong to one on another machine.
        if let Some(name) = status.session_name
            && status.child_exit_status.is_none()
        {
            let previous = status
                .previous_sessions
                .context("unknown previous pane owners")?;
            if !previous.is_empty() {
                sessions.adopted.insert((name.clone(), status.terminal_id));
                sessions.previous.extend(previous);
            }
            sessions.current.insert(name);
        }
    }
    Ok(sessions)
}

pub fn list(sockets: &Path, as_json: bool) -> Result<()> {
    let entries = collect(sockets)?;

    if as_json {
        let statuses: Vec<&HostStatus> = entries.iter().map(|e| &e.status).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&statuses).context("failed to render JSON")?
        );
        return Ok(());
    }

    if entries.is_empty() {
        println!("No pane supervisors are running.");
        return Ok(());
    }

    let rows: Vec<[String; 6]> = entries
        .iter()
        .map(|entry| {
            let s = &entry.status;
            [
                s.host_id.to_string(),
                s.session_name
                    .clone()
                    .unwrap_or_else(|| "-".to_owned().into())
                    .to_string(),
                s.terminal_id.to_string(),
                s.child_pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "-".to_owned()),
                describe_state(s),
                s.command.clone(),
            ]
        })
        .collect();

    let headers = ["ID", "SESSION", "PANE", "PID", "STATE", "COMMAND"];
    let mut table = vec![headers.map(str::to_owned).to_vec()];
    table.extend(rows.into_iter().map(|row| row.to_vec()));
    print_table(&table);
    Ok(())
}

/// Print rows in aligned columns, the first row being the header.
///
/// Shared by the local and remote listings so the two read as one command with
/// two subjects rather than as two commands.
fn print_table(rows: &[Vec<String>]) {
    let columns = rows.first().map(|row| row.len()).unwrap_or(0);
    let mut widths = vec![0usize; columns];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                // Never pad the last column: it is free-form and padding it just
                // trails whitespace.
                if i + 1 == row.len() {
                    cell.clone()
                } else {
                    format!("{:width$}", cell, width = widths[i])
                }
            })
            .collect();
        println!("{}", line.join("  "));
    }
}

fn describe_state(status: &HostStatus) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| UnixSeconds::new(d.as_secs()))
        .unwrap_or_default();
    let age = humanize_age(status.started_at_unix, now);
    match (status.attached, status.child_exit_status) {
        (_, Some(code)) => match code {
            Some(code) => format!("exited({code}) {age}"),
            None => format!("exited {age}"),
        },
        (true, None) => format!("attached {age}"),
        (false, None) => {
            // The interesting case: a pane whose session is gone.
            let buffered = status.buffered_bytes;
            if buffered > 0 {
                format!("orphaned {age} (+{} buffered)", human_bytes(buffered))
            } else {
                format!("orphaned {age}")
            }
        },
    }
}

fn humanize_age(started_at_unix: UnixSeconds, now: UnixSeconds) -> String {
    let secs = now.get().saturating_sub(started_at_unix.get());
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

fn human_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{}K", bytes / 1024)
    } else {
        format!("{}M", bytes / (1024 * 1024))
    }
}

/// Resolve a host id, or any unique prefix of one, to the supervisor it names.
///
/// Shared by `kill` and `adopt` so the two agree on what counts as a match and
/// word the ambiguity the same way.
fn resolve(sockets: &Path, host_id: &str) -> Result<Entry> {
    let entries = collect(sockets)?;
    let mut matches: Vec<Entry> = entries
        .into_iter()
        .filter(|e| e.status.host_id.as_str().starts_with(host_id))
        .collect();

    match matches.len() {
        0 => Err(anyhow!("no pane supervisor matches '{host_id}'")),
        1 => Ok(matches.remove(0)),
        _ => {
            let ids: Vec<&str> = matches.iter().map(|e| e.status.host_id.as_str()).collect();
            Err(anyhow!(
                "'{host_id}' is ambiguous; it matches {}",
                ids.join(", ")
            ))
        },
    }
}

pub fn kill(sockets: &Path, host_id: &str) -> Result<()> {
    let entry = resolve(sockets, host_id)?;
    client::terminate_via_socket(&entry.path)
        .with_context(|| format!("failed to terminate {}", entry.status.host_id))?;
    println!(
        "Terminated {} ({}).",
        entry.status.host_id, entry.status.command
    );
    Ok(())
}

/// Where an `adopt` should send its `AdoptPane`, and the pane to put in it.
///
/// This runs as a plain CLI command with no session of its own, so it resolves
/// the supervisor here — failing fast and legibly if it is gone or already
/// spoken for — and leaves the actual adoption to the session, which is the only
/// thing that can give the pane a home.
pub fn adopt_request(
    sockets: &Path,
    host_id: &str,
    session: Option<String>,
) -> Result<(String, WarpedPane)> {
    let payload = adopt_payload(sockets, host_id)?;
    let session = match crate::pane_context::target(session.map(Into::into), sockets)?
        .0
        .map(|name| name.into_string())
    {
        Some(session) => session,
        None => {
            return Err(anyhow!(
                "not inside a yinz session; say which one to adopt into with --session"
            ));
        },
    };
    Ok((session, payload))
}

/// The pane a host id names, ready to be adopted.
///
/// Split out of `adopt_request` for callers that already know which session the
/// pane is going to — a session adopting into itself has no `--session` to
/// resolve and no environment to read it from.
pub fn adopt_payload(sockets: &Path, host_id: &str) -> Result<WarpedPane> {
    let entry = resolve(sockets, host_id)?;
    if entry.status.attached {
        return Err(anyhow!(
            "{} is already attached to session '{}'; there is nothing to recover",
            entry.status.host_id,
            entry
                .status
                .session_name
                .as_ref()
                .map(|name| name.as_str())
                .unwrap_or("<unknown>")
        ));
    }
    Ok(WarpedPane {
        terminal_state: None,
        metadata: Default::default(),
        terminal_state_warning: None,
        recovery_output: vec![],
        launch_settings: Default::default(),
        agent_tracking: None,
        agent_theme: None,
        bracketed_paste: false,
        agent_input: None,
        held: None,
        group: None,
        host_id: entry.status.host_id.clone(),
        control_socket: entry.path,
        // A survivor has no screen to bring with it — the server that held its
        // scrollback is what died. Caption it with the command instead, and let
        // the ring buffer supply whatever it wrote while orphaned. A caption and
        // not a name: nobody chose it, so it must not be lent to the tab.
        title: None,
        caption: Some(entry.status.command.clone()),
        contents: None,
        borderless: false,
        // A local supervisor, by construction: this walks sockets in this
        // machine's runtime directory. Remote survivors are found by asking the
        // broker holding them — see `remote_adopt_payload`.
        remote: None,
        // Adopting an orphan is not a warp: there is no session on the other side to have
        // read the pane's record off, and a supervisor keeps none - it clears
        // `originating_plugin` on attach, so even the spawn path cannot re-derive one. The
        // process comes back; what it was reported to be doing does not, and the agent has to
        // say so again on its next hook.
        agent: None,
    })
}

/// `yinz pty-host list --host <machine>` — what a broker over there is holding.
///
/// The broker may still be finding panes left by its predecessor. Keep partial
/// results visible to people without passing them off as a complete JSON array.
pub fn remote_list(sockets: &Path, host: &str, as_json: bool) -> Result<()> {
    let (entries, incomplete) = remote_hosts(sockets)
        .pane_listing(host)
        .with_context(|| format!("failed to ask {host} what panes it is holding"))?;
    if incomplete {
        let warning = incomplete_listing(host);
        if entries.is_empty() || as_json {
            return Err(warning);
        }
        eprintln!("Warning: {warning}");
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&entries).context("failed to render JSON")?
        );
        return Ok(());
    }

    if entries.is_empty() {
        println!("No panes are running on {host}.");
        return Ok(());
    }

    let mut rows: Vec<Vec<String>> = vec![vec![
        "TOKEN".to_owned(),
        "STATE".to_owned(),
        "COMMAND".to_owned(),
    ]];
    rows.extend(entries.iter().map(|entry| {
        vec![
            entry.pane_token.clone(),
            match entry.unattached_secs {
                // The one that matters: a pane in this state is running with
                // nobody watching it, and is what `adopt --host` is for.
                Some(secs) => format!("unattached {}", human_duration(secs)),
                None if entry.attached => "attached".to_owned(),
                None => "unattached".to_owned(),
            },
            entry.command.clone(),
        ]
    }));
    print_table(&rows);
    Ok(())
}

/// Roughly how long, in as few characters as say it.
fn human_duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h", s / 3600),
    }
}

/// A `RemoteHosts` of its own rather than a session's: this runs as a plain CLI
/// command, and the whole point is to work when the session that had the pane is
/// gone.
fn remote_hosts(sockets: &Path) -> std::sync::Arc<super::remote::ssh::RemoteHosts> {
    std::sync::Arc::new(super::remote::ssh::RemoteHosts::new(sockets.to_path_buf()))
}

pub(super) fn incomplete_listing(host: &str) -> anyhow::Error {
    anyhow!(
        "the pane list on {host} is incomplete. Try `yinz pty-host list --host {host}` again. \
         Older supervisors may be reachable only on {host}. In a Yinz session there, run \
         `yinz pty-host list`, then `yinz pty-host adopt ID` with the listed ID"
    )
}

/// `yinz pty-host adopt --host <machine> <token>` — recover a stranded remote
/// pane.
///
/// The remote twin of [`adopt_request`], and resolved here for the same reason:
/// a token that names nothing, or a pane that another session is still watching,
/// should fail before a session is involved.
pub fn remote_adopt_request(
    sockets: &Path,
    host: &str,
    pane_token: &str,
    session: Option<String>,
) -> Result<(String, WarpedPane)> {
    let payload = remote_adopt_payload(sockets, host, pane_token)?;
    let session = match crate::pane_context::target(session.map(Into::into), sockets)?
        .0
        .map(|name| name.into_string())
    {
        Some(session) => session,
        None => {
            return Err(anyhow!(
                "not inside a yinz session; say which one to adopt into with --session"
            ));
        },
    };
    Ok((session, payload))
}

/// The remote pane a token names, ready to be adopted.
pub fn remote_adopt_payload(sockets: &Path, host: &str, pane_token: &str) -> Result<WarpedPane> {
    let hosts = remote_hosts(sockets);
    let (entries, incomplete) = hosts
        .pane_listing(host)
        .with_context(|| format!("failed to ask {host} what panes it is holding"))?;
    let mut entry = entries
        .into_iter()
        .find(|entry| entry.pane_token == pane_token)
        .ok_or_else(|| {
            if incomplete {
                return incomplete_listing(host);
            }
            anyhow!(
                "{host} is not holding a pane called '{pane_token}'. \
                 `yinz pty-host list --host {host}` says what it does have"
            )
        })?;
    if entry.attached {
        eprintln!("{pane_token} is attached to a session. Asking whether that session is there.");
        let holder = hosts
            .check_holder(host, pane_token)
            .with_context(|| format!("failed to ask {host} about the session attached to it"))?;
        entry.attached = is_still_held(host, pane_token, holder)?;
    }
    warped_pane_from_entry(host, entry)
}

/// Whether a session is attached to a pane that is listed as attached.
///
/// A connection that died without a word is listed as well, which is the ordinary state of a pane
/// whose session went away together with its network.
fn is_still_held(host: &str, pane_token: &str, holder: HolderCheck) -> Result<bool> {
    match holder {
        HolderCheck::Free => Ok(false),
        HolderCheck::Attached => Ok(true),
        HolderCheck::CannotAsk => Err(anyhow!(
            "{pane_token} has a session attached to it on {host}, and the yinz on {host} or the \
             one that runs that session is too old to tell whether it is still there. If it is \
             gone, end the sshd process on {host} that still holds its connection, then try again"
        )),
    }
}

/// Turn what a broker said about a pane into a pane a session can adopt.
///
/// Split from the lookup so the decision has no broker in it: everything here
/// is a judgement about one entry, and the only way to reach it otherwise is to
/// have a machine on the far end of an ssh.
fn warped_pane_from_entry(
    host: &str,
    entry: super::remote::protocol::RemotePaneEntry,
) -> Result<WarpedPane> {
    let pane_token = entry.pane_token.clone();
    if entry.attached {
        return Err(anyhow!(
            "{pane_token} already has a session attached to it on {host}; there is nothing to \
             recover"
        ));
    }
    let argv = entry.argv.unwrap_or_else(|| {
        // shortcut: legacy display text loses argument boundaries; upgrade the broker for exact argv.
        entry.command.split(' ').map(str::to_owned).collect()
    });
    let mut argv = argv.into_iter();
    let command = argv.next().ok_or_else(|| {
        anyhow!("cannot recover pane '{pane_token}' on {host}: broker returned an empty argument vector")
    })?;
    Ok(WarpedPane {
        terminal_state: None,
        metadata: Default::default(),
        terminal_state_warning: None,
        recovery_output: vec![],
        launch_settings: Default::default(),
        agent_tracking: None,
        agent_theme: None,
        bracketed_paste: false,
        agent_input: None,
        held: None,
        group: None,
        // No local supervisor to name. See `WarpedPane::remote`.
        host_id: SupervisorId::default(),
        control_socket: PathBuf::new(),
        // A survivor brings no screen with it — the server that held its
        // scrollback is what died, or never took delivery. Caption it with the
        // command, and let the broker's buffer supply what it wrote meanwhile.
        title: None,
        caption: Some(entry.command.clone()),
        contents: None,
        borderless: false,
        remote: Some(RemotePaneHandoff {
            host: host.to_owned(),
            pane_token: entry.pane_token,
            // From the beginning of what the broker still has: this side has
            // taken delivery of nothing. `replay_from` clamps to the ring, and
            // reports whatever it could not keep as dropped.
            received: 0,
            cmd: RunCommand {
                command: PathBuf::from(command),
                args: argv.collect(),
                target: yinz_types::command::PaneTarget::Ssh {
                    host: host.to_owned(),
                },
                ..Default::default()
            },
        }),
        // Adopting an orphan is not a warp: there is no session on the other side to have
        // read the pane's record off, and a supervisor keeps none - it clears
        // `originating_plugin` on attach, so even the spawn path cannot re-derive one. The
        // process comes back; what it was reported to be doing does not, and the agent has to
        // say so again on its next hook.
        agent: None,
    })
}

pub fn kill_all(sockets: &Path) -> Result<()> {
    let entries = collect(sockets)?;
    if entries.is_empty() {
        println!("No pane supervisors are running.");
        return Ok(());
    }
    let mut killed = 0;
    for entry in &entries {
        match client::terminate_via_socket(&entry.path) {
            Ok(_) => killed += 1,
            Err(e) => {
                log::warn!("failed to terminate {}: {e:#}", entry.status.host_id);
                eprintln!("Could not terminate {}: {e:#}", entry.status.host_id);
            },
        }
    }
    println!("Terminated {killed} pane supervisor(s).");
    Ok(())
}

/// Relabel this server's supervisors and the old session's orphans as one batch.
/// The backend holds its ownership lock until it publishes the new session name.
pub fn relabel_session_in(
    dir: &Path,
    owned: &[PathBuf],
    old: &SessionName,
    new: &SessionName,
) -> Result<()> {
    let mut entries = collect_from_checked(dir, true)?;
    // Owned supervisors need not live in the discovery directory. Missing or
    // unqueryable owned sockets must fail preflight rather than skip a pane.
    for path in owned {
        if !entries.iter().any(|entry| &entry.path == path) {
            entries.push(Entry {
                path: path.clone(),
                status: client::query(path)?,
            });
        }
    }
    entries.retain(|entry| {
        owned.contains(&entry.path)
            || (!entry.status.attached && entry.status.session_name.as_ref() == Some(old))
    });
    for entry in &entries {
        if !entry.status.supports_relabel {
            bail!(
                "supervisor {} does not support session relabeling",
                entry.status.host_id
            );
        }
        if entry.status.session_name.as_ref() != Some(old) {
            bail!(
                "supervisor {} no longer belongs to {old}",
                entry.status.host_id
            );
        }
    }
    for (index, entry) in entries.iter().enumerate() {
        if let Err(error) =
            client::relabel_via_socket(&entry.path, old, new, !owned.contains(&entry.path))
        {
            let mut message = format!(
                "failed to relabel supervisor {}: {error:#}",
                entry.status.host_id
            );
            for changed in entries[..index].iter().rev() {
                if let Err(rollback) = client::relabel_via_socket(
                    &changed.path,
                    new,
                    old,
                    !owned.contains(&changed.path),
                ) {
                    message.push_str(&format!(
                        "; rollback failed for supervisor {}: {rollback:#}",
                        changed.status.host_id
                    ));
                }
            }
            bail!(message);
        }
    }
    Ok(())
}

/// Terminate every unattached supervisor that labels itself with `session`.
///
/// This is what `kill-session` reaches for after its own panes are closed: a
/// server that died without shutting down left its supervisors detached, and
/// killing the session by name is the user saying those panes are done too. The
/// `attached` check is the whole safety of it — a supervisor another live server
/// holds is never touched, whatever it is called.
pub fn terminate_orphans_of_session(sockets: &Path, session: &str) -> Result<Vec<HostStatus>> {
    terminate_orphans_of_session_in(&protocol::socket_dir(sockets), session)
}

pub fn terminate_orphans_of_session_with_progress(
    sockets: &Path,
    session: &str,
    progress: &mut dyn FnMut(),
) -> Result<Vec<HostStatus>> {
    terminate_orphans_of_session_in_with_progress(&protocol::socket_dir(sockets), session, progress)
}

/// Reclaim detached supervisors in an explicitly owned socket namespace.
/// Callers must keep the namespace alive until confirmation finishes.
pub fn terminate_orphans_of_session_in(dir: &Path, session: &str) -> Result<Vec<HostStatus>> {
    terminate_orphans_of_session_in_with_progress(dir, session, &mut || {})
}

fn terminate_orphans_of_session_in_with_progress(
    dir: &Path,
    session: &str,
    progress: &mut dyn FnMut(),
) -> Result<Vec<HostStatus>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to start orphan cleanup runtime")?;
    runtime.block_on(async {
        use futures_util::{stream, StreamExt};
        let timeout = std::time::Duration::from_secs(5);
        let mut terminated = Vec::new();
        let mut errors = Vec::new();
        let mut paths = Vec::new();
        progress();
        let discover = async {
            let mut dir = match tokio::fs::read_dir(dir).await {
                Ok(dir) => dir,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e).context("failed to discover supervisors"),
            };
            while let Some(entry) = dir
                .next_entry()
                .await
                .context("incomplete supervisor discovery")?
            {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("sock") {
                    paths.push(path);
                }
            }
            Ok::<(), anyhow::Error>(())
        };
        match tokio::time::timeout(timeout, discover).await {
            Ok(Ok(())) => {},
            Ok(Err(e)) => errors.push(format!("{e:#}")),
            Err(_) => errors.push(format!(
                "five-second supervisor discovery deadline exceeded for {}",
                dir.display()
            )),
        }
        progress();
        let mut pending = stream::iter(paths.into_iter().map(|path| async move {
            // Queued supervisors get their full query-and-termination budget when polled.
            tokio::time::timeout(timeout, sweep_socket(&path, session))
                .await
                .context("five-second supervisor deadline exceeded")
                .and_then(|result| result)
                .with_context(|| format!("unresolved supervisor {}", path.display()))
        }))
        .buffer_unordered(32);
        while let Some(result) = pending.next().await {
            match result {
                Ok(Some(status)) => terminated.push(status),
                Ok(None) => {},
                Err(e) => errors.push(format!("{e:#}")),
            }
            progress();
        }
        if !errors.is_empty() {
            bail!("incomplete orphan cleanup: {}", errors.join("; "));
        }
        Ok(terminated)
    })
}

/// Connect to a supervisor's socket for the orphan sweep, or `None` when the
/// socket is stale.
///
/// The sweep walks a directory every session shares, and a stale socket there is
/// the normal residue of a `SIGKILL`'d supervisor, which never got to unlink it.
/// That is not a supervisor the sweep failed to clean up; it is one nobody has to,
/// so the file is collected exactly as `collect_from_checked` collects it.
///
/// A refused connect is only taken as proof of death once `socket_is_dead` agrees:
/// the BSDs also refuse a connect when a live listener's backlog is full, and
/// `ipc_connect` underneath it retries that for `IPC_CONNECT_TIMEOUT` before
/// believing it. Anything else (a busy supervisor, a timeout) is never grounds to
/// unlink, since that would put a live pane permanently out of reach.
async fn connect_for_sweep(path: &Path) -> Result<Option<tokio::net::UnixStream>> {
    match tokio::net::UnixStream::connect(path).await {
        Ok(stream) => return Ok(Some(stream)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) => {},
        Err(e) => return Err(e).context("failed to connect"),
    }
    let probe = path.to_owned();
    let dead = tokio::task::spawn_blocking(move || client::socket_is_dead(&probe))
        .await
        .context("supervisor liveness probe did not finish")?;
    if !dead {
        // A full backlog that drained while the probe retried it.
        return tokio::net::UnixStream::connect(path)
            .await
            .map(Some)
            .context("failed to connect");
    }
    // Already gone is fine: the supervisor's own cleanup, or a concurrent sweep,
    // got there first. Failing to unlink a dead socket leaves only a dead file.
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err::<(), _>(e)
            .with_context(|| {
                format!(
                    "failed to unlink stale supervisor socket {}",
                    path.display()
                )
            })
            .non_fatal(),
        _ => {},
    }
    Ok(None)
}

/// Whether a request failed because the supervisor hung up on it, rather than
/// because it answered something the sweep cannot accept.
fn supervisor_hung_up(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
            )
        })
    })
}

async fn supervisor_request(
    path: &Path,
    request: &protocol::ServerToHostMsg,
) -> Result<protocol::HostToServerMsg> {
    let mut stream = tokio::net::UnixStream::connect(path)
        .await
        .context("failed to connect")?;
    supervisor_exchange(&mut stream, request).await
}

async fn supervisor_exchange(
    stream: &mut tokio::net::UnixStream,
    request: &protocol::ServerToHostMsg,
) -> Result<protocol::HostToServerMsg> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut request_bytes = Vec::new();
    protocol::write_msg(&mut request_bytes, request)?;
    stream
        .write_all(&request_bytes)
        .await
        .context("failed to send supervisor request")?;
    let len = stream
        .read_u32_le()
        .await
        .context("supervisor did not confirm operation (EOF or unsupported protocol)")?;
    if len > protocol::MAX_FRAME_LEN {
        bail!("oversized supervisor reply");
    }
    let mut body = vec![0; len as usize];
    stream
        .read_exact(&mut body)
        .await
        .context("incomplete supervisor reply")?;
    serde_json::from_slice(&body).context("unsupported supervisor reply")
}

async fn sweep_socket(path: &Path, session: &str) -> Result<Option<HostStatus>> {
    use protocol::{HostToServerMsg, ServerToHostMsg};
    let Some(mut stream) = connect_for_sweep(path).await? else {
        return Ok(None);
    };
    // Until it answers, a supervisor's session is unknown, and the directory is
    // shared with every other session's. One that hangs up on the query is either
    // another session's, busy in its own termination, or one shutting down; none
    // is a pane this sweep failed to terminate. Once a supervisor has claimed this
    // session, every failure below counts against the cleanup.
    let status = match supervisor_exchange(&mut stream, &ServerToHostMsg::Query).await {
        Ok(HostToServerMsg::Status(status)) => status,
        Ok(_) => bail!("supervisor did not answer discovery query"),
        Err(e) if supervisor_hung_up(&e) => {
            log::warn!(
                "supervisor {} hung up on the discovery query; not sweeping it: {e:#}",
                path.display()
            );
            return Ok(None);
        },
        Err(e) => return Err(e),
    };
    drop(stream);
    if status.attached || status.session_name.as_ref().map(SessionName::as_str) != Some(session) {
        return Ok(None);
    }
    match supervisor_request(
        path,
        &ServerToHostMsg::TerminateDetached {
            expected_session: session.to_owned().into(),
        },
    )
    .await?
    {
        HostToServerMsg::TerminationComplete {
            error: Some(error), ..
        } => bail!(error),
        HostToServerMsg::TerminationComplete {
            terminated,
            error: None,
        } => Ok(terminated.then_some(status)),
        _ => bail!("supervisor cannot confirm conditional termination; cleanup incomplete"),
    }
}

#[cfg(test)]
#[path = "../unit/pty_host_cli_tests.rs"]
mod pty_host_cli_tests;
