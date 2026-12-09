//! Test-only executable for the #333 clipboard replacement tests
//! (`src/unit/native_terminal/clipboard_replacement.rs`). It is never part of the shipped
//! `yinz` binary.
//!
//! `source` plays a native window on a fixture desktop: it copies through a real clipboard
//! publisher (the `yinz` binary), prepares the publisher lease, writes #361's bound record
//! with it, releases the publisher and execs the pinned image for the test's attempt.
//! `--resume-client ...` runs the shared `resume::entry` with a fixture admit callback that
//! claims, consumes and activates the lease as a replacement window would.
//! `--native-clipboard-publisher-support` prints the shared publisher support report.
//!
//! Progress goes to stdout one line at a time. Commands are read from stdin one byte at a time
//! (unbuffered), so a command meant for the exec'd image is never consumed by the source.
//!
//! The fixture's desktop seams exist only on Linux, so other platforms build a stub that
//! refuses to run and keep `--all-targets` builds of the root package working.
#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("clipboard_lease_fixture runs only on Linux");
    std::process::exit(64);
}
