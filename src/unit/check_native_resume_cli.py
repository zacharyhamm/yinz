"""Exercise the shipped native reopen entry under private runtime paths, without a display.

Usage: check_native_resume_cli.py BINARY RECORD CONTRACT_DIR MODE

MODE is `missing` (no session socket), `dead` (a socket file nothing listens on, with
the exited server's resurrection checkpoint left in place) or `historical` (a v1 or v2
record). In every case the entry must refuse without creating, restoring or resurrecting
a session, and must leave the private record and any checkpoint unchanged.
"""
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile


def tree(root):
    """Every path below `root` with its type and mode, to detect any creation."""
    if not root.exists():
        return None
    return sorted(
        (str(path.relative_to(root)), stat.S_IFMT(path.lstat().st_mode), path.lstat().st_mode & 0o7777)
        for path in root.rglob("*")
    )


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    record = Path(sys.argv[2]).read_bytes()
    contract = sys.argv[3]
    mode = sys.argv[4]
    assert mode in ("missing", "dead", "historical"), mode
    with tempfile.TemporaryDirectory(prefix="yinz-native-reopen-", dir="/tmp") as temporary:
        root = Path(temporary)
        # No DISPLAY or WAYLAND_DISPLAY: the error window cannot open, so the refusal
        # reaches stderr, as it does for a reopen launched without a desktop.
        env = {
            "HOME": str(root),
            "TMPDIR": str(root),
            "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_RUNTIME_DIR": str(root / "run"),
            "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_DATA_HOME": str(root / "data"),
            "YINZ_SOCKET_DIR": str(root / "sockets"),
        }
        (root / "run").mkdir(mode=0o700)
        sockets = root / "sockets" / contract
        sockets.mkdir(mode=0o700, parents=True)
        if mode == "dead":
            # A server that exited without removing its socket: connecting is refused.
            dead = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            dead.bind(str(sockets / "active"))
            dead.close()
            # Its checkpoint stays behind, which the ordinary named attach would resurrect.
            checkpoint = root / "cache" / "yinz" / contract / "session_info" / "active"
            checkpoint.mkdir(mode=0o700, parents=True)
            (checkpoint / "session-layout.kdl").write_text("layout {\n    pane\n}\n")
            (checkpoint / "session-metadata.kdl").write_text("")
        private = root / "resume"
        private.mkdir(mode=0o700)
        resume = private / ".yinz-client-resume-native"
        fd = os.open(resume, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as stream:
            stream.write(record)

        def run(*args):
            return subprocess.run(
                [binary, *args], env=env, stdin=subprocess.DEVNULL,
                capture_output=True, start_new_session=True, timeout=30,
            )

        capabilities = run("--update-capabilities")
        assert capabilities.returncode == 0, capabilities.stderr.decode()
        reported = json.loads(capabilities.stdout)
        assert "native_resume_record" not in reported and "native_clipboard_owner" not in reported
        if mode == "dead":
            # The fixture is resurrectable: the shipped listing offers to resurrect it.
            listing = run("list-sessions", "--no-formatting", "--exited")
            assert listing.returncode == 0, listing.stderr.decode()
            listed = listing.stdout.decode(errors="replace")
            assert any(
                line.startswith("active ") and "EXITED - attach to resurrect" in line
                for line in listed.splitlines()
            ), listed
        before = (tree(root / "sockets"), tree(root / "cache"), tree(private))
        failure = run("--resume-client", resume)
        stderr = failure.stderr.decode(errors="replace")
        assert failure.returncode != 0, f"the reopen entry accepted {mode}: {stderr}"
        if mode == "historical":
            assert "native resume v" in stderr and "records cannot be reopened" in stderr, stderr
        else:
            assert 'migrated session "active" is not available' in stderr, stderr
            assert "refusing to create or restore it" in stderr, stderr
            assert str(resume) in stderr, stderr
            assert "yinz terminal -- active" in stderr, stderr
        assert resume.read_bytes() == record, "the refused reopen changed the resume record"
        assert stat.S_IMODE(resume.stat().st_mode) == 0o600
        after = (tree(root / "sockets"), tree(root / "cache"), tree(private))
        assert after == before, f"the refused reopen created state: {before} -> {after}"
        if mode == "dead":
            layout = (checkpoint / "session-layout.kdl").read_text()
            assert layout == "layout {\n    pane\n}\n", f"the checkpoint changed: {layout!r}"

        # Only the unleased entry reads v1, v2 or v3 records. The leased entry accepts only
        # bound v4 records with an attempt entry, so it refuses this one with a typed code and
        # leaves it unchanged.
        leased = run(
            "--resume-client", resume, "--native-entry", "1",
            "--native-expect", "forward", "1", "0" * 64,
        )
        stderr = leased.stderr.decode(errors="replace")
        assert leased.returncode != 0, f"the leased entry accepted {mode}: {stderr}"
        assert "attempt entry is missing" in stderr, stderr
        assert stderr.splitlines()[-1] == "code=entry-missing", stderr
        assert resume.read_bytes() == record, "the leased entry changed the resume record"
        assert sorted(p.name for p in private.iterdir()) == [resume.name]

        support = run("--native-resume-support")
        assert support.returncode == 0, support.stderr.decode()
        assert support.stdout == b'{"record":4,"unleased":[3],"attempt":1,"entry":1}\n'


if __name__ == "__main__":
    main()
