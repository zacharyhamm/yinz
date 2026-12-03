"""Exercise the actual feature-disabled resume CLI under private runtime paths."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    record = Path(sys.argv[2]).read_bytes()
    with tempfile.TemporaryDirectory(prefix="yinz-no-native-", dir="/tmp") as temporary:
        root = Path(temporary)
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
        private = root / "resume"
        private.mkdir(mode=0o700)
        resume = private / ".yinz-client-resume-native"
        fd = os.open(resume, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as stream:
            stream.write(record)

        def run(*args):
            return subprocess.run(
                [binary, *args], env=env, stdin=subprocess.DEVNULL,
                capture_output=True, start_new_session=True, timeout=10,
            )

        capabilities = run("--update-capabilities")
        assert capabilities.returncode == 0, capabilities.stderr.decode()
        reported = json.loads(capabilities.stdout)
        assert "native_resume_record" not in reported and "native_clipboard_owner" not in reported
        failure = run("--resume-client", resume)
        assert failure.returncode != 0, "feature-disabled CLI accepted a native resume"
        assert b"this build does not support native client resume" in failure.stderr
        assert resume.read_bytes() == record, "feature-disabled CLI changed the resume record"


if __name__ == "__main__":
    main()
