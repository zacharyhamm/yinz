//! Shared fixtures for the client's tests.
//!
//! Every test module used to carry its own `ClientOsApi` stand-in, and they
//! were mostly the same no-op methods with one or two behaviours bolted on.
//! `FakeClientOsApi` covers all of those cases: it starts inert and each
//! builder method turns on the one capability a given test needs.

pub mod fake_os_api;

pub use fake_os_api::FakeClientOsApi;

/// The paths a client test resolves: the process's own, read when called, so a test that
/// isolates its socket dir through the environment sees that dir.
#[cfg(test)]
pub fn test_paths() -> std::sync::Arc<yinz_runtime::RuntimePaths> {
    std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process().expect("resolve test paths"))
}

/// Runs the calling test again in its own process. Returns that process's private directory, or
/// `None` in the parent, which removes the directory once the child has passed.
///
/// `configure` gives the child its environment. A running test must not change its own: other
/// threads can read it at any time.
#[cfg(test)]
#[must_use]
pub fn isolated_test(
    configure: impl FnOnce(&std::path::Path, &mut std::process::Command),
) -> Option<std::path::PathBuf> {
    const DIRECTORY: &str = "YINZ_TEST_ISOLATED_DIRECTORY";
    let directory = tempfile::tempdir().expect("create isolated test directory");
    let parent = yinz_test_support::reexec_test_with(|command| {
        command.env(DIRECTORY, directory.path());
        configure(directory.path(), command);
    });
    (!parent).then(|| {
        std::env::var_os(DIRECTORY)
            .expect("isolated test directory")
            .into()
    })
}

/// Runs `callback` when this process exits, before the callbacks registered earlier.
#[cfg(test)]
#[expect(unsafe_code, reason = "std and nix have no exit hook")]
pub fn at_exit(callback: extern "C" fn()) {
    // SAFETY: the callback is a function of this binary, which is never unloaded, and aborts
    // instead of unwinding into C.
    assert_eq!(unsafe { nix::libc::atexit(callback) }, 0);
}
