//! Mutually pinned QUIC endpoints, the remote relay in front of a session's Unix socket and the local
//! helper that connects to it.
//!
//! Each side generates a one-time [`Identity`], learns the other's [`Fingerprint`] over a channel
//! it already trusts, and builds its endpoint with [`server`] or [`client`]. Each endpoint accepts
//! only a peer that presents the pinned certificate and proves it holds the private key. 0-RTT and
//! session resumption are off, and the number of concurrent streams is limited.
//!
//! # The relay
//!
//! On the remote host, [`bind`] finds a port and [`serve`] takes one client and gives each of its
//! streams a connection of its own to the session, through [`bridge`]. The hidden command
//! `yinz remote-relay`, which is meant to be run over SSH, starts it as a detached process, prints
//! its port and fingerprint, and holds it until the client keeps it. [`serve`] says when it ends and
//! what its client has to do. On SIGTERM, SIGINT and SIGHUP the relay closes the connection, so that
//! the helper learns of it and ends, and exits after at most about 11 s. SIGKILL allows no close.
//!
//! # The helper
//!
//! [`run_helper`] is the client's side, in the place of `ssh -L`: it connects to a relay and serves
//! a Unix socket that only its user can reach. The hidden command `yinz remote-tunnel` runs it as a
//! child process. `quic_tunnel` in `yinz-client` starts both commands for a native window.
//!
//! Each connection to the socket is one bidirectional stream of raw bytes. Ending one direction
//! finishes it on the other side, and a failure resets the stream. The client has to write first,
//! because QUIC does not announce a stream before it carries something. A client that closes with
//! output unread still delivers all of its input.
//!
//! While the relay cannot take input, for example during an outage, the helper holds up to 1 MiB for
//! each stream, besides what Quinn holds within the credit the relay has given. Then the client has
//! to wait. Connections beyond [`MAX_BIDIRECTIONAL_STREAMS`] wait in the socket's backlog.
//!
//! The command's contract with its parent:
//!
//! - The first line of stdin is [`Identity::to_secret_line`]. The parent generates the identity,
//!   because the relay needs its fingerprint before the helper starts. The tunnel ends when stdin
//!   does, and also on SIGTERM, SIGINT and SIGHUP. It then removes the socket, closes the
//!   connection, so that the relay learns of it, and exits with 0. Input that the relay has not
//!   received by then is lost.
//! - SIGKILL allows no cleanup. The relay then notices only at its idle timeout, so close stdin
//!   first and give the helper a moment. It needs up to 1 s.
//! - Stdout reports [`HelperStatus`] changes. The parent must read it. The first line is
//!   `ready`, `unreachable` if the relay did not answer, or `refused` if either side rejected the
//!   other's certificate. `ready` is followed by `contact-lost` after [`contact_lost_after`] without a datagram, and by
//!   `contact-restored`. If a long sleep could time out the relay first, the helper reports
//!   `checking-contact` until it confirms contact, reports a loss or exits.
//!   With `YINZ_TUNNEL_REPORT_TIME=1`, the helper appends Unix time and awake uptime in
//!   nanoseconds to `contact-restored` so a delayed read cannot hide a sleep.
//!   With `YINZ_TUNNEL_REPORT_STATS=1`, it also writes `stats ` followed by a JSON object with
//!   `rtt_us`, `min_rtt_us`, `sent_packets` and `lost_packets` while in contact.
//! - Any other end is a failure: exit code 1 and one error on stderr. That includes `unreachable` and
//!   `refused`. The parent may fall back to SSH after `unreachable`, but not after `refused`. Without
//!   any status line, the helper itself failed.
//!
//! The relay has 3 s to accept the helper, because the caller then falls back to SSH. On a link like
//! `Rtt500` below, 15% of the attempts to reach a working relay took longer: 89 of 600 (prototype).
//! On `Rtt150` none did, and the slowest took 1.9 s (prototype).
//!
//! A relay that closes the connection, as it does when it is stopped, ends the helper at once. One
//! that was killed by SIGKILL, crashed or ran out of memory cannot do that, and a close can be lost on
//! the way. That is noticed only after 10 minutes, by the idle timeout or, if the machine slept, by
//! the wall clock (see Sleep). A long sleep can lead directly to timeout without `contact-lost`.
//!
//! # Outages
//!
//! A connection survives 10 minutes without a path, including any time that a machine slept (see
//! Sleep), and resumes when the path returns, even if the client then has another address. With
//! 500 ms keep-alives, new bytes arrived in both directions within 2 s on lossless paths. That was
//! measured for round trips up to 300 ms and rates from 128 kbit/s to 2 MB/s (prototype, see
//! Limits). The committed tests cover 10 and 100 ms at 2 MB/s.
//!
//! Quinn alone does not do this. After an outage its congestion window is full of lost packets,
//! which blocks new data, keep-alive pings and, while data is queued, ACKs. Only loss probes may
//! still leave, and their interval doubles each time without a useful limit, so after five minutes
//! the next one can be minutes away. Rebinding the socket only queues another ping, which is blocked
//! too. With Quinn's own controller, the same idle timeout and the same keep-alive, connections with
//! data queued usually moved nothing for the 40 s that the prototype watched.
//!
//! Both endpoints therefore use these settings:
//!
//! - an idle timeout of 600 s
//! - a fixed idle ping interval chosen by the native window (5000 ms by default). A peer without
//!   interval support uses 500 ms and the other end matches it.
//! - a congestion controller that is Quinn's CUBIC, except that it lets one datagram out when ACKs
//!   have been missing for 500 ms
//! - no MTU discovery, so that datagrams still fit if the new path has a smaller MTU
//! - no segmentation offload, so that the controller releases one datagram and not a batch
//!
//! ## Measured recovery
//!
//! The following measurements used 500 ms keep-alives. For a comparison with 5000 ms see
//! docs/REMOTE_SESSIONS.md, `keep_alive_queued_recovery` and
//! `idle_connection_recovers_when_the_server_writes_first`.
//!
//! Times run from the return of the path to the first new byte, with data queued both ways. They
//! come from a UDP proxy on loopback on Linux x86_64. The test
//! `real_five_minute_cut_resumes_within_two_seconds` cut six connections for 300 s of real time:
//!
//! | Round trip | Client address | To the server | To the client |
//! |---|---|---|---|
//! | 10 ms | same | 0.20 s | 0.31 s |
//! | 10 ms | new port | 0.44 s | 0.45 s |
//! | 10 ms | new IP address | 0.38 s | 0.39 s |
//! | 100 ms | same | 0.17 s | 0.76 s |
//! | 100 ms | new port | 0.23 s | 0.28 s |
//! | 100 ms | new IP address | 0.23 s | 0.28 s |
//!
//! `lossy_profile_recovery_times` cut each of the two lossy profiles in docs/REMOTE_SESSIONS.md 300
//! times, on a paused clock, and took the slower direction of each cut:
//!
//! | Profile | Over 2 s | Median | Maximum |
//! |---|---|---|---|
//! | `Rtt150`: 150 ms, 1% loss each way, 512 kbit/s | 1.3% | 0.79 s | 2.7 s |
//! | `Rtt500`: 500 ms, 5% loss each way, 128 kbit/s | 23% | 1.9 s | 7.3 s |
//!
//! A byte first written when the path returned took longer than 2 s in 1.7% and 15% of those cuts,
//! and at most 2.7 s and 10.1 s.
//!
//! ## Limits
//!
//! Figures marked (prototype), here and above, come from investigations before this crate changed. No
//! committed test repeats them.
//!
//! - With random loss, some recoveries take longer than 2 s, as the table shows. A lost probe costs
//!   at least another 500 ms and a lost retransmission at least another round trip. The profiles
//!   are emulated, and longer recoveries than these are possible: 3000 cuts of `Rtt500` reached
//!   8.7 s (prototype).
//! - At round trips of 400 to 500 ms, a few recoveries miss 2 s even without random loss: up to
//!   2.4 s at 128 to 512 kbit/s, and 6.7 s at 2 MB/s (prototype).
//! - A 250 ms keep-alive was tried and rejected. It halved the slow `Rtt500` recoveries, but bytes
//!   first written when the path returned were late more often (prototype), and those are what a
//!   user who types after an outage waits for.
//! - Only the first bytes return this fast. The next 1 MiB took up to 9 s (prototype), mainly
//!   because an ACK that was delayed by the outage gives Quinn a very long round-trip sample.
//! - On links below 128 kbit/s the extra datagrams make queues longer. At 32 and 64 kbit/s the round
//!   trip under load doubled to more than 3 s, at the same throughput (prototype).
//! - Without segmentation offload and MTU discovery, one-way loopback throughput was 146 MB/s
//!   instead of 593 MB/s (prototype).
//! - At 500 ms an idle client sends 17 or 18 datagrams in 10 s, about 0.6 KB in all.
//! - The idle timeout also covers handshakes, so one that is never answered lasts 10 minutes unless
//!   the caller limits it. See [`client`] and [`server`].
//! - A client bound to one interface's address cannot follow the host to another network. Bind it to
//!   a wildcard address.
//! - The SSH fixture's test `quic_tunnel_ssh` (docs/REMOTE_SESSIONS.md) runs the relay and the helper
//!   as two processes in two network namespaces on Linux. The kernel drops every packet between them
//!   for about a minute, and the client comes back from another IP address. The fixture's
//!   `quic_window_` tests take a native window through such a cut and through one that outlasts the
//!   idle timeout. A physical network change, such as from Wi-Fi to a mobile network, has not been
//!   tested. On macOS only the tests listed under Platforms have run.
//!
//! # Sleep
//!
//! Quinn measures its idle timeout with [`std::time::Instant`], which stands still while a Linux or
//! macOS machine sleeps. The peer's keeps running. So after the client's machine has slept for 10
//! minutes, the relay has exited, silently, but the client's own timer would let the helper wait for up
//! to 10 more minutes.
//!
//! The helper therefore also ends, with the error `timed out`, when both of these hold:
//!
//! - no datagram has arrived for [`contact_lost_after`] during which the helper ran
//! - at least 600 s have passed on the wall clock since the relay was last heard
//!
//! The first keeps a step of the wall clock from ending a live tunnel. The second counts from a time
//! up to 750 ms before the last datagram arrived, because Quinn reports only how many have arrived.
//! After a shorter sleep the connection resumes as after any outage. If the relay's machine slept too,
//! its relay may still be there, and the cost is one reconnect.
//!
//! The tests move the wall clock. A real sleep has not been tested.
//!
//! # Crypto provider
//!
//! aws-lc-rs is the only rustls provider. rustls 0.23.48 deprecated its ring provider, which has
//! no post-quantum key exchange. `Cargo.lock` still lists ring because quinn-proto declares it for
//! targets Yinz does not support; an xtask test checks that no supported target builds it.
//!
//! # Build dependencies
//!
//! aws-lc-sys compiles its bundled C and assembly sources, so building this crate needs a C
//! compiler. Its build script uses the `cc` crate and falls back to CMake.
//! `AWS_LC_SYS_USE_SYSTEM = "0"` in `.cargo/config.toml` keeps it from linking a system copy.
//!
//! The crate added 26 packages to `Cargo.lock`. A Linux x86_64 build compiles 15 of them:
//! aws-lc-rs, aws-lc-sys, cmake, dunce, lru-slab, quinn, quinn-proto, quinn-udp, rand_pcg, rcgen,
//! rustls, rustls-pki-types, rustls-webpki, untrusted and yasna. The rest belong to optional
//! features or other targets. aws-lc-sys also needed pkg-config raised from 0.3.25 to 0.3.34,
//! which the existing curl-sys and openssl-sys build scripts share.
//!
//! # Binary size
//!
//! Before the binary linked this crate, the stripped release `yinz` was built on Linux x86_64
//! without it and with a temporary call to both constructors: 125,276,360 and 129,245,264 bytes, an
//! increase of 3,968,904 (3.2%). The relay and the helper add a little more, which has not been
//! measured.
//!
//! # Platforms
//!
//! Built and tested on Linux x86_64 and macOS aarch64. For Linux aarch64, only the dependency graph
//! has been resolved, which does not show that the crate builds there. Release CI builds the `yinz`
//! binary, and so this crate, for all three, but runs none of its tests on the aarch64 targets.
//!
//! On macOS 27.3 these passed on 2026-12-22, all on one machine and over loopback:
//! `cargo x test -- -p yinz-tunnel`, `cargo x test -- -p yinz --test remote_tunnel` and the tests of
//! the relay process, `remote_relay_process`, in `session_recreation`. docs/REMOTE_SESSIONS.md has the
//! details. The two `#[ignore]`d tests above were not run there, so the measured recovery times are
//! from Linux only. The outage tests that give the client a new IP address exist on Linux only.
//! [`bridge`] and the helper's tests describe where Unix sockets behave differently on macOS.
//!
//! Source updates (`cargo x source-build <target>` and "Update Yinz from local main") compile the
//! binary with cargo-zigbuild, so they now compile the C and assembly sources of aws-lc-sys with
//! Zig. That has not been tried, because no Zig toolchain was available. If it fails, source updates
//! do not work until it is fixed.

#![forbid(unsafe_code)]

mod bridge;
mod endpoint;
mod helper;
mod identity;
#[cfg(test)]
#[path = "unit/proxy.rs"]
mod proxy;
mod recovery;
mod relay;

pub use bridge::bridge;
pub use endpoint::{
    client, listen, server, server_on, Listener, MAX_BIDIRECTIONAL_STREAMS,
    MAX_UNIDIRECTIONAL_STREAMS, SERVER_NAME,
};
pub use helper::{contact_lost_after, relay_may_expire, run_helper, HelperStatus};
pub use identity::{Fingerprint, Identity};
pub use relay::{bind, serve, Exit, SESSION_UNAVAILABLE};
