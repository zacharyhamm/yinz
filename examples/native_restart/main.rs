//! Test-only shim installation for the real-process native restart acceptance tests (#428):
//! `src/unit/native_restart.rs` and `src/unit/native_terminal/restart_desktop.rs`. It is never
//! part of the shipped `yinz` binary.
//!
//! The tests stage this executable as a native window's own installation and as that
//! installation's prepared release, so the coordinator's Publish replaces the installation with
//! a new inode of the shim. The window pins that inode as its forward image and really execs
//! it, so the successor's running image is the pinned one.
//!
//! - `source --session S [--fail-execs N]` runs the production source window: surface-free
//!   (`headless`) or a real winit window (`desktop`), chosen by `YINZ_TEST_NATIVE_RESTART_SURFACE`.
//!   Its first N execs fail with the retryable `exec-failed`; later ones exec for real. With
//!   `--remote HOST [--transport ssh|quic]` it is a remote window, whose tunnel's helper is the
//!   real `yinz`. A successor takes both from the record.
//! - `--resume-client ...` runs the production `resume::entry` (argument parsing, `open_input`
//!   with its running-image check) and admits through the production admission: the
//!   surface-free successor (`headless`) or `admit_native_input` with a winit window (`desktop`).
//! - The resume and remote target probes print the production
//!   reports in-process, so the launcher's exact-report and identity checks apply to the shim.
//! - Everything else (participant helpers, version queries, the process of an app) is
//!   exec-forwarded with unchanged arguments to the real `yinz` named by
//!   `YINZ_TEST_NATIVE_RESTART_YINZ`.
//!
//! Progress goes to stdout as one JSON object per line, flushed before any exec.
//! `YINZ_TEST_NATIVE_RESTART_HOLDS` arms ordering points by attempt sequence, as a comma list of
//! `point@sequence` (or `point@*`): `pre-admission` (before the entry, example-only),
//! `before-consume` (the non-blocking consume deferral), `after-consume`,
//! and `interrupt-consume` (killed after the consumption marker, before the unlink). Each held
//! point waits for one unbuffered stdin byte, so a byte meant for an exec'd image is never
//! consumed early. The hooks it arms are compiled only with `attachment-test-support`.
//!
//! Headless source windows and successors report their visible text as `screen` lines whenever it
//! changes (#258), and the notice that Esc dismisses as `notice` lines. With no armed point the
//! window reads stdin lines. `type:<text>` types `<text>` and a newline through the production
//! typed-text path. `field:<text>` omits the newline. `key:<key>` presses a key such as `enter` or
//! `ctrl p` (#1130), and `hold:<count> <key>` lets it repeat (#1398). `clipboard:<text>` puts
//! `<text>` into the window's clipboard, and a `locked` line says each time that Locked mode begins
//! or ends in the window (#1401).
//! With an armed point, stdin belongs to the holds and no line reader runs.
//!
//! On Linux they also report whether the window can run Wayland apps (`app-support`) and each picture
//! of an app in a pane (`app`). With `YINZ_DISPLAY_TEST_APP` the shim is that app: the one that the
//! tests of `yinz-display` use (#1393).
//!
//! A window with or without a surface takes the apps that it is to run from stdin lines (#1664), as
//! its own code will. `app-start:<JSON array>` starts a program with its arguments. The window reports
//! `app-started`, `app-failed`, `app-found`, `app-settled` and `app-ended`. The process of such an app
//! is the real `yinz`, to which the shim forwards it.
//!
//! A source window with `--remote` shows a session of an SSH host, also on a desktop. A headless one
//! reaches other hosts as one of the `yinz` command does, so it can switch to their sessions. Its
//! `ssh` is the first in the `PATH` of its configured environment.

#![forbid(unsafe_code)]

#[cfg(unix)]
mod unix;

#[cfg(unix)]
fn main() {
    unix::main();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("native_restart runs only on Unix");
    std::process::exit(64);
}
