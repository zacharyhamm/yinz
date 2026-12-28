use super::{DEFAULT_SNAPSHOT, UNLOCK_FIRST_SNAPSHOT};
use std::{fs, path::Path, process::Command};

#[test]
fn only_cargo_insta_records_live_preset_references_in_check_mode() {
    // The first snapshot is named after the live test. Run it in fresh
    // processes so neither case changes the other one's Insta configuration.
    for cargo_insta in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let references = dir.path().join("references");
        fs::write(&references, "").unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", UNLOCK_FIRST_SNAPSHOT, "--nocapture"])
            .env("INSTA_UPDATE", "no")
            .env("INSTA_FORCE_PASS", "0")
            .env_remove("INSTA_FORCE_UPDATE")
            .env_remove("INSTA_FORCE_UPDATE_SNAPSHOTS")
            .env("INSTA_CARGO_INSTA", if cargo_insta { "1" } else { "0" })
            .env("INSTA_SNAPSHOT_REFERENCES_FILE", &references)
            .env_remove("INSTA_WARNINGS_FILE")
            .env("INSTA_PENDING_DIR", dir.path().join("pending"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let names = fs::read_to_string(&references).unwrap();
        if cargo_insta {
            for name in [UNLOCK_FIRST_SNAPSHOT, DEFAULT_SNAPSHOT] {
                let file = format!("keybind_presets__{name}.snap");
                assert!(
                    names.lines().any(|entry| Path::new(entry).ends_with(&file)),
                    "missing {file} in {names:?}"
                );
            }
        } else {
            assert!(names.is_empty(), "plain check wrote references: {names:?}");
        }
    }
}
