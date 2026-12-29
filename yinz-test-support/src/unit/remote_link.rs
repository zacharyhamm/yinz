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
    link.set(Profile::Hotel).unwrap();
    link.set(Profile::Zeus).unwrap();
    link.set(Profile::Rtt150).unwrap();
    drop(link);
    assert_eq!(
        stub.log(),
        [
            "shape 250 5 128 64",
            "shape 0 100 512 100",
            "clean",
            "shape 80 0.5 10000 256 20",
            "shape 100 2 5000 256 30",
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

/// A forwarder whose far end the test plays.
fn forwarder() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(crate::default_timeout()))
        .unwrap();
    socket
}

/// The next datagram and its sender.
fn received(socket: &UdpSocket) -> (String, SocketAddr) {
    let mut datagram = [0; 64];
    let (size, from) = socket.recv_from(&mut datagram).unwrap();
    (String::from_utf8(datagram[..size].to_vec()).unwrap(), from)
}

#[test]
fn udp_switch_moves_the_client_and_drops_what_returns_to_its_old_address() {
    let far = [forwarder(), forwarder()];
    let client = forwarder();
    // Known only once the switch has an address, as the port of a relay is.
    let (tell, told) = std::sync::mpsc::channel();
    let switch = UdpSwitch::start(move || told.recv().unwrap()).unwrap();
    client.connect(switch.address()).unwrap();
    client.send(b"first").unwrap();
    tell.send([0, 1].map(|index: usize| far[index].local_addr().unwrap()))
        .unwrap();

    let (text, old) = received(&far[0]);
    assert_eq!(text, "first", "the datagram that asked for the addresses");
    far[0].send_to(b"one", old).unwrap();
    assert_eq!(received(&client).0, "one");
    assert_eq!((switch.returned(0), switch.returned(1)), (1, 0));

    switch.move_to(1);
    client.send(b"second").unwrap();
    let (text, new) = received(&far[1]);
    assert_eq!(text, "second");
    assert_ne!(new, old);
    far[0].send_to(b"late", old).unwrap();
    let deadline = Instant::now() + crate::default_timeout();
    while switch.discarded(0) == 0 {
        assert!(Instant::now() < deadline, "the late datagram was not seen");
        std::thread::park_timeout(Duration::from_millis(5));
    }
    far[1].send_to(b"two", new).unwrap();
    assert_eq!(received(&client).0, "two", "the old path delivered");
    assert_eq!((switch.returned(0), switch.returned(1)), (1, 1));
    assert_eq!((switch.discarded(0), switch.discarded(1)), (1, 0));

    switch.move_to(0);
    client.send(b"third").unwrap();
    assert_eq!(received(&far[0]), ("third".to_owned(), old));
}
