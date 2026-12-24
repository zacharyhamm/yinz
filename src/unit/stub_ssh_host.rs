//! A host that native windows reach through a stub `ssh`. It runs the remote commands on this machine
//! with the real binary and serves `-L` itself.
use nix::unistd::Pid;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use yinz_test_support::{python_executable, write_warm_script};

/// Its [`Self::root`] belongs first in the client's `PATH`, and is a socket directory for it.
///
/// The product gives a session 500 ms to answer a remote command's probe, which a busy disk alone can
/// use up (see `missed_server.rs`). A client can answer one such refusal by giving up, falling back or
/// trying again, so the stub does not pass it on: it repeats the command within the same `ssh`. A
/// session that never answers ends with the client's own limit. The refusals are in the file `missed`.
pub(super) struct StubHost {
    dir: tempfile::TempDir,
}

impl StubHost {
    /// `yinz` is the remote command, with its environment. The relay listens on 127.0.0.1, and
    /// `ssh -G` gives `address` to the host's name.
    pub(super) fn new(yinz: &Command, address: &str) -> Self {
        // Short enough for the client's sockets.
        let dir = tempfile::Builder::new()
            .prefix("yta-")
            .tempdir_in("/tmp")
            .unwrap();
        let host = Self { dir };
        let root = host.root();
        let quote = |text: &std::ffi::OsStr| format!("'{}'", text.to_str().unwrap());

        let mut far = String::from("exec env -i SSH_CONNECTION='127.0.0.1 50000 127.0.0.1 22'");
        for (key, value) in yinz.get_envs() {
            far.push_str(&format!(
                " {}={}",
                key.to_str().unwrap(),
                quote(value.unwrap())
            ));
        }
        far.push_str(&format!(" {}", quote(yinz.get_program())));
        for arg in yinz.get_args() {
            far.push_str(&format!(" {}", quote(arg)));
        }
        fs::create_dir(root.join("far")).unwrap();
        write_warm_script(&root.join("far/yinz"), &format!("{far} \"$@\""));

        fs::write(
            host.forwarder(),
            r#"
import socket, sys, threading
local, remote = sys.argv[1].split(":", 1)
def pump(source, sink):
    try:
        while data := source.recv(65536):
            sink.sendall(data)
        sink.shutdown(socket.SHUT_WR)
    except OSError:
        pass
listener = socket.socket(socket.AF_UNIX)
listener.bind(local)
listener.listen()
while True:
    near = listener.accept()[0]
    far = socket.socket(socket.AF_UNIX)
    far.connect(remote)
    for ends in [(near, far), (far, near)]:
        threading.Thread(target=pump, args=ends, daemon=True).start()
"#,
        )
        .unwrap();
        // As with sshd, the remote command outlives a killed `ssh` and only sees its input end.
        write_warm_script(
            &root.join("ssh"),
            &format!(
                r#"PATH='{root}/far':/usr/bin:/bin
dir='{root}'
printf '%s\n' "$*" >> "$dir/calls"
case " $* " in
  *" -G "*) printf 'hostname {address}\naddressfamily any\n'; exit ;;
  *" -L "*)
    while [ "$1" != -L ]; do shift; done
    exec '{python}' "$dir/forward.py" "$2" ;;
esac
for command; do :; done
case "$command" in
  *"'remote-session'"*) hook=bootstrap ;;
  *"'remote-relay'"*) hook=relay ;;
  *) hook=other ;;
esac
relay() {{ sh -c "$command"; }}
[ ! -e "$dir/$hook" ] || . "$dir/$hook"
# A command that found the session unresponsive has printed and left nothing. It runs again until the
# client gives up and kills this `ssh`.
answered() {{
  while :; do
    errors=$(relay 2>&1 >&4 4>&-)
    status=$?
    case "$errors" in
      *'YINZ_REMOTE_ERROR "unresponsive"'*)
        if kill -0 $$ 2>/dev/null; then
          printf '%s\n' "$errors" >> "$dir/missed"
          continue
        fi ;;
    esac
    [ -z "$errors" ] || printf '%s\n' "$errors" >&2
    return $status
  done
}}
# A background job's own input is /dev/null.
exec 3<&0 4>&1
answered <&3 3<&- &
wait $!"#,
                root = root.display(),
                python = python_executable(),
            ),
        );
        host
    }

    pub(super) fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// The script that serves `-L`, which is an argument of its process.
    pub(super) fn forwarder(&self) -> PathBuf {
        self.root().join("forward.py")
    }

    /// The arguments of every `ssh` so far. A repeated command is one call.
    pub(super) fn calls(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.root().join("calls")).unwrap_or_default();
        calls.lines().map(str::to_owned).collect()
    }

    /// What each `ssh` was for.
    pub(super) fn kinds(&self) -> Vec<&'static str> {
        let kind = |call: &String| match call {
            call if call.contains(" -G ") => "configuration",
            call if call.contains(" -L ") => "forward",
            call if call.contains("'remote-relay'") => "relay",
            call if call.contains("'remote-session'") => "bootstrap",
            _ => "other",
        };
        self.calls().iter().map(kind).collect()
    }

    /// The one-time fingerprint of each attempt's client, which no other process has.
    pub(super) fn fingerprints(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter_map(|call| {
                let (_, rest) = call.split_once("'--client-fingerprint' '")?;
                Some(rest.split_once('\'')?.0.to_owned())
            })
            .collect()
    }

    /// The local ends of tunnels and forwards in `sockets`, which have a socket there in their
    /// arguments.
    pub(super) fn local_ends(sockets: &Path) -> Vec<Pid> {
        processes(|arg| Path::new(arg).starts_with(sockets))
    }
}

impl Drop for StubHost {
    fn drop(&mut self) {
        if let Ok(missed) = fs::read_to_string(self.root().join("missed")) {
            eprintln!("the session missed a probe, and the stub ssh asked again:\n{missed}");
        }
        // A relay whose client was killed would otherwise stay for its idle timeout.
        let fingerprints = self.fingerprints();
        if fingerprints.is_empty() {
            return;
        }
        for relay in processes(|arg| {
            fingerprints
                .iter()
                .any(|fingerprint| arg == fingerprint.as_str())
        }) {
            let _ = nix::sys::signal::kill(relay, nix::sys::signal::Signal::SIGKILL);
        }
    }
}

/// The processes with such an argument.
pub(super) fn processes(matches: impl Fn(&std::ffi::OsStr) -> bool) -> Vec<Pid> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .without_tasks(),
    );
    system
        .processes()
        .iter()
        .filter(|(_, process)| process.cmd().iter().any(|arg| matches(arg)))
        .map(|(pid, _)| Pid::from_raw(pid.as_u32() as i32))
        .collect()
}
