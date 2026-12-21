use super::*;
use crate::plugin_authoring::worker;

#[test]
fn builtin_resolution_sdk_worker_origin() {
    const NAME: &str =
        "plugin_process::spec::builtin_sdk_launch_tests::builtin_resolution_sdk_worker_origin";
    let mut env = crate::test_env::test_env();
    let root = tempfile::tempdir().unwrap();
    env.plugin_own_data_dir = root.path().canonicalize().unwrap();
    if std::env::var_os("YINZ_PIN_PROBE").is_some() {
        let pin = worker::pin_server_executable().unwrap();
        let expected = pin.image().expect("verified image");
        env.worker_image = Some(pin);
        let (payload, launch, role) = prepare(&env).unwrap();
        assert_eq!(role, v::Role::Parent);
        assert_eq!(payload.root, env.plugin_own_data_dir);
        assert!(payload.entry.is_none());
        assert_eq!(payload.runner, v::BUILTIN_PERMISSION_CANCELLATION);
        let Launch {
            program,
            args,
            env,
            root,
            image,
            ..
        } = launch;
        assert_eq!(program, expected.checked_path().unwrap());
        assert!(env.is_empty() && root.is_absolute());
        assert_eq!(root, payload.root);
        assert_eq!(args, [BUILTIN_SDK_RUNNER_ARG, "test-fixture"]);
        assert!(Arc::ptr_eq(&image.unwrap(), &expected));
        println!("verified-pin {NAME}");
    } else {
        assert!(env.worker_image.is_none());
        assert_refused(&env);
        let pin = worker::pin_server_executable().unwrap();
        assert!(!pin.verified_image().unwrap());
        env.worker_image = Some(pin.clone());
        assert_refused(&env);
        let companion = pin.into_test_companion();
        env.worker_image = Some(companion.clone());
        let (_, launch, role) = prepare(&env).unwrap();
        assert_eq!(role, v::Role::Parent);
        let Launch {
            program,
            args,
            image,
            ..
        } = launch;
        assert_eq!(program, companion.path());
        assert_eq!(args, [BUILTIN_SDK_RUNNER_ARG, "test-fixture"]);
        assert!(image.is_none());
        exact_child(NAME);
    }
}

fn prepare(env: &PluginEnv) -> Result<(Payload, Launch, v::Role)> {
    Recipe::BuiltinSdk {
        tag: "test-fixture",
        server_environment: std::env::vars_os,
    }
    .prepare(env, None)
}

fn assert_refused(env: &PluginEnv) {
    let Err(error) = prepare(env) else {
        panic!("unverified executable was prepared")
    };
    assert!(
        error
            .to_string()
            .contains("builtin yinz:test-fixture requires a verified server executable"),
        "{error:#}"
    );
}

pub(crate) fn exact_child(name: &str) {
    let scratch = tempfile::tempdir_in(std::env::var_os("YINZ_TEST_CACHE_ROOT").unwrap()).unwrap();
    let binary = scratch.path().join("pin-inspection");
    std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();
    let mut command = std::process::Command::new(binary);
    command
        .args(["--exact", name, "--nocapture"])
        .env_remove("YINZ_TEST_WORKER_BINARY")
        .env_remove("YINZ_TEST_WORKER_GENERATION")
        .env("YINZ_PIN_PROBE", name);
    let (status, out, err) =
        worker::supervise(&mut command, &[], crate::reply_verifier::default_timeout()).unwrap();
    let out = String::from_utf8_lossy(&out);
    assert!(
        status.success() && out.contains(&format!("verified-pin {name}")),
        "{status}: {out} {}",
        String::from_utf8_lossy(&err)
    );
}
