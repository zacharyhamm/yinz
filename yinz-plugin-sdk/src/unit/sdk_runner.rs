//! Stationary executable for the protocol crate's opt-in conformance target.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod native {
    use std::{
        env,
        io::{self, Read, Write},
        os::{
            fd::{AsFd, AsRawFd},
            unix::net::UnixStream,
        },
        process::{Child, Command},
        sync::mpsc,
        time::Duration,
    };
    use yinz_plugin_sdk::{run, Actor, Capabilities, Event, Host, Plugin};
    unsafe extern "C" {
        fn alarm(seconds: u32) -> u32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    struct Fixture<'a> {
        mode: String,
        clients: Vec<Actor>,
        child: &'a mut Option<Child>,
        slots: [i32; 2],
    }
    impl Plugin for Fixture<'_> {
        const CAPABILITIES: Capabilities = Capabilities {
            render: true,
            ..Capabilities::NONE
        };
        fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
            if self.mode == "wait" {
                let (_hold, rx) = mpsc::channel::<()>();
                io::stderr().write_all(b"waiting!").unwrap();
                io::stderr().flush().unwrap();
                let _ = rx.recv_timeout(Duration::from_secs(35));
                panic!("fixture lifetime expired");
            }
            if self.mode == "inherited" {
                assert!(self.child.is_none());
                *self.child = Some(
                    Command::new(env::current_exe().unwrap())
                        .arg("helper")
                        .args(self.slots.map(|n| n.to_string()))
                        .spawn()
                        .unwrap(),
                );
            }
            let ids = h.get_plugin_ids().unwrap();
            assert_eq!(ids.plugin_id.get(), h.context().plugin.id);
            assert_eq!(ids.client_id.get(), h.actor().id);
            assert_eq!(ids.max_session_name_bytes, Some(81));
            self.clients.push(h.actor().clone());
            if matches!(self.mode.as_str(), "stdout" | "panic") {
                print!("first ");
                println!("line");
                io::stdout().write_all(b"direct ").unwrap();
                h.output().write_all(&vec![b'x'; 256 * 1024]).unwrap();
                h.log("diagnostic");
                eprintln!("separate");
                print!(" tail");
                assert_ne!(self.mode, "panic", "after callback");
            }
            true
        }
        fn render(&mut self, rows: usize, columns: usize, h: &mut Host<'_>) -> String {
            assert_eq!((rows, columns), (3, 4));
            if self.clients.contains(h.actor()) {
                "settled".into()
            } else {
                "absent".into()
            }
        }
        fn retire_client(&mut self, a: Actor) {
            self.clients.retain(|c| c != &a)
        }
    }
    impl Drop for Fixture<'_> {
        fn drop(&mut self) {
            if self.mode == "setup" {
                println!("destructor")
            }
        }
    }

    fn helper() -> io::Result<()> {
        for slot in env::args().skip(2) {
            let fd = slot.parse::<i32>().unwrap();
            // SAFETY: F_GETFD only queries the inherited descriptor table.
            assert_eq!(unsafe { fcntl(fd, 1) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(9)); // EBADF
        }
        assert_eq!(io::stdin().read(&mut [0])?, 0);
        io::stdout().write_all(b"from child")?;
        io::stdout().flush()?;
        let mut barrier = UnixStream::connect(env::var_os("SDK_BARRIER").unwrap())?;
        barrier.set_read_timeout(Some(Duration::from_secs(30)))?;
        barrier.write_all(b"R")?;
        let mut release = [0];
        barrier.read_exact(&mut release)?;
        assert_eq!(release, *b"X");
        Ok(())
    }
    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        // SAFETY: this single-use test executable owns its lifetime timer.
        unsafe { alarm(45) };
        let mode = env::args().nth(1).unwrap();
        if mode == "helper" {
            return Ok(helper()?);
        }
        // Probe exactly the two lowest free slots the SDK's first two
        // try_clone_to_owned calls will use. Close both before handoff.
        let slots = if mode == "inherited" {
            let a = io::stdin().as_fd().try_clone_to_owned()?;
            let b = io::stdout().as_fd().try_clone_to_owned()?;
            [a.as_raw_fd(), b.as_raw_fd()]
        } else {
            [0, 0]
        };
        let mut child = None;
        let result = run(Fixture {
            mode,
            clients: vec![],
            child: &mut child,
            slots,
        });
        if let Some(mut child) = child {
            assert!(child.wait()?.success());
        }
        result?;
        Ok(())
    }
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    native::main()
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    panic!("SDK conformance requires Linux or macOS")
}
