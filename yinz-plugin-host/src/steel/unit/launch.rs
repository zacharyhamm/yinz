use super::*;
use crate::plugin_authoring::worker::{self, PinnedExecutable};
use yinz_plugin_protocol::v1::Hello;

pub(crate) fn check(launch: &Launch, expected: Option<&Arc<PinnedExecutable>>) {
    let Launch::Server { pin, binary } = launch else {
        panic!("test-only launch")
    };
    match (pin, expected) {
        (Some(pin), Some(expected)) => assert!(Arc::ptr_eq(pin, expected)),
        (None, None) => assert_eq!(
            binary,
            &PathBuf::from(std::env::var_os("YINZ_STEEL_REFERENCE").unwrap())
        ),
        _ => panic!("lost server pin"),
    }
    let prepared = launch.prepare().unwrap();
    let (command, image, hello) = prepared.inspect();
    assert!(command.get_current_dir().is_none());
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [yinz_steel::worker::ARG]
    );
    let expected_image = expected.and_then(|p| p.image());
    assert_eq!(hello, Hello::new(expected_image.is_some()));
    if let Some(expected) = expected_image {
        assert!(Arc::ptr_eq(&expected, image.unwrap()));
        assert_eq!(command.get_program(), expected.checked_path().unwrap());
    } else {
        assert!(image.is_none());
        assert_eq!(command.get_program(), binary);
    }
}

// The verified test image can only be inspected. The sole child invocation is libtest.
pub(crate) fn exact_child(name: &str) {
    let scratch = tempfile::tempdir_in(std::env::var_os("YINZ_TEST_CACHE_ROOT").unwrap()).unwrap();
    let binary = scratch.path().join("pin-inspection");
    std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();
    let mut command = std::process::Command::new(binary);
    command
        .args(["--exact", name, "--nocapture"])
        .env_remove("YINZ_COMPILATION_WORKER")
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

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn process_launch_provenance() {
    const NAME: &str = "steel::launch_tests::process_launch_provenance";
    let mut env = crate::test_env::test_env();
    if std::env::var_os("YINZ_PIN_PROBE").is_none() {
        check(&Launch::resolve(&env).unwrap(), None);
        let pin = worker::pin_server_executable().unwrap();
        assert!(!pin.verified_image().unwrap());
        env.worker_image = Some(pin.clone());
        check(&Launch::resolve(&env).unwrap(), Some(&pin));
        exact_child(NAME);
    } else {
        let dir = tempfile::tempdir().unwrap();
        yinz_runtime::builtin_generation::install(dir.path()).unwrap();
        let _guard = yinz_runtime::builtin_generation::read_guard(dir.path()).unwrap();
        let pin = worker::pin_server_executable().unwrap();
        assert!(pin.verified_image().unwrap());
        env.worker_image = Some(pin.clone());
        check(&Launch::resolve(&env).unwrap(), Some(&pin));
        println!("verified-pin {NAME}");
    }
}
