//! Panes a test can drive in a session started with `start_with_plugin_server`, whose PTYs
//! and processes are real. The shell and the provider executables are one script. It records
//! its directory and arguments, copies a FIFO to its terminal and its raw input to a file.
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    thread::JoinHandle,
};
use tungstenite::Message;
use yinz_types::internal_ids::TerminalId;

pub(super) struct Panes {
    dir: tempfile::TempDir,
    claimed: RefCell<BTreeSet<u32>>,
    requests: File,
    codex: Option<JoinHandle<()>>,
}

pub(super) struct Pane {
    id: TerminalId,
    dir: PathBuf,
    cwd: PathBuf,
}

impl Panes {
    /// Install the provider executables. Codex trusts the worktrees of `trusted` checkouts.
    pub(super) fn install(trusted: &[&Path]) -> Self {
        let providers = yinz_integration_tests::test_env::init().join("provider-bin");
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("panes")).unwrap();
        let path = dir.path().join("codex-requests");
        mkfifo(&path);
        // Holding both ends open keeps every open and read below from seeing an early EOF.
        let requests = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let panes = Self {
            codex: Some(codex_backend(
                dir.path().to_owned(),
                requests.try_clone().unwrap(),
                trusted.iter().map(|path| path.to_path_buf()).collect(),
            )),
            claimed: Default::default(),
            requests,
            dir,
        };
        for provider in ["claude", "codex", "cursor-agent"] {
            yinz_test_support::write_warm_script(&providers.join(provider), &panes.script());
        }
        panes
    }

    /// The body of the session's default shell.
    pub(super) fn script(&self) -> String {
        format!("root='{}'\n{SCRIPT}", self.dir.path().display())
    }

    /// The oldest unclaimed pane, which must run `program`.
    pub(super) fn next(&self, program: &str) -> Pane {
        let ready = || {
            let claimed = self.claimed.borrow();
            std::fs::read_dir(self.dir.path().join("panes"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.join("started").exists())
                .filter_map(|path| path.file_name()?.to_str()?.parse::<u32>().ok())
                .filter(|id| !claimed.contains(id))
                .min()
        };
        let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
        let id = loop {
            if let Some(id) = ready() {
                break id;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no pane started {program}"
            );
            std::thread::park_timeout(std::time::Duration::from_millis(20));
        };
        self.claimed.borrow_mut().insert(id);
        let dir = self.dir.path().join("panes").join(id.to_string());
        let started = std::fs::read_to_string(dir.join("started")).unwrap();
        let (name, cwd) = started.trim_end().split_once('\n').unwrap();
        assert_eq!(name, program, "pane {id}");
        Pane {
            id: TerminalId::new(id),
            cwd: cwd.into(),
            dir,
        }
    }

    /// The first pane, running the session's default shell.
    pub(super) fn shell(&self) -> Pane {
        self.next("shell")
    }

    pub(super) fn assert_none_unclaimed(&self) {
        let started = std::fs::read_dir(self.dir.path().join("panes"))
            .unwrap()
            .count();
        assert_eq!(started, self.claimed.borrow().len());
    }
}

impl Drop for Panes {
    fn drop(&mut self) {
        self.requests.write_all(b"quit\n").unwrap();
        let backend = self.codex.take().unwrap().join();
        if !std::thread::panicking() {
            backend.unwrap();
        }
    }
}

impl Pane {
    pub(super) fn terminal_id(&self) -> TerminalId {
        self.id
    }
    pub(super) fn cwd(&self) -> &Path {
        &self.cwd
    }
    pub(super) fn output(&self, bytes: &[u8]) {
        OpenOptions::new()
            .write(true)
            .open(self.dir.join("output"))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    pub(super) fn stdin_bytes(&self) -> Vec<u8> {
        std::fs::read(self.dir.join("input")).unwrap()
    }
}

/// `$root` is prepended. The pane directory is complete before `started` appears.
const SCRIPT: &str = r#"
if [ "$1" = app-server ]; then
  [ "$2" = daemon ] && exit 0
  [ "$2" = proxy ] || exit 1
  proxy="$root/codex-$$"
  mkfifo "$proxy.in" "$proxy.out" || exit 1
  printf '%s\n' "$$" > "$root/codex-requests"
  cat "$proxy.out" &
  exec cat > "$proxy.in"
fi
[ -t 0 ] && [ -t 1 ] || exit 1
case "$0" in */provider-bin/*) name=$(basename "$0");; *) name=shell;; esac
pane="$root/panes/$YINZ_PANE_ID"
mkdir "$pane" && mkfifo "$pane/output" || exit 1
: > "$pane/input"
stty raw -echo
exec 3<> "$pane/output"
cat <&3 &
printf '$ '
printf '%s\n' "$name" "$(pwd -P)" > "$pane/starting"
mv "$pane/starting" "$pane/started"
cat > "$pane/input"
"#;

fn mkfifo(path: &Path) {
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::S_IRWXU).unwrap();
}

struct Duplex(File, File);
impl Read for Duplex {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(bytes)
    }
}
impl Write for Duplex {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.1.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.1.flush()
    }
}

/// The app server `yinz agent codex` asks whether it may run in a linked worktree.
fn codex_backend(dir: PathBuf, requests: File, trusted: Vec<PathBuf>) -> JoinHandle<()> {
    use serde_json::json;
    std::thread::spawn(move || {
        for request in BufReader::new(requests).lines() {
            let request = request.unwrap();
            if request == "quit" {
                return;
            }
            let end = |name: &str| dir.join(format!("codex-{request}.{name}"));
            let input = File::open(end("in")).unwrap();
            let output = OpenOptions::new().write(true).open(end("out")).unwrap();
            let Ok(mut socket) = tungstenite::accept(Duplex(input, output)) else {
                continue;
            };
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let call: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
                let result = match call["method"].as_str().unwrap() {
                    "initialized" => continue,
                    "initialize" => json!({}),
                    "config/read" => {
                        let projects: serde_json::Map<_, _> = trusted
                            .iter()
                            .map(|path| {
                                (
                                    path.to_str().unwrap().to_owned(),
                                    json!({"trust_level": "trusted"}),
                                )
                            })
                            .collect();
                        json!({"layers": [{
                            "name": {"type": "user", "file": dir.join("config.toml")},
                            "version": "1",
                            "config": {"projects": projects},
                        }]})
                    },
                    "config/value/write" => json!({"status": "ok"}),
                    method => panic!("unexpected Codex request {method}"),
                };
                let reply = json!({"id": call["id"], "result": result});
                if socket.send(Message::text(reply.to_string())).is_err() {
                    break;
                }
            }
        }
    })
}
