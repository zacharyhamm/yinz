//! Mutually pinned QUIC endpoints for the local relay and the remote helper.
//!
//! Each side generates a one-time [`Identity`], learns the other's [`Fingerprint`] over a channel
//! it already trusts, and builds its endpoint with [`server`] or [`client`]. Each endpoint accepts
//! only a peer that presents the pinned certificate and proves it holds the private key. 0-RTT and
//! session resumption are off, and the number of concurrent streams is limited.
//!
//! Nothing in Yinz links this crate yet.
//!
//! # Outages
//!
//! A connection survives 10 minutes without a path, and resumes when the path returns, even if the
//! client then has another address. On a path without sustained random loss, new bytes arrive in
//! both directions within 2 s. That was measured for round trips up to 300 ms and rates from
//! 128 kbit/s to 2 MB/s (prototype, see Limits). The committed tests cover 10 and 100 ms at 2 MB/s.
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
//! - a keep-alive ping after 500 ms of silence
//! - a congestion controller that is Quinn's CUBIC, except that it lets one datagram out when ACKs
//!   have been missing for 500 ms
//! - no MTU discovery, so that datagrams still fit if the new path has a smaller MTU
//! - no segmentation offload, so that the controller releases one datagram and not a batch
//!
//! ## Measured recovery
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
//! Figures marked (prototype) come from the investigation before this crate changed. No committed
//! test repeats them.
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
//! - An idle client sends 17 or 18 datagrams in 10 s, about 0.6 KB in all.
//! - The idle timeout also covers handshakes, so one that is never answered lasts 10 minutes unless
//!   the caller limits it. See [`client`] and [`server`].
//! - A client bound to one interface's address cannot follow the host to another network. Bind it to
//!   a wildcard address.
//! - No real network change has been tested, and nothing here has run on macOS.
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
//! The shipped binary does not change until something links this crate. To measure the effect, the
//! stripped release `yinz` was built on Linux x86_64 without the crate and with a temporary call
//! to both constructors: 125,276,360 and 129,245,264 bytes, an increase of 3,968,904 (3.2%). Code
//! that also connects and uses streams will add a little more.
//!
//! # Platforms
//!
//! Built and tested on Linux x86_64 only. For Linux aarch64 and macOS aarch64, only the dependency
//! graph has been resolved, which does not show that the crate builds there. Release CI builds the
//! `yinz` binary, so it does not cover this crate either. Before relying on macOS, run
//! `cargo x test -- -p yinz-tunnel` on a Mac. The outage tests that give the client a new IP address
//! run on Linux only.

mod endpoint;
mod identity;
mod recovery;

pub use endpoint::{
    client, server, MAX_BIDIRECTIONAL_STREAMS, MAX_UNIDIRECTIONAL_STREAMS, SERVER_NAME,
};
pub use identity::{Fingerprint, Identity};
