use super::*;

#[test]
fn legacy_scheme_provider_is_not_inspected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("provider.scm");
    std::fs::write(&path, "sentinel").unwrap();
    let error = super::inspect_agent_provider(path.to_str().unwrap(), dir.path()).unwrap_err();
    assert!(error.to_string().contains("plugin.kdl"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "sentinel");
}

#[test]
fn inspection_reads_manifest_without_a_configured_runner() {
    use std::{fs, os::unix::fs::symlink};
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let dir = root.join("plugin");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("plugin.kdl");
    let inspect = |path: &Path| inspect_agent_provider(path.to_str().unwrap(), root);
    let source = "runner \"absent\"\nentrypoint \"./entry\"\n";
    fs::write(dir.join("entry"), "").unwrap();
    fs::write(&path, source).unwrap();
    let error = inspect(&path).unwrap_err().to_string();
    assert!(
        error.contains("plugin.kdl") && error.contains("agent-provider"),
        "{error}"
    );
    fs::write(&path, format!("{source}agent-provider \"provider.data\"\n")).unwrap();
    fs::write(
        dir.join("provider.data"),
        r#"{"kind":"offline","executable":"offline"}"#,
    )
    .unwrap();
    assert_eq!(inspect(&path).unwrap().skills, None);
    let declare = |skills: &str| {
        let json = format!(r#"{{"kind":"offline","executable":"offline","skills":{skills}}}"#);
        fs::write(dir.join("provider.data"), json).unwrap();
    };
    declare(r#"{"path":"../skills"}"#);
    let error = inspect(&path).unwrap_err().to_string();
    assert!(error.contains("skills directory"), "{error}");
    declare(r#"{"base":"home","path":"demo/skills"}"#);
    assert_eq!(inspect(&path).unwrap().skills.unwrap().path, "demo/skills");
    let alias = root.join("alias");
    symlink(&dir, &alias).unwrap();
    for selection in [&path, &dir, &alias] {
        assert_eq!(inspect(selection).unwrap().kind, "offline");
    }
    let linked = root.join("plugin.kdl");
    for target in [&path, &dir] {
        symlink(target, &linked).unwrap();
        let error = inspect(&linked).unwrap_err().to_string();
        assert!(error.contains("without following symlinks"), "{error}");
        fs::remove_file(&linked).unwrap();
    }
}
