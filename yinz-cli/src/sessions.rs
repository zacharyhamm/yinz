//! Session listings and command diagnostics.
use humantime::format_duration;
use std::{collections::HashMap, io, process, time::Duration};
use suggest::Suggest;
use yinz_ipc::probe::SessionProbe;
use yinz_runtime::RuntimePaths;
use yinz_session::sessions::*;
use yinz_types::internal_ids::SessionName;
/// What to tell a user who named a session whose server is not answering.
pub fn unresponsive_session_message(name: &str) -> String {
    format!(
        "Session {name:?} exists but its server is not responding. It may be wedged; \
         use `yinz kill-session {name}` or `yinz delete-session --force {name}` \
         before reusing the name."
    )
}
/// What to tell a user whose process may not connect to a session's socket at all.
pub fn denied_session_message(name: &str) -> String {
    format!(
        "Session {name:?} exists, but this process is not permitted to connect to it. {}",
        SANDBOX_REMEDY
    )
}
/// Why a sandboxed caller cannot connect, and what lets it.
const SANDBOX_REMEDY: &str = "A sandbox, such as Codex's workspace-write, is probably blocking \
     Unix socket connections, or the socket belongs to another user. Spawn Codex with `yinz agent spawn --kind codex --allow-yinz`, or \
     give it full access.";
/// Whether this process was refused a connection to any session socket.
pub fn sessions_denied(paths: &RuntimePaths) -> bool {
    get_sessions_with_status(paths).is_ok_and(|sessions| {
        sessions
            .iter()
            .any(|(_, _, status)| *status == SessionProbe::Denied)
    })
}
/// What to tell a user when no session answered: that there is none, or that a sandbox
/// kept this process from reaching the ones there are.
pub fn no_active_session_message(paths: &RuntimePaths) -> String {
    if sessions_denied(paths) {
        format!(
            "Cannot connect to the Yinz sessions in {}: the connection was not permitted. {}",
            paths.socket_dir().display(),
            SANDBOX_REMEDY
        )
    } else {
        "There is no active session!".to_owned()
    }
}
/// Orders a listing by age: oldest first, or newest first with `reverse`.
pub fn sort_sessions(sessions: &mut [(SessionName, Duration, SessionListing)], reverse: bool) {
    sessions.sort_by(|a, b| {
        if reverse {
            // sort by `Duration` ascending (newest would be first)
            a.1.cmp(&b.1)
        } else {
            b.1.cmp(&a.1)
        }
    });
}
/// One line of `list-sessions` output, shared with the session picker.
/// `formatted` selects the coloured form.
pub fn format_session_line(
    session_name: &str,
    age: Duration,
    kind: SessionListing,
    current: bool,
    formatted: bool,
) -> String {
    let kind = if current {
        SessionListing::Running
    } else {
        kind
    };
    format_listed_session_line(
        session_name,
        age,
        kind,
        current,
        formatted,
        Some(session_name),
    )
}

pub(crate) fn kill_session_command(name: &str) -> String {
    let separator = if name.starts_with('-') { "-- " } else { "" };
    let argument = if name.contains(['\r', '\n', '\t']) {
        // The picker must keep the command on one line without changing its shell argument.
        let escaped = name
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\r', "\\r")
            .replace('\n', "\\n")
            .replace('\t', "\\t");
        format!("$'{escaped}'")
    } else {
        yinz_runtime::session_checkpoint::shell_argument(name)
    };
    format!("yinz kill-session {separator}{argument}")
}

pub(crate) fn format_listed_session_line(
    session_name: &str,
    age: Duration,
    kind: SessionListing,
    current: bool,
    formatted: bool,
    local_name: Option<&str>,
) -> String {
    let mut suffix = match kind {
        SessionListing::Exited => "(EXITED - attach to resurrect)".to_string(),
        SessionListing::Unresponsive if current => {
            "(UNRESPONSIVE - see `yinz kill-session --help`)".to_string()
        },
        SessionListing::Unresponsive => match local_name {
            Some(name) => format!("(UNRESPONSIVE - run `{}`)", kill_session_command(name)),
            None => "(UNRESPONSIVE)".to_owned(),
        },
        SessionListing::Denied => DENIED_LISTING.to_string(),
        SessionListing::Running => String::new(),
    };
    if formatted && kind != SessionListing::Running {
        let status = match kind {
            SessionListing::Exited => "EXITED",
            SessionListing::Unresponsive => "UNRESPONSIVE",
            SessionListing::Denied => "UNREACHABLE",
            SessionListing::Running => "",
        };
        suffix = suffix.replacen(status, &format!("\u{1b}[31;1m{status}\u{1b}[m"), 1);
    }
    if current {
        if !suffix.is_empty() {
            suffix.push(' ');
        }
        suffix.push_str("(current)");
    }
    if formatted {
        format!(
            "\u{1b}[32;1m{session_name}\u{1b}[m [Created \u{1b}[35;1m{}\u{1b}[m ago] {suffix}",
            format_duration(age)
        )
    } else {
        format!(
            "{session_name} [Created {} ago] {suffix}",
            format_duration(age)
        )
    }
}
pub fn print_sessions(
    mut sessions: Vec<(SessionName, Duration, SessionListing)>,
    no_formatting: bool,
    short: bool,
    reverse: bool,
    current: Option<&SessionName>,
) {
    sort_sessions(&mut sessions, reverse);
    for (name, age, kind) in sessions {
        if short {
            println!("{name}");
        } else {
            println!(
                "{}",
                format_session_line(
                    name.as_str(),
                    age,
                    kind,
                    current == Some(&name),
                    !no_formatting
                )
            );
        }
    }
}

fn listing_lines<'a>(
    sessions: &'a [(SessionName, Duration, SessionListing)],
    no_formatting: bool,
    short: bool,
    current: Option<&'a SessionName>,
) -> impl Iterator<Item = String> + 'a {
    sessions.iter().map(move |(session_name, timestamp, kind)| {
        if short {
            return session_name.to_string();
        }
        format_listed_session_line(
            session_name.as_str(),
            *timestamp,
            *kind,
            current == Some(session_name),
            !no_formatting,
            Some(session_name.as_str()),
        )
    })
}
pub fn print_sessions_with_index(sessions: Vec<SessionName>, current: Option<&SessionName>) {
    for (i, session) in sessions.iter().enumerate() {
        println!(
            "{}",
            indexed_session_line(i, session.as_str(), current == Some(session))
        );
    }
}

fn indexed_session_line(index: usize, name: &str, current: bool) -> String {
    const CURRENT_SUFFIX: &str = " (current)";
    let suffix = if current { CURRENT_SUFFIX } else { "" };
    if name.trim() != name
        || name.ends_with(CURRENT_SUFFIX)
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\' | '\u{2028}' | '\u{2029}'))
    {
        format!("{index}: {name:?}{suffix}")
    } else {
        format!("{index}: {name}{suffix}")
    }
}
pub fn get_active_session(paths: &RuntimePaths) -> ActiveSession {
    find_active_session(paths).unwrap_or_else(|e| {
        eprintln!("Error occurred: {:?}", e);
        process::exit(1);
    })
}
/// The session a command without a session name can use, from one sweep of the sockets.
pub fn find_active_session(paths: &RuntimePaths) -> Result<ActiveSession, io::ErrorKind> {
    get_sessions_with_status(paths).map(select_active_session)
}
/// A session that did not answer never competes with one that did. When none answered, those
/// that are too busy still exist, so they are not reported as missing.
pub fn select_active_session(
    sessions: Vec<(SessionName, Duration, SessionProbe)>,
) -> ActiveSession {
    let mut alive = Vec::new();
    let mut busy = Vec::new();
    for (name, _, status) in sessions {
        match status {
            SessionProbe::Alive => alive.push(name),
            SessionProbe::Unresponsive => busy.push(name),
            SessionProbe::Absent | SessionProbe::Denied => {},
        }
    }
    match (alive.len(), busy.len()) {
        (0, 0) => ActiveSession::None,
        (1, _) => ActiveSession::One(alive.remove(0)),
        (0, 1) => ActiveSession::Busy(busy.remove(0)),
        _ => ActiveSession::Many,
    }
}
/// What to tell a person whose `kill-session` could not reach the server.
pub fn undeliverable_kill_message(name: &str) -> String {
    format!(
        "Could not reach the server for session {name:?} to ask it to shut down: \
         it is not accepting connections.\n\n{}",
        kill_from_outside_remedy(name)
    )
}
/// What to tell a person whose `kill-session` reached the server and changed
/// nothing: the request was accepted and then never acted on.
pub fn unacted_kill_message(name: &str) -> String {
    format!(
        "Session {name:?} took the request to shut down but has not acted on it: \
         its server accepts connections, but its main loop is not turning.\n\n{}",
        kill_from_outside_remedy(name)
    )
}
/// The one thing left to do about a server that cannot be told to stop.
fn kill_from_outside_remedy(name: &str) -> String {
    format!(
        "It has to be stopped from outside. Find it with:\n  \
         pgrep -af 'yinz --server .*{name}'\n\
         and kill that process id, then `yinz delete-session --force {name}` \
         to clear the name."
    )
}
/// Every session `list-sessions` would show: the live sockets, plus the
/// resurrectable sessions when `exited` is set.
pub fn collect_sessions(
    paths: &RuntimePaths,
    exited: bool,
) -> Result<Vec<(SessionName, Duration, SessionListing)>, io::ErrorKind> {
    let live = get_sessions_with_status(paths)?;
    let resurrectable = if exited {
        get_resurrectable_sessions(paths)
    } else {
        Vec::new()
    };
    Ok(merge_listings(live, resurrectable))
}
/// Merges probed sockets with resurrectable sessions into one listing.
pub fn merge_listings(
    live: Vec<(SessionName, Duration, SessionProbe)>,
    resurrectable: Vec<(SessionName, Duration)>,
) -> Vec<(SessionName, Duration, SessionListing)> {
    let mut all_sessions: HashMap<SessionName, (Duration, SessionListing)> = resurrectable
        .into_iter()
        .map(|(name, timestamp)| (name, (timestamp, SessionListing::Exited)))
        .collect();
    // A session with a socket overrides a resurrectable one of the same
    // name either way: it is the live thing, answering or not.
    for (session_name, duration, status) in live {
        let listing = match status {
            SessionProbe::Alive => SessionListing::Running,
            SessionProbe::Unresponsive => SessionListing::Unresponsive,
            SessionProbe::Denied => SessionListing::Denied,
            // No server was behind the socket when it was probed.
            SessionProbe::Absent => continue,
        };
        all_sessions.insert(session_name, (duration, listing));
    }
    all_sessions
        .into_iter()
        .map(|(name, (timestamp, listing))| (name, timestamp, listing))
        .collect()
}

fn order_listings_by_index(
    live: Vec<(SessionName, Duration, SessionProbe)>,
    resurrectable: Vec<(SessionName, Duration)>,
    reverse: bool,
) -> Vec<(SessionName, Duration, SessionListing)> {
    let ranks: HashMap<_, _> = live
        .iter()
        .filter(|(_, _, status)| *status == SessionProbe::Alive)
        .enumerate()
        .map(|(rank, (name, _, _))| (name.clone(), rank))
        .collect();
    let mut listings = merge_listings(live, resurrectable);
    listings.sort_by(|(a, a_age, _), (b, b_age, _)| {
        let a_rank = ranks.get(a).copied().unwrap_or(usize::MAX);
        let b_rank = ranks.get(b).copied().unwrap_or(usize::MAX);
        a_rank
            .cmp(&b_rank)
            .then_with(|| b_age.cmp(a_age))
            .then_with(|| a.as_str().cmp(b.as_str()))
    });
    if reverse {
        listings.reverse();
    }
    listings
}

pub fn list_sessions(
    paths: &RuntimePaths,
    no_formatting: bool,
    short: bool,
    reverse: bool,
    exited: bool,
    current: Option<&SessionName>,
) {
    let exit_code = match get_sessions_with_status_in_index_order(paths) {
        Ok(live) => {
            let resurrectable = if exited {
                get_resurrectable_sessions(paths)
            } else {
                Vec::new()
            };
            let all_sessions = order_listings_by_index(live, resurrectable, reverse);
            if all_sessions.is_empty() {
                eprintln!("No active yinz sessions found.");
                1
            } else {
                for line in listing_lines(&all_sessions, no_formatting, short, current) {
                    println!("{line}");
                }
                0
            }
        },
        Err(e) => {
            eprintln!("Error occurred: {:?}", e);
            1
        },
    };
    process::exit(exit_code);
}
pub fn assert_session(paths: &RuntimePaths, name: &str) {
    match session_status(paths, &SessionName::new(name)) {
        Ok(SessionProbe::Alive) => return,
        // Attaching would connect and then wait forever for a reply that is
        // not coming; say so instead.
        Ok(SessionProbe::Unresponsive) => eprintln!("{}", unresponsive_session_message(name)),
        Ok(SessionProbe::Denied) => eprintln!("{}", denied_session_message(name)),
        Ok(SessionProbe::Absent) => {
            println!("No session named {:?} found.", name);
            if let Some(sugg) = get_sessions(paths)
                .unwrap()
                .iter()
                .map(|s| s.0.clone())
                .collect::<Vec<_>>()
                .suggest(name)
            {
                println!("  help: Did you mean `{}`?", sugg);
            }
        },
        Err(e) => {
            eprintln!("Error occurred: {:?}", e);
        },
    };
    process::exit(1);
}
pub fn assert_dead_session(paths: &RuntimePaths, name: &str, force: bool) {
    // An unresponsive server is still a running one: deleting under it needs
    // `--force` just like deleting under a healthy one.
    match session_status(paths, &SessionName::new(name))
        .map(|status| status != SessionProbe::Absent)
    {
        Ok(exists) => {
            if exists && !force {
                println!(
                    "A session by the name {:?} exists and is active, use --force to delete it.",
                    name
                )
            } else if exists && force {
                println!("A session by the name {:?} exists and is active, but will be force killed and deleted.", name);
                return;
            } else {
                return;
            }
        },
        Err(e) => {
            eprintln!("Error occurred: {:?}", e);
        },
    };
    process::exit(1);
}
pub fn assert_session_ne(paths: &RuntimePaths, name: &str) {
    if let Err(e) = validate_session_name(name) {
        eprintln!("{}", e);
        process::exit(1);
    }

    match session_status(paths, &SessionName::new(name)) {
        Ok(SessionProbe::Absent) => {
            let resurrectable_sessions = get_resurrectable_session_names(paths);
            if resurrectable_sessions.iter().find(|s| s.as_str() == name).is_some() {
                println!("Session with name {:?} already exists, but is dead. Use the attach command to resurrect it or, the delete-session command to kill it or specify a different name.", name);
            } else {
                return
            }
        }
        // Creating here would spawn a second server on the same socket path,
        // which unlinks the live server's socket out from under it.
        Ok(SessionProbe::Unresponsive) => eprintln!("{}", unresponsive_session_message(name)),
        Ok(SessionProbe::Denied) => eprintln!("{}", denied_session_message(name)),
        Ok(SessionProbe::Alive) => println!("Session with name {:?} already exists. Use attach command to connect to it or specify a different name.", name),
        Err(e) => eprintln!("Error occurred: {:?}", e),
    };
    process::exit(1);
}
pub fn session_listing_error_message(paths: &RuntimePaths, kind: io::ErrorKind) -> String {
    format!(
        "Failed to list existing Yinz sessions in the socket directory:\n  {}\n\n\
         Reason: {}\n\n\
         This usually means the directory (or one of its parents) is not readable \
         by the current user - for example if $YINZ_SOCKET_DIR or $XDG_RUNTIME_DIR \
         points to a directory you do not own.\n\
         To fix this, set a readable and writable socket directory, eg.:\n  \
         YINZ_SOCKET_DIR=/tmp/yinz-$USER yinz",
        paths.socket_dir().display(),
        io::Error::from(kind)
    )
}
/// How a session should be described in a listing.
///
/// Three states rather than the running/exited pair this used to be, because
/// `Unresponsive` is the one a person can do nothing about until they are told
/// it exists: a wedged server holds its name and its socket but answers
/// nothing, and listing it as absent is what let one of them sit for days
/// hanging every other yinz command on the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SessionListing {
    /// A server that answered.
    Running,
    /// No server, but a layout on disk to resurrect from.
    Exited,
    /// A server that holds the socket but does not answer.
    Unresponsive,
    /// A socket this process is not permitted to connect to, as inside a sandbox.
    Denied,
}
const DENIED_LISTING: &str =
    "(UNREACHABLE - connecting is not permitted; a sandbox may block Unix sockets)";
pub fn delete_session(paths: &RuntimePaths, name: &str, force: bool) {
    if let Err(e) = yinz_session::sessions::delete_session(paths, &SessionName::new(name), force) {
        if e.kind() == std::io::ErrorKind::NotFound {
            eprintln!("Session: {:?} not found.", name);
            process::exit(2);
        } else {
            eprintln!("Failed to remove session {:?}: {}", name, e);
            process::exit(1);
        }
    } else {
        println!("Session: {:?} successfully deleted.", name);
    }
}
pub fn generate_unique_session_name(paths: &RuntimePaths) -> Option<SessionName> {
    match yinz_session::sessions::generate_unique_session_name(paths) {
        Ok(name) => name,
        Err(kind) => {
            eprintln!("{}", session_listing_error_message(paths, kind));
            None
        },
    }
}
pub enum ActiveSession {
    None,
    One(SessionName),
    /// The only session missed its probe. It is running, but may need time to answer.
    Busy(SessionName),
    Many,
}

#[cfg(test)]
#[path = "unit/sessions_tests.rs"]
mod tests;
