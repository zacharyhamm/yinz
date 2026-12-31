//! `yinz remote-tunnel`: the local end of a QUIC tunnel as a child process, in the place of
//! `ssh -L`.
//!
//! The parent holds stdin open for as long as it wants the tunnel. Its first line is the identity
//! that the relay expects, which must not appear in the arguments or the environment. Stdout carries
//! one line for each status, and stderr the final error. A tunnel that ends because stdin does or
//! because of SIGTERM, SIGINT or SIGHUP is a success.
use std::{
    io::{BufRead, Read, Write},
    net::SocketAddr,
    path::Path,
};
use tokio::{
    signal::unix::{signal, SignalKind},
    sync::oneshot,
};
use yinz_process::ssh::{TunnelReport, TUNNEL_REPORT_STATS, TUNNEL_REPORT_TIME};
use yinz_runtime::errors::prelude::*;
use yinz_tunnel::{run_helper, Fingerprint, HelperStatus, Identity};
use yinz_types::tab_bar::QuicStats;
use zeroize::Zeroizing;

/// Several times what an identity takes.
const IDENTITY_LINE_LIMIT: u64 = 16 * 1024;

pub(crate) fn run(
    relay: SocketAddr,
    relay_fingerprint: &str,
    socket: &Path,
    keep_alive_ms: u16,
) -> Result<()> {
    let relay_fingerprint: Fingerprint = relay_fingerprint
        .parse()
        .context("invalid --relay-fingerprint")?;
    anyhow::ensure!(socket.is_absolute(), "--socket must be an absolute path");
    yinz_process::pty_host::protocol::check_socket_path_length(socket, 0)
        .context("invalid --socket")?;
    let directory = socket.parent().context("--socket has no directory")?;
    yinz_runtime::shared::ensure_secure_dir(directory)?;

    // One client's traffic needs no more than this thread.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the tunnel's runtime")?
        .block_on(serve(relay, relay_fingerprint, socket, keep_alive_ms))
}

/// Take SIGTERM, SIGINT and SIGHUP from here on. The future resolves at the first of them. Must be
/// called within a Tokio runtime.
pub(crate) fn termination() -> Result<impl Future<Output = ()>> {
    let handler = |kind| signal(kind).context("install a signal handler");
    let mut terminate = handler(SignalKind::terminate())?;
    let mut interrupt = handler(SignalKind::interrupt())?;
    let mut hangup = handler(SignalKind::hangup())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {},
            _ = interrupt.recv() => {},
            _ = hangup.recv() => {},
        }
    })
}

async fn serve(
    relay: SocketAddr,
    relay_fingerprint: Fingerprint,
    socket: &Path,
    keep_alive_ms: u16,
) -> Result<()> {
    let signalled = termination()?;
    tokio::pin!(signalled);

    let (identity, parent_gone) = read_stdin()?;
    let identity = tokio::select! {
        biased;
        () = &mut signalled => return Ok(()),
        identity = identity => identity.context("the stdin reader stopped")??,
    };
    let stop = async {
        tokio::select! {
            () = signalled => {},
            // The sender is dropped when stdin ends.
            _ = parent_gone => {},
        }
    };
    let timed = std::env::var_os(TUNNEL_REPORT_TIME).is_some_and(|value| value == "1");
    let stats = std::env::var_os(TUNNEL_REPORT_STATS).is_some_and(|value| value == "1");
    run_helper(
        relay,
        relay_fingerprint,
        identity,
        socket,
        keep_alive_ms,
        stop,
        |status, wall| report(status, wall, timed, stats).non_fatal(),
    )
    .await
}

/// Reads the identity, and then until stdin ends. This is a plain thread, because Tokio's stdin
/// blocks the runtime from shutting down while a read is waiting.
fn read_stdin() -> Result<(oneshot::Receiver<Result<Identity>>, oneshot::Receiver<()>)> {
    let (identity, identity_read) = oneshot::channel();
    let (open, ended) = oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("tunnel-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            // Nobody waits for it if a signal has ended the tunnel already.
            let _ = identity.send(read_identity(&mut stdin));
            // Later input has no meaning. An error means as much as the end does.
            let _ = std::io::copy(&mut stdin, &mut std::io::sink());
            drop(open);
        })
        .context("start the stdin reader")?;
    Ok((identity_read, ended))
}

/// Errors never repeat the line, because it holds a private key.
fn read_identity(input: &mut impl BufRead) -> Result<Identity> {
    let mut line = Zeroizing::new(String::new());
    input
        .take(IDENTITY_LINE_LIMIT)
        .read_line(&mut line)
        .context("read the tunnel identity from stdin")?;
    let line = line
        .strip_suffix('\n')
        .context("stdin did not start with a complete tunnel identity line")?;
    Identity::from_secret_line(line)
}

/// A parent that has closed the pipe or has gone is not an error here. Stdin decides about that.
fn report(
    status: HelperStatus,
    wall: std::time::SystemTime,
    timed: bool,
    stats: bool,
) -> Result<()> {
    let line = match status {
        HelperStatus::ContactRestored if timed => TunnelReport::restoration_line(wall),
        HelperStatus::Stats { .. } if !stats => return Ok(()),
        HelperStatus::Stats {
            rtt,
            min_rtt,
            sent_packets,
            lost_packets,
        } => {
            let sample = QuicStats {
                rtt_us: rtt.as_micros() as u64,
                min_rtt_us: min_rtt.as_micros() as u64,
                sent_packets,
                lost_packets,
            };
            let json =
                serde_json::to_string(&sample).context("encode the tunnel's QUIC statistics")?;
            format!("stats {json}")
        },
        _ => status.as_str().to_owned(),
    };
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
    Ok(())
}
