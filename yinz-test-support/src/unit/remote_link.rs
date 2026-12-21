use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

/// Stands in for `docker compose exec ... link-profile hold`, logging what the
/// real one would do to the link.
const HOLDER: &str = r#"
log="$(dirname "$0")/log"
echo ready
while read -r request; do
    echo "$request" >> "$log"
    echo "applied $request"
done
echo restored >> "$log"
echo restored
"#;

struct Stub {
    dir: PathBuf,
}

impl Stub {
    fn new(name: &str, body: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("yinz-link-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        crate::write_warm_script(&dir.join("docker"), body);
        Self { dir }
    }

    fn hold(&self, profile: Profile) -> Result<LinkProfile> {
        self.hold_with_limit(profile, crate::default_timeout())
    }

    fn hold_with_limit(&self, profile: Profile, restore: Duration) -> Result<LinkProfile> {
        let holder = GuestProcess::spawn(Command::new(self.dir.join("docker")))?;
        LinkProfile::hold(holder, profile, restore)
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn message(panic: Box<dyn std::any::Any + Send>) -> String {
    match panic.downcast::<String>() {
        Ok(text) => *text,
        Err(panic) => (*panic.downcast::<&str>().unwrap()).to_owned(),
    }
}

#[test]
fn remote_link_switches_in_place_and_restores_on_drop() {
    let stub = Stub::new("switch", HOLDER);
    let mut link = stub.hold(Profile::Rtt500).unwrap();
    assert_eq!(stub.log(), ["shape 250 5 128 64"]);
    link.set(Profile::Cut).unwrap();
    link.set(Profile::Clean).unwrap();
    link.set(Profile::Rtt150).unwrap();
    drop(link);
    assert_eq!(
        stub.log(),
        [
            "shape 250 5 128 64",
            "shape 0 100 512 100",
            "clean",
            "shape 75 1 512 100",
            "restored"
        ]
    );
}

#[test]
fn remote_link_restores_when_the_test_panics() {
    let stub = Stub::new("panic", HOLDER);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _link = stub.hold(Profile::Rtt150).unwrap();
        panic!("the test failed");
    }))
    .unwrap_err();
    assert_eq!(message(panic), "the test failed");
    assert_eq!(stub.log(), ["shape 75 1 512 100", "restored"]);
}

#[test]
fn remote_link_reports_why_the_holder_could_not_start() {
    let stub = Stub::new(
        "start",
        "echo 'another process already holds the link profile' >&2; exit 1",
    );
    let error = format!("{:#}", stub.hold(Profile::Rtt150).err().unwrap());
    assert!(error.contains("another process already holds"), "{error}");
}

#[test]
fn remote_link_reports_a_refused_profile_that_the_holder_cleaned_up() {
    let stub = Stub::new(
        "refused",
        "echo ready; read -r request; echo 'Error: Specified qdisc kind is unknown.' >&2\n\
         echo restored; exit 1",
    );
    let error = format!("{:#}", stub.hold(Profile::Rtt150).err().unwrap());
    assert!(error.contains("qdisc kind is unknown"), "{error}");
    assert!(!error.contains("not confirmed clean"), "{error}");
}

#[test]
fn remote_link_reports_a_holder_that_dies_without_restoring() {
    let stub = Stub::new(
        "dies",
        "echo ready; read -r request; echo \"applied $request\"; cat >/dev/null\n\
         echo 'could not remove the shaping' >&2; exit 1",
    );
    let link = stub.hold(Profile::Rtt150).unwrap();
    let error = message(catch_unwind(AssertUnwindSafe(|| drop(link))).unwrap_err());
    assert!(error.contains("not confirmed clean"), "{error}");
    assert!(error.contains("could not remove the shaping"), "{error}");
}

#[test]
fn remote_link_does_not_wait_forever_for_a_restore() {
    // Ends by itself soon after the test, which gives up on it first.
    let stub = Stub::new(
        "hangs",
        "echo ready; read -r request; echo \"applied $request\"; exec sleep 5",
    );
    let link = stub
        .hold_with_limit(Profile::Rtt150, Duration::from_millis(200))
        .unwrap();
    let error = message(catch_unwind(AssertUnwindSafe(|| drop(link))).unwrap_err());
    assert!(error.contains("not confirmed clean"), "{error}");
    assert!(error.contains("no answer from the fixture"), "{error}");
}
