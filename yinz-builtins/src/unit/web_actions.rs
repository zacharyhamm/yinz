use super::{json, walk_json, JsonBudget, MAX_JSON_ITEMS};

#[test]
fn projection_checks_container_width_before_stripping_annotations() {
    let row = json!([{"pane_annotations":{"build.state":"green"}}]);
    let mut fits = row.clone();
    let mut budget = JsonBudget {
        projection_values: MAX_JSON_ITEMS - 3,
        visits: MAX_JSON_ITEMS - 3,
        ..JsonBudget::default()
    };
    walk_json(&mut fits, true, 0, &mut budget).expect("row fits the projection budget");
    assert_eq!(fits, json!([{}]));

    let mut over = row;
    let mut budget = JsonBudget {
        projection_values: MAX_JSON_ITEMS - 2,
        visits: MAX_JSON_ITEMS - 2,
        ..JsonBudget::default()
    };
    assert!(walk_json(&mut over, true, 0, &mut budget).is_err());
}

#[test]
fn builtin_web_modules_pass_node_tests() {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/unit/web");
    let mut files: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| file.to_string_lossy().ends_with(".test.mjs"))
        .collect();
    assert!(!files.is_empty(), "no web tests in {}", directory.display());
    files.sort();
    for file in files {
        // Run each node:test file directly so a failing case prints its own
        // assertion and stack even when the outer runner captures output.
        let status = std::process::Command::new("node")
            .arg(&file)
            .status()
            .expect("Node is required for the builtin web tests");
        assert!(status.success(), "{} exited with {status}", file.display());
    }
}
