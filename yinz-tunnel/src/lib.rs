//! Mutually pinned QUIC endpoints for the local relay and the remote helper.
//!
//! Each side generates a one-time [`Identity`], learns the other's [`Fingerprint`] over a channel
//! it already trusts, and builds its endpoint with [`server`] or [`client`]. Each endpoint accepts
//! only a peer that presents the pinned certificate and proves it holds the private key. 0-RTT and
//! session resumption are off, and the number of concurrent streams is limited.
//!
//! Nothing in Yinz links this crate yet.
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
//! `cargo x test -- -p yinz-tunnel` on a Mac.

mod endpoint;
mod identity;

pub use endpoint::{
    client, server, MAX_BIDIRECTIONAL_STREAMS, MAX_UNIDIRECTIONAL_STREAMS, SERVER_NAME,
};
pub use identity::{Fingerprint, Identity};
