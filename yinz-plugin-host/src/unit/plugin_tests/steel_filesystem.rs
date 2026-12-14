//! The former script filesystem matrix, through real Scheme guests and the shared dispatcher.
use super::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use yinz_types::data::PluginCommand;

struct Roots {
    runners: yinz_config::config::PluginRunners,
    host: tempfile::TempDir,
    data: tempfile::TempDir,
    cache: tempfile::TempDir,
    plugins: tempfile::TempDir,
}
impl Roots {
    fn new() -> Self {
        Self {
            runners: Default::default(),
            host: tempdir().unwrap(),
            data: tempdir().unwrap(),
            cache: tempdir().unwrap(),
            plugins: tempdir().unwrap(),
        }
    }
}
fn permissions() -> HashSet<PermissionType> {
    [PermissionType::ReadFiles, PermissionType::WriteFiles]
        .into_iter()
        .collect()
}
fn run(
    roots: &Roots,
    grants: HashSet<PermissionType>,
    commands: &[Value],
) -> Result<Value, String> {
    run_in(roots.host.path(), roots, grants, commands)
}
/// `run` with the plugin's `/host` folder somewhere other than its own temporary one.
fn run_in(
    host: &Path,
    roots: &Roots,
    grants: HashSet<PermissionType>,
    commands: &[Value],
) -> Result<Value, String> {
    // Validate every fixture against the actual command type before the Scheme transport sees it.
    let expressions = commands
        .iter()
        .map(|value| {
            let command: PluginCommand = serde_json::from_value(value.clone()).unwrap();
            let json = serde_json::to_string(&command).unwrap();
            format!(
                "(yinz-command (yinz-json-parse {}))",
                serde_json::to_string(&json).unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        r#"
      (yinz-declare-pane)
      (define (render rows cols)
        (yinz-json-string
          (with-handler (lambda (failure) (hash "Err" (error-object-message failure)))
            (hash "Ok" (begin {expressions})))))
    "#
    );
    let mut env = crate::test_env::test_env();
    env.registry = Arc::new(crate::runner_registry::RunnerRegistry(
        roots.runners.clone(),
        std::env::vars_os,
    ));
    env.plugin_cwd = host.to_owned();
    env.plugin_own_data_dir = roots.data.path().to_owned();
    env.plugin_own_cache_dir = roots.cache.path().to_owned();
    env.user_plugin_dir = Some(roots.plugins.path().to_owned());
    env.permissions = Arc::new(std::sync::Mutex::new(Some(grants)));
    let path = roots.host.path().join("filesystem.scm");
    let mut plugin =
        crate::plugin_process::PluginProcess::new(&source, &path, env, Arc::default()).unwrap();
    plugin.load(&BTreeMap::new(), true).unwrap();
    serde_json::from_slice(&plugin.render(1, 400).unwrap()).unwrap()
}
fn write(path: impl AsRef<str>, contents: &str, append: bool) -> Value {
    json!({"FsWrite":{"path":path.as_ref(),"contents":contents,"append":append,"create_dirs":false}})
}
fn read(path: impl AsRef<str>) -> Value {
    json!({"FsRead":{"path":path.as_ref(),"max_bytes":null,"offset":null}})
}
fn remove(path: impl AsRef<str>, recursive: bool) -> Value {
    json!({"FsRemove":{"path":path.as_ref(),"recursive":recursive}})
}
fn rename(from: impl AsRef<str>, to: impl AsRef<str>) -> Value {
    json!({"FsRename":{"from":from.as_ref(),"to":to.as_ref()}})
}
fn metadata(path: impl AsRef<str>, follow: bool) -> Value {
    json!({"FsMetadata":{"path":path.as_ref(),"follow_symlinks":follow}})
}
fn text(value: Value) -> String {
    String::from_utf8(serde_json::from_value(value).unwrap()).unwrap()
}

#[test]
fn steel_filesystem_roots_are_distinct_and_relative_paths_use_host() {
    let roots = Roots::new();
    let temporary = format!("steel-where-{}.txt", std::process::id());
    let tmp = format!("/tmp/{temporary}");
    // The plugin loader creates this folder; this test has no loader.
    std::fs::create_dir_all(crate::test_env::test_paths().plugin_tmp_dir()).unwrap();
    let result = run(
        &roots,
        permissions(),
        &[
            write("/host/where", "host", false),
            write("/data/where", "data", false),
            write("/cache/where", "cache", false),
            write(&tmp, "tmp", false),
            read("relative"),
        ],
    );
    assert!(result.is_err());
    for (directory, expected) in [
        (roots.host.path(), "host"),
        (roots.data.path(), "data"),
        (roots.cache.path(), "cache"),
    ] {
        assert_eq!(
            std::fs::read_to_string(directory.join("where")).unwrap(),
            expected
        );
    }
    let path = crate::test_env::test_paths()
        .plugin_tmp_dir()
        .to_path_buf()
        .join(temporary);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "tmp");
    std::fs::remove_file(path).unwrap();
    std::fs::write(roots.host.path().join("relative"), "found").unwrap();
    assert_eq!(
        text(run(&roots, permissions(), &[read("relative")]).unwrap()),
        "found"
    );
}

#[test]
fn steel_filesystem_rejects_parent_traversal_from_every_root() {
    let roots = Roots::new();
    for command in [
        read("/host/../../../../etc/passwd"),
        read("/data/../../../../etc/passwd"),
        write("/host/../escaped.txt", "x", false),
    ] {
        let error = run(&roots, permissions(), &[command]).unwrap_err();
        assert!(
            error.contains("outside the plugin's own folders"),
            "{error}"
        );
    }
    assert!(!roots
        .host
        .path()
        .parent()
        .unwrap()
        .join("escaped.txt")
        .exists());
}

/// A file placed in the server's log folder for one test, removed when it is dropped.
struct LogSentinel(PathBuf);
impl LogSentinel {
    fn new(name: &str) -> Self {
        let log_dir = &crate::test_env::test_paths().log_dir().to_path_buf();
        std::fs::create_dir_all(log_dir).unwrap();
        let path = log_dir.join(format!("steel-{name}-{}.log", std::process::id()));
        std::fs::write(&path, "server log").unwrap();
        Self(path)
    }
    fn name(&self) -> String {
        self.0.file_name().unwrap().to_str().unwrap().to_owned()
    }
}
impl Drop for LogSentinel {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn steel_filesystem_tmp_does_not_reach_the_yinz_temp_folder() {
    let roots = Roots::new();
    let sentinel = LogSentinel::new("tmp-mount");
    let name = sentinel.name();
    let plugin_tmp = &crate::test_env::test_paths().plugin_tmp_dir().to_path_buf();
    std::fs::create_dir_all(plugin_tmp).unwrap();
    let link = plugin_tmp.join(format!("steel-log-link-{}", std::process::id()));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(crate::test_env::test_paths().log_dir(), &link).unwrap();
    let link_name = link.file_name().unwrap().to_str().unwrap().to_owned();
    // Even the permission that reads the log by name does not reach it through `/tmp`.
    let mut grants = permissions();
    grants.insert(PermissionType::AuthorPlugins);
    for command in [
        read(format!("/tmp/yinz-log/{name}")),
        read(format!("/tmp/../yinz-log/{name}")),
        read(format!("/tmp/{link_name}/{name}")),
        json!({"FsList":{"path":"/tmp/.."}}),
    ] {
        let error = run(&roots, grants.clone(), std::slice::from_ref(&command)).unwrap_err();
        assert!(
            error.contains("No such file") || error.contains("outside the plugin's own folders"),
            "{command}: {error}"
        );
    }
    std::fs::remove_file(link).unwrap();
    assert!(sentinel.0.exists());
}

#[cfg(unix)]
#[test]
fn steel_filesystem_log_folder_needs_author_permission() {
    let roots = Roots::new();
    let sentinel = LogSentinel::new("log-guard");
    let name = sentinel.name();
    // A plugin whose host folder holds yinz's own temp folder reaches the log through `/host`.
    let host = crate::test_env::test_paths().tmp_dir().to_path_buf();
    let host = host.as_path();
    for command in [
        read(format!("/host/yinz-log/{name}")),
        write(format!("/host/yinz-log/{name}"), "forged", false),
        remove(format!("/host/yinz-log/{name}"), false),
        // Removing the non-empty folder fails anyway; the refusal has to come first.
        remove("/host/yinz-log", false),
    ] {
        let error =
            run_in(host, &roots, permissions(), std::slice::from_ref(&command)).unwrap_err();
        assert!(error.contains("AuthorPlugins"), "{command}: {error}");
    }
    assert_eq!(std::fs::read_to_string(&sentinel.0).unwrap(), "server log");
    let mut grants = permissions();
    grants.insert(PermissionType::AuthorPlugins);
    let read_log = read(format!("/host/yinz-log/{name}"));
    assert_eq!(
        text(run_in(host, &roots, grants, &[read_log]).unwrap()),
        "server log"
    );
}

#[test]
fn steel_filesystem_roots_cannot_be_removed_or_replaced() {
    let roots = Roots::new();
    std::fs::create_dir(roots.host.path().join("sub")).unwrap();
    std::fs::create_dir(roots.host.path().join("empty")).unwrap();
    std::fs::create_dir_all(crate::test_env::test_paths().plugin_tmp_dir()).unwrap();
    for command in [
        remove("/data", true),
        remove("/host/sub/..", true),
        // Not recursive: a regression must not empty the folder other tests share.
        remove("/tmp", false),
        rename("/cache", "/host/moved"),
        // Renaming a folder onto an empty one replaces it.
        rename("/host/empty", "/data"),
    ] {
        let error = run(&roots, permissions(), std::slice::from_ref(&command)).unwrap_err();
        assert!(
            error.contains("cannot be removed or replaced"),
            "{command}: {error}"
        );
    }
    for root in [roots.host.path(), roots.data.path(), roots.cache.path()] {
        assert!(root.is_dir(), "{root:?}");
    }
    assert!(roots.host.path().join("empty").is_dir());
    assert!(!roots.host.path().join("moved").exists());
    assert!(crate::test_env::test_paths()
        .plugin_tmp_dir()
        .to_path_buf()
        .is_dir());
}

#[cfg(unix)]
#[test]
fn steel_filesystem_removing_symlinks_preserves_targets() {
    for recursive in [false, true] {
        let roots = Roots::new();
        std::fs::create_dir(roots.host.path().join("target")).unwrap();
        std::fs::write(roots.host.path().join("target/keep"), "kept").unwrap();
        for target in ["target", "target/keep", "missing"] {
            let link = roots.host.path().join("link");
            std::os::unix::fs::symlink(target, &link).unwrap();
            run(&roots, permissions(), &[remove("/host/link", recursive)]).unwrap();
            assert!(std::fs::symlink_metadata(&link).is_err());
            assert_eq!(
                std::fs::read_to_string(roots.host.path().join("target/keep")).unwrap(),
                "kept"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn steel_filesystem_renaming_symlinks_preserves_targets() {
    let roots = Roots::new();
    std::fs::create_dir(roots.host.path().join("target")).unwrap();
    std::fs::write(roots.host.path().join("target/keep"), "kept").unwrap();
    for target in ["target", "target/keep", "missing"] {
        let link = roots.host.path().join("link");
        let moved = roots.host.path().join("moved");
        std::os::unix::fs::symlink(target, &link).unwrap();
        run(
            &roots,
            permissions(),
            &[rename("/host/link", "/host/moved")],
        )
        .unwrap();
        assert!(std::fs::symlink_metadata(link).is_err());
        assert_eq!(std::fs::read_link(&moved).unwrap(), PathBuf::from(target));
        assert_eq!(
            std::fs::read_to_string(roots.host.path().join("target/keep")).unwrap(),
            "kept"
        );
        std::fs::remove_file(moved).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn steel_filesystem_rename_replaces_destination_link() {
    let roots = Roots::new();
    std::fs::write(roots.host.path().join("target"), "kept").unwrap();
    std::fs::write(roots.host.path().join("source"), "replacement").unwrap();
    std::os::unix::fs::symlink("target", roots.host.path().join("link")).unwrap();
    run(
        &roots,
        permissions(),
        &[rename("/host/source", "/host/link")],
    )
    .unwrap();
    assert!(!roots.host.path().join("source").exists());
    assert!(!roots.host.path().join("link").is_symlink());
    assert_eq!(
        std::fs::read_to_string(roots.host.path().join("link")).unwrap(),
        "replacement"
    );
    assert_eq!(
        std::fs::read_to_string(roots.host.path().join("target")).unwrap(),
        "kept"
    );
}

#[cfg(unix)]
#[test]
fn steel_filesystem_metadata_distinguishes_links_and_follows_only_inside_root() {
    let roots = Roots::new();
    std::fs::write(roots.host.path().join("target"), "kept").unwrap();
    for target in ["target", "missing"] {
        let link = roots.host.path().join("link");
        std::os::unix::fs::symlink(target, &link).unwrap();
        let result = run(&roots, permissions(), &[metadata("/host/link", false)]).unwrap();
        assert_eq!(
            (
                result["is_symlink"].clone(),
                result["is_file"].clone(),
                result["is_dir"].clone()
            ),
            (json!(true), json!(false), json!(false))
        );
        if target == "target" {
            let result = run(&roots, permissions(), &[metadata("/host/link", true)]).unwrap();
            assert_eq!(
                (result["is_symlink"].clone(), result["is_file"].clone()),
                (json!(false), json!(true))
            );
        }
        std::fs::remove_file(link).unwrap();
    }
    assert_eq!(
        run(&roots, permissions(), &[metadata("/host", false)]).unwrap()["is_dir"],
        json!(true)
    );
    let outside = tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), roots.host.path().join("escape")).unwrap();
    for command in [metadata("/host/escape", true), read("/host/escape/secret")] {
        let error = run(&roots, permissions(), &[command]).unwrap_err();
        assert!(
            error.contains("outside the plugin's own folders"),
            "{error}"
        );
    }
}

#[cfg(unix)]
#[test]
fn steel_filesystem_dangling_symlink_cannot_create_outside_root() {
    let roots = Roots::new();
    let outside = tempdir().unwrap();
    let target = outside.path().join("must-not-be-created");
    let link = roots.host.path().join("escape");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    for path in ["/host/escape", "/host/escape/", "/host/escape/child"] {
        for append in [false, true] {
            let mut command = write(path, "escaped", append);
            command["FsWrite"]["create_dirs"] = json!(true);
            let error = run(&roots, permissions(), &[command]).unwrap_err();
            assert!(error.contains("unresolved symlink"), "{error}");
            assert!(!target.exists());
            assert!(link.is_symlink());
        }
    }
}

#[cfg(unix)]
#[test]
fn steel_filesystem_refuses_fifos_and_preserves_regular_write_modes() {
    use std::os::unix::fs::OpenOptionsExt;
    let roots = Roots::new();
    let fifo = roots.host.path().join("fifo");
    nix::unistd::mkfifo(
        &fifo,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    for append in [false, true] {
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        let error = run(
            &roots,
            permissions(),
            &[write("/host/fifo", "data", append)],
        )
        .unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        drop(reader);
        assert!(run(
            &roots,
            permissions(),
            &[write("/host/fifo", "data", append)]
        )
        .is_err());
    }
    assert_eq!(
        text(
            run(
                &roots,
                permissions(),
                &[
                    write("/host/file", "original", false),
                    write("/host/file", "new", false),
                    write("/host/file", "+append", true),
                    read("/host/file")
                ]
            )
            .unwrap()
        ),
        "new+append"
    );
}

#[test]
fn steel_filesystem_plugin_writes_need_author_permission_and_rename_cannot_escape() {
    let roots = Roots::new();
    let command = write(
        "/plugins/keys.scm",
        "(define (render rows cols) \"hello\")",
        false,
    );
    let error = run(&roots, permissions(), std::slice::from_ref(&command)).unwrap_err();
    assert!(error.contains("AuthorPlugins"), "{error}");
    assert!(!roots.plugins.path().join("keys.scm").exists());
    let mut grants = permissions();
    grants.insert(PermissionType::AuthorPlugins);
    run(&roots, grants, &[command]).unwrap();
    assert_eq!(
        std::fs::read_to_string(roots.plugins.path().join("keys.scm")).unwrap(),
        "(define (render rows cols) \"hello\")"
    );
    std::fs::write(roots.host.path().join("source"), "x").unwrap();
    let outside = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let target = outside.path().join("stolen");
    let error = run(
        &roots,
        permissions(),
        &[rename("/host/source", target.to_str().unwrap())],
    )
    .unwrap_err();
    assert!(error.contains("FullHdAccess"), "{error}");
    assert!(roots.host.path().join("source").exists() && !target.exists());
}

#[cfg(unix)]
#[test]
fn steel_filesystem_full_disk_permission_allows_absolute_io_and_preserves_link_entries() {
    let roots = Roots::new();
    // /tmp is a virtual root: a directory in this checkout is outside every virtual root.
    let outside = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let target = outside.path().join("target");
    let link = outside.path().join("link");
    std::fs::write(&target, "original").unwrap();
    std::os::unix::fs::symlink("target", &link).unwrap();
    let path = link.to_str().unwrap();
    let error = run(&roots, permissions(), &[read(path)]).unwrap_err();
    assert!(error.contains("FullHdAccess"), "{error}");
    let mut grants = permissions();
    grants.insert(PermissionType::FullHdAccess);
    assert_eq!(
        text(run(&roots, grants.clone(), &[read(path)]).unwrap()),
        "original"
    );
    run(
        &roots,
        grants.clone(),
        &[write(path, "original+updated", false)],
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "original+updated"
    );
    assert_eq!(
        run(&roots, grants.clone(), &[metadata(path, false)]).unwrap()["is_symlink"],
        json!(true)
    );
    run(&roots, grants, &[remove(path, false)]).unwrap();
    assert!(!link.is_symlink());
    assert_eq!(std::fs::read_to_string(target).unwrap(), "original+updated");
}

#[test]
fn steel_project_configuration_requires_write_permission_and_revision() {
    let roots = Roots::new();
    assert!(std::process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(roots.host.path())
        .output()
        .unwrap()
        .status
        .success());
    std::fs::create_dir(roots.host.path().join(".yinz")).unwrap();
    let path = roots.host.path().join(".yinz/agent-exit.kdl");
    let source =
        "agent_exit { default_branch \"main\"; }\nmerge_queue { ci_command \"cargo x ci check\"; }";
    let replacement = "agent_exit { default_branch \"trunk\"; }\nmerge_queue { merge \"ff\"; }";
    std::fs::write(&path, source).unwrap();
    let readonly = [PermissionType::ReadFiles]
        .into_iter()
        .collect::<HashSet<_>>();
    let root = roots.host.path().canonicalize().unwrap();
    let assert_snapshot = |wire: Value, source: &str, branch: &str, section: Value| {
        assert_eq!(
            wire,
            json!({
                "root": root, "source": source, "error": null,
                "config": {"default_branch": branch, "sections": {"merge_queue": section}}
            })
        );
        let legacy: yinz_config::project_config::Snapshot =
            serde_json::from_value(wire.clone()).unwrap();
        let shared: yinz_types::project_config::Snapshot = legacy;
        assert_eq!(shared.root, root);
        assert_eq!(shared.source.as_deref(), Some(source));
        assert_eq!(shared.config.default_branch.as_deref(), Some(branch));
        assert!(shared.error.is_none());
        assert_eq!(serde_json::to_value(shared).unwrap(), wire);
    };
    let snapshot = run(
        &roots,
        readonly.clone(),
        &[json!({"ProjectConfigRead":{"directory":"."}})],
    )
    .unwrap();
    assert_snapshot(
        snapshot,
        source,
        "main",
        json!({
            "name": "merge_queue", "arguments": [], "properties": {}, "children": [
                {"name": "ci_command", "arguments": ["cargo x ci check"], "properties": {}, "children": []}
            ]
        }),
    );
    let command =
        json!({"ProjectConfigWrite":{"directory":".","source":replacement,"expected":source}});
    let error = run(&roots, readonly, std::slice::from_ref(&command)).unwrap_err();
    assert!(error.contains("WriteFiles"), "{error}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    let snapshot = run(&roots, permissions(), std::slice::from_ref(&command)).unwrap();
    assert_snapshot(
        snapshot,
        replacement,
        "trunk",
        json!({
            "name": "merge_queue", "arguments": [], "properties": {}, "children": [
                {"name": "merge", "arguments": ["ff"], "properties": {}, "children": []}
            ]
        }),
    );
    assert!(run(&roots, permissions(), &[command]).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), replacement);
}

#[test]
fn steel_plugin_check_syntax_is_available_without_semantic_permissions() {
    let roots = Roots::new();
    let check = |source: &str, mode| json!({"CheckPlugin":{"name":"check.scm","source":source,"mode":mode}});
    let no_grants = HashSet::new();
    assert!(run(&roots, no_grants.clone(), &[read("/host/input")])
        .unwrap_err()
        .contains("ReadFiles"));
    let error = run(
        &roots,
        no_grants.clone(),
        &[check("(define (render rows cols) \"ok\")", "Semantic")],
    )
    .unwrap_err();
    assert!(error.contains("ReadFiles"), "{error}");
    let valid = run(
        &roots,
        no_grants.clone(),
        &[check("(define (render rows cols) \"ok\")", "Syntax")],
    )
    .unwrap();
    assert_eq!(valid["diagnostics"], json!([]));
    let private_marker = "syntax-check-private-marker";
    let dependency = roots.plugins.path().join("private.scm");
    std::fs::write(
        &dependency,
        format!(
            "(provide private-value)\n(define private-value (not-a-yinz-function \"{private_marker}\"))"
        ),
    )
    .unwrap();
    let source = "(require \"./private.scm\") (define (render rows cols) private-value)";
    let syntax = run(&roots, no_grants.clone(), &[check(source, "Syntax")]).unwrap();
    assert_eq!(syntax["diagnostics"], json!([]));
    assert!(!syntax.to_string().contains(private_marker), "{syntax}");
    let semantic = run(
        &roots,
        [PermissionType::ReadFiles].into_iter().collect(),
        &[check(source, "Semantic")],
    )
    .unwrap();
    assert!(
        semantic["diagnostics"].to_string().contains(private_marker),
        "{semantic}"
    );
    std::fs::remove_file(dependency).unwrap();
    assert_eq!(
        run(&roots, no_grants.clone(), &[check(source, "Syntax")]).unwrap(),
        syntax
    );
    let invalid = run(&roots, no_grants, &[check("(define (render", "Syntax")]).unwrap();
    assert!(!invalid["diagnostics"].as_array().unwrap().is_empty());
}

#[test]
fn steel_filesystem_binary_directory_operations_and_escape_endpoints_are_confined() {
    let roots = Roots::new();
    let outside = tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "unchanged").unwrap();
    std::os::unix::fs::symlink(outside.path(), roots.host.path().join("link")).unwrap();
    let bytes = vec![0_u8, 128, 255, 10];
    let binary = json!({"FsWrite":{"path":"/host/files/nested/b","contents":bytes,"append":false,"create_dirs":false}});
    let result = run(
        &roots,
        permissions(),
        &[
            json!({"FsCreateDir":{"path":"/host/files/nested","all":true}}),
            binary,
            read("/host/files/nested/b"),
        ],
    )
    .unwrap();
    assert_eq!(result, json!(bytes));
    assert!(run(
        &roots,
        permissions(),
        &[json!({"FsRead":{"path":"/host/files/nested/b","max_bytes":2,"offset":null}})]
    )
    .is_err());
    assert_eq!(
        text(
            run(
                &roots,
                permissions(),
                &[
                    write("/host/files/nested/a", "hé🙂", false),
                    write("/host/files/nested/a", "!", true),
                    read("/host/files/nested/a"),
                ]
            )
            .unwrap()
        ),
        "hé🙂!"
    );
    let entries = run(
        &roots,
        permissions(),
        &[json!({"FsList":{"path":"/host/files/nested"}})],
    )
    .unwrap();
    let paths = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(paths, ["/host/files/nested/a", "/host/files/nested/b"]);
    assert_eq!(
        run(
            &roots,
            permissions(),
            &[metadata("/host/files/missing", true)]
        )
        .unwrap(),
        Value::Null
    );
    assert_eq!(
        run(
            &roots,
            permissions(),
            &[metadata("/host/files/nested/b", true)]
        )
        .unwrap()["len"],
        json!(4)
    );
    for path in [
        "/host/../escape",
        "/host/link/secret",
        "/host/link/new/nested",
    ] {
        for command in [
            read(path),
            json!({"FsRead":{"path":path,"offset":0,"max_bytes":1}}),
            json!({"FsWrite":{"path":path,"contents":"bad","append":false,"create_dirs":true}}),
            rename("/host/files/nested/b", path),
            rename(path, "/host/files/from-outside"),
        ] {
            assert!(
                run(&roots, permissions(), &[command]).is_err(),
                "escaped via {path}"
            );
        }
    }
    assert_eq!(
        run(
            &roots,
            permissions(),
            &[
                rename("/host/files/nested/b", "/host/files/moved"),
                read("/host/files/moved"),
            ]
        )
        .unwrap(),
        json!(bytes)
    );
    assert_eq!(
        run(
            &roots,
            permissions(),
            &[metadata("/host/files/nested/b", true)]
        )
        .unwrap(),
        Value::Null
    );
    assert_eq!(
        run(
            &roots,
            permissions(),
            &[remove("/host/files", true), metadata("/host/files", true)]
        )
        .unwrap(),
        Value::Null
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("secret")).unwrap(),
        "unchanged"
    );
    assert!(!outside.path().join("new").exists());
}

#[test]
fn steel_fs_list_sorts_raw_names_by_guest_display_path() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let roots = Roots::new();
    let directory = roots.host.path().join("names");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("猫"), []).unwrap();
    match std::fs::write(directory.join(OsStr::from_bytes(&[0x80])), []) {
        Ok(()) => {},
        // Filesystems such as APFS require valid UTF-8 in entry names.
        Err(error) if matches!(error.raw_os_error(), Some(libc::EILSEQ | libc::EINVAL)) => return,
        Err(error) => panic!("creating a raw filename: {error}"),
    }
    let entries = run(
        &roots,
        permissions(),
        &[json!({"FsList":{"path":"/host/names"}})],
    )
    .unwrap();
    let paths: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["/host/names/猫", "/host/names/�"]);
}

#[test]
fn steel_resolve_project_requires_read_application_state() {
    let roots = Roots::new();
    let error = run(
        &roots,
        HashSet::new(),
        &[json!({"ResolveProject":{"directory":"."}})],
    )
    .unwrap_err();
    assert!(error.contains("ReadApplicationState"), "{error}");
}

#[test]
fn steel_project_resolve_helper_delivers_deferred_membership_and_null() {
    let roots = Roots::new();
    let root = roots.host.path().canonicalize().unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = root.clone();
    env.plugin_own_data_dir = roots.data.path().to_owned();
    env.plugin_own_cache_dir = roots.cache.path().to_owned();
    env.data_access = Arc::new(yinz_storage::data_access::DataAccess::sqlite(
        roots.data.path(),
    ));
    env.permissions = Arc::new(std::sync::Mutex::new(Some(HashSet::from([
        PermissionType::ReadApplicationState,
    ]))));
    let store = env.data_access.plugin_data();
    store
        .define_entity(
            project_data::store::SHARED,
            "agents",
            &project_data::store::project_def(),
            false,
        )
        .unwrap();
    let project =
        project_data::projects::validate("Friendly name", root.to_str().unwrap()).unwrap();
    store
        .apply(
            project_data::store::SHARED,
            &[project_data::projects::to_mutation(&project)],
        )
        .unwrap();
    let source = r#"
      (yinz-declare-pane)
      (define reply "pending")
      (define (load config)
        (define request (yinz-project-resolve "."))
        (unless (yinz-deferred? request) (error "expected a deferred"))
        (yinz-then request (lambda (project)
          (yinz-then (yinz-project-resolve (hash-ref config "outside"))
            (lambda (outside) (set! reply (yinz-json-string (list project outside))))))))
      (define (render rows cols) reply)
    "#;
    let mut plugin = crate::plugin_process::PluginProcess::new(
        source,
        &root.join("resolve.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    plugin
        .load(
            &BTreeMap::from([(
                "outside".into(),
                roots.cache.path().to_str().unwrap().into(),
            )]),
            true,
        )
        .unwrap();
    plugin.tick().unwrap();
    let reply: Value = serde_json::from_slice(&plugin.render(1, 400).unwrap()).unwrap();
    assert_eq!(
        reply,
        json!([{"identity":format!("project:{}", root.display()), "name":"Friendly name", "root":root}, null])
    );
}

#[test]
fn steel_ordinary_directory_listing_returns_populated_entries() {
    let roots = Roots::new();
    std::fs::write(roots.host.path().join("b"), b"bb").unwrap();
    std::fs::write(roots.host.path().join("a"), b"a").unwrap();
    assert_eq!(
        run(&roots, permissions(), &[json!({"FsList":{"path":"/host"}})]).unwrap(),
        json!([
            {"path":"/host/a","metadata":{"is_dir":false,"is_file":true,"is_symlink":false,"len":1}},
            {"path":"/host/b","metadata":{"is_dir":false,"is_file":true,"is_symlink":false,"len":2}}
        ])
    );
}

#[test]
fn steel_ordinary_metadata_returns_present_and_absent_values() {
    let roots = Roots::new();
    std::fs::write(roots.host.path().join("a"), b"data").unwrap();
    assert_eq!(
        run(&roots, permissions(), &[metadata("/host/a", true)]).unwrap(),
        json!({"is_dir":false,"is_file":true,"is_symlink":false,"len":4})
    );
    assert_eq!(
        run(&roots, permissions(), &[metadata("/host/b", true)]).unwrap(),
        Value::Null
    );
}

#[test]
fn steel_ordinary_file_mutations_return_true_after_effects() {
    let roots = Roots::new();
    let check = |cmd| assert_eq!(run(&roots, permissions(), &[cmd]).unwrap(), json!(true));
    let dir = roots.host.path().join("saved");
    check(json!({"FsCreateDir":{"path":"/host/saved","all":false}}));
    assert!(dir.is_dir());
    check(write("/host/saved/a", "data", false));
    assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"data");
    check(rename("/host/saved/a", "/host/saved/b"));
    assert!(!dir.join("a").exists());
    assert_eq!(std::fs::read(dir.join("b")).unwrap(), b"data");
    check(remove("/host/saved/b", false));
    assert!(!dir.join("b").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_check_dispatch_and_inline_parity() {
    let mut roots = Roots::new();
    roots.runners = yinz_config::config::Config::from_kdl(
        r#"plugin_runners { configured "/usr/bin/true"; }"#,
        None,
    )
    .unwrap()
    .plugin_runners;
    let source = "runner \"exec\"\ncommand \"./absent\"";
    let check =
        |name: &str, mode: &str| json!({"CheckPlugin":{"name":name,"source":source,"mode":mode}});
    let syntax = run(
        &roots,
        HashSet::new(),
        &[check("demo/plugin.kdl", "Syntax")],
    )
    .unwrap();
    assert_eq!(syntax["diagnostics"], json!([]));
    assert!(run(&roots, HashSet::new(), &[check("demo", "Semantic")])
        .unwrap_err()
        .contains("ReadFiles"));
    let root = roots.plugins.path();
    std::fs::create_dir(root.join("demo")).unwrap();
    let file = root.join("demo/plugin.kdl");
    std::fs::write(&file, "invalid").unwrap();
    std::fs::write(root.join("demo.scm"), "invalid").unwrap();
    let selection = yinz_config::plugins::ManifestSelection::new(file.clone()).unwrap();
    let expected = yinz_plugin_authoring::manifest::check(
        &selection,
        None,
        Some(source),
        &Default::default(),
        None,
    )
    .0;
    for mode in ["Semantic", "Prepare"] {
        let report = run(&roots, permissions(), &[check("demo", mode)]).unwrap();
        assert_eq!(report, serde_json::to_value(&expected).unwrap());
    }
    let report = run(&roots, permissions(), &[check("demo", "Format")]).unwrap();
    assert!(report["diagnostics"][0].as_str().unwrap().contains("exec"));
    std::fs::write(root.join("demo/entry"), "").unwrap();
    let inline = "runner \"configured\"\nentrypoint \"entry\"";
    let request =
        json!({"CheckPlugin":{"name":"demo/plugin.kdl","source":inline,"mode":"Semantic"}});
    assert_eq!(
        run(&roots, permissions(), &[request]).unwrap()["diagnostics"],
        json!([])
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "invalid");
}

#[test]
fn manifest_check_linked_root_scheme_module() {
    let roots = Roots::new();
    let source = roots.data.path().join("sources");
    std::fs::create_dir_all(source.join("folder")).unwrap();
    std::fs::remove_dir(roots.plugins.path()).unwrap();
    std::os::unix::fs::symlink(&source, roots.plugins.path()).unwrap();
    for name in ["folder/foo", "folder/foo.scm"] {
        let request =
            json!({"CheckPlugin":{"name":name,"source":"(define value 1)","mode":"Semantic"}});
        assert_eq!(
            run(&roots, permissions(), &[request]).unwrap()["diagnostics"],
            json!([])
        );
    }
}
