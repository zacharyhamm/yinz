pub mod cli;
/// The dockerized end-to-end suite. Behind a feature because it needs `ssh2`, which builds
/// libssh2 and OpenSSL - a heavy price for five `#[ignore]`d tests that only `cargo x ci e2e`
/// ever runs.
#[cfg(feature = "e2e")]
pub mod e2e;
/// Chunked portable media over real SSH forwarding, run by `cargo x remote-test`.
#[cfg(feature = "native-terminal")]
#[path = "../unit/native_media_ssh.rs"]
mod native_media_ssh;
/// Ctrl-C latency over a slow SSH link, run by `cargo x remote-test`.
#[cfg(feature = "native-terminal")]
#[path = "../unit/native_pacing_ssh.rs"]
mod native_pacing_ssh;
/// Native remote preparation and per-attachment forwards over real SSH, run by
/// `cargo x remote-test`.
#[cfg(feature = "native-terminal")]
#[path = "../unit/native_remote_prepare_ssh.rs"]
mod native_remote_prepare_ssh;
/// `yinz terminal --remote` end to end over real SSH and the fixture's alias, run by
/// `cargo x remote-test`.
#[cfg(feature = "native-terminal")]
#[path = "../unit/native_terminal_remote_ssh.rs"]
pub(crate) mod native_terminal_remote_ssh;
