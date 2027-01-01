use super::plugins::plugin_log_lines;
use crate::test_env::test_env;
use yinz_types::input::layout::RunPluginLocation;
#[test]
fn manifest_log_host_and_offline_cli_select_only_the_declared_marker() {
    use crate::plugin_authoring::LogIdentity;
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let log_dir = cwd.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    let log = log_dir.join("yinz.log");
    let data = cwd.join("data");
    let config = cwd.join("config.kdl");
    let user = cwd.join("user");
    let site = cwd.join("site");
    let custom = cwd.join("custom");
    let mut env = test_env();
    env.plugin_cwd = cwd.clone();
    for (name, url) in [
        ("example", "file:tools"),
        ("script", "file:keys/plugin.kdl"),
    ] {
        env.plugin_aliases.lock().unwrap().aliases.insert(
            name.into(),
            yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(url, Some(cwd.clone()))
                .unwrap(),
        );
    }
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(data.join("plugins")).unwrap();
    let mut markers = std::collections::HashMap::new();
    for base in [&site, &user, &custom, &cwd] {
        fs::create_dir_all(base.join("tools")).unwrap();
        let file = base.join("tools/plugin.kdl");
        fs::write(&file, "invalid").unwrap();
        let location = RunPluginLocation::File(file.clone());
        markers.insert(
            file.clone(),
            LogIdentity::manifest(&location, &file).marker(),
        );
        let script = base.join("keys/plugin.kdl");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "").unwrap();
        markers.insert(
            script.clone(),
            LogIdentity::new(&location, &script, &cwd).marker(),
        );
    }
    fs::remove_dir_all(cwd.join("keys")).unwrap();
    for name in ["current", "current.v2"] {
        std::os::unix::fs::symlink(user.join("keys"), cwd.join(name)).unwrap();
    }
    fs::rename(cwd.join("tools"), cwd.join("original")).unwrap();
    fs::write(
        &log,
        markers.values().cloned().collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    let cli_log = |name: &str| -> serde_json::Value {
        let output =
            std::process::Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
                .current_dir(&cwd)
                .env("TMPDIR", &cwd)
                .env("YINZ_SOCKET_DIR", cwd.join("no-sessions"))
                .env_remove("YINZ_SESSION_NAME")
                .env_remove("YINZ_PANE_REF")
                .arg("--data-dir")
                .arg(&data)
                .arg("--config")
                .arg(&config)
                .arg("--config-dir")
                .arg(&cwd)
                .args(["plugins", "log", name, "--json"])
                .output()
                .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let missing = cwd.join("missing");
    for (user_root, site_root, selected, linked) in [
        (&missing, Some(&site), &site, false),
        (&user, Some(&site), &user, false),
        (&custom, None, &custom, false),
        (&custom, None, &custom, true),
    ] {
        if linked {
            std::os::unix::fs::symlink(user.join("tools"), cwd.join("tools")).unwrap();
        }
        *env.log_roots.lock().unwrap() = crate::LogRoots {
            user: Some(user_root.clone()),
            site: site_root.cloned(),
        };
        fs::write(&config,format!(
            "user_plugin_dir {selected:?}\nplugins {{ example location=\"file:tools\"; script location=\"file:keys/plugin.kdl\"; }}\n"
        )).unwrap();
        let manifest = if linked { &user } else { selected }.join("tools/plugin.kdl");
        for (name, path) in [
            ("./tools", manifest.clone()),
            ("./tools/plugin.kdl", manifest.clone()),
            ("example", manifest),
            ("./keys/plugin.kdl", selected.join("keys/plugin.kdl")),
            ("./current", user.join("keys/plugin.kdl")),
            ("file:current", user.join("keys/plugin.kdl")),
            ("./current.v2", user.join("keys/plugin.kdl")),
            ("file:current.v2", user.join("keys/plugin.kdl")),
            ("script", selected.join("keys/plugin.kdl")),
        ] {
            let api = plugin_log_lines(&env, name, 100, &log).unwrap();
            assert_eq!(api, markers[&path].clone() + "\n", "{name} {selected:?}");
            let result = cli_log(name);
            assert_eq!(result["output"], api);
            assert_eq!(result["historical"], true);
            assert!(result["runtime"].as_str().unwrap().contains("unknown"));
        }
    }
    let source = custom.join("agent-policy/plugin.kdl");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, "").unwrap();
    let file = LogIdentity::new(&RunPluginLocation::File(source.clone()), &source, &cwd).marker();
    let builtin = LogIdentity::new(
        &RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("agent-policy")),
        &source,
        &cwd,
    )
    .marker();
    fs::write(&log, format!("{file} managed\n{builtin} builtin\n")).unwrap();
    assert_eq!(
        plugin_log_lines(&env, "agent-policy", 100, &log).unwrap(),
        format!("{file} managed\n"),
    );
    assert_eq!(
        cli_log("agent-policy")["output"],
        format!("{builtin} builtin\n")
    );
    assert_eq!(
        cli_log("./agent-policy/plugin.kdl")["output"],
        format!("{file} managed\n")
    );
}

impl crate::plugin_map::PluginEnv {
    pub(crate) fn test_log_lines(
        &self,
        name: &str,
        log: &std::path::Path,
    ) -> anyhow::Result<String> {
        plugin_log_lines(self, name, 100, log)
    }
}
