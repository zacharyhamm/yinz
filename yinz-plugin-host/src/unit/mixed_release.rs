//! Exercise the released host itself, including its own supervisor and grant
//! checks. The release predates the extension and only speaks JSON v1.
use super::*;
use std::process::Command;

// v0.1.7-alpha.5. Use the object, never a moving tag, a remote, or another
// checkout's build. The disposable source archive has its own real target/.
const RELEASE: &str = "60ff69562aa31d208857303644931d58a29f8932";

#[test]
fn postcard_mixed_release_sdk_and_host() {
    if reexec_with_postcard(false) {
        println!("v0.1.7-alpha.5 {RELEASE} ↔ current host/SDK, parent + echo worker json/1, reply=tsur, tabs and cleanup OK");
        return;
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let scratch = tempfile::Builder::new()
        .prefix("released-peer-")
        .tempdir_in(workspace.join("target"))
        .unwrap();
    let root = scratch.path();
    let archive = root.join("release.tar");
    let status = Command::new("git")
        .current_dir(workspace)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "--no-replace-objects",
            "archive",
            "--format=tar",
            "--output",
        ])
        .arg(&archive)
        .arg(RELEASE)
        .status()
        .unwrap();
    assert!(status.success(), "need local release object {RELEASE}");
    assert!(Command::new("tar")
        .current_dir(root)
        .args(["-xf", "release.tar"])
        .status()
        .unwrap()
        .success());
    let cargo = |args: &[&str]| {
        let output = Command::new(env!("CARGO"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    // This released test launches YINZ_TEST_SDK_RUNNER (retained by the
    // current xtask) as both parent and worker and checks their full dialogue.
    let report = cargo(&[
        "test",
        "--locked",
        "--offline",
        "-p",
        "yinz-plugin-host",
        "--lib",
        "manifest_worker_sdk_round_trip",
    ]);
    assert!(
        report.contains("manifest_worker_sdk_round_trip ... ok") && report.contains("1 passed"),
        "{report}"
    );
    cargo(&[
        "build",
        "--locked",
        "--offline",
        "-p",
        "yinz-plugin-sdk",
        "--features",
        "test-support,ui",
        "--bin",
        "sdk_runner",
    ]);
    check_sdk_round_trip(&root.join("target/debug/sdk_runner"), false);
}
