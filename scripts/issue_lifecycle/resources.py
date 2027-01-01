"""Cooperative admission for one lifecycle check, merge gate or worker command."""

from contextlib import ExitStack, contextmanager
import fcntl
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import time
import uuid


DIRECTORY = Path(f"/tmp/yinz-lifecycle-resources-{os.getuid()}")
ACTIVE = "YINZ_LIFECYCLE_RESOURCE_ACTIVE"
WEIGHTS = {"development": 250, "merge": 1000}
# Later merges wait for a draining one, so one stuck command must not stop them all.
DRAIN_SECONDS = 1800


def enabled():
    return os.environ.get("YINZ_LIFECYCLE_RESOURCES") != "off" and ACTIVE not in os.environ


def try_lock(fd, mode=fcntl.LOCK_EX):
    try:
        fcntl.flock(fd, mode | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def holders(names):
    """Name up to ten processes holding these locks, including children that outlived their supervisor."""
    found = []
    try:
        pids = sorted(int(name) for name in os.listdir("/proc") if name.isdigit())
    except OSError:
        return found  # No /proc on this platform.
    directory = DIRECTORY.resolve()
    for pid in pids:
        process = Path("/proc", str(pid))
        try:
            for fd in os.listdir(process / "fd"):
                target = Path(os.readlink(process / "fd" / fd))
                # An open file alone proves nothing: waiters and leftover daemons have one too.
                if (target.parent == directory and target.name in names
                        and "\nlock:" in (process / "fdinfo" / fd).read_text()):
                    command = (process / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace")
                    found.append({"lock": target.name, "pid": pid, "command": command.strip()[:200]})
        except OSError:
            continue  # The process exited or belongs to another user.
        if len(found) >= 10:
            break
    return found[:10]


def reserve(kind, stack, check_cancelled):
    DIRECTORY.mkdir(mode=0o700, exist_ok=True)
    directory = os.open(DIRECTORY, os.O_DIRECTORY | os.O_NOFOLLOW)
    stack.callback(os.close, directory)
    info = os.fstat(directory)
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o700:
        raise PermissionError(f"Expected private directory owned by this user: {DIRECTORY}")

    def lock_file(name):
        # Never unlink: that would create two lock domains.
        fd = os.open(name, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600, dir_fd=directory)
        stack.callback(os.close, fd)
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or stat.S_IMODE(info.st_mode) != 0o600 or info.st_nlink != 1):
            raise PermissionError(f"Unsafe resource lock: {DIRECTORY / name}")
        # Locking leaves timestamps alone, so /tmp cleaners would unlink a lock in use.
        os.utime(fd)
        return fd

    waiting = False

    def wait():
        nonlocal waiting
        check_cancelled()
        if not waiting:
            report(resourceClass=kind, phase="waiting")
            waiting = True
        time.sleep(0.05)

    intent = lock_file("merge.lock")
    extra = (lock_file("1.lock"), lock_file("2.lock"))
    if kind == "merge":
        deadline = time.monotonic() + DRAIN_SECONDS
        # Two merges can test at once. The first drains development work, the second has its own slot.
        first, second = lock_file("gate.lock"), lock_file("second-gate.lock")
        while not try_lock(first):
            if try_lock(second):
                return [second]
            if time.monotonic() >= deadline:
                busy = ["gate.lock", "second-gate.lock"]
                report(resourceClass=kind, phase="timeout", busy=busy, holders=holders(busy))
                return []
            wait()
        held, busy = [first], []
        for name, fd in zip(("merge.lock", "1.lock", "2.lock"), (intent, *extra)):
            while not (locked := try_lock(fd)) and time.monotonic() < deadline:
                wait()
            (held if locked else busy).append(fd if locked else name)
        if busy:
            # Scheduling is advisory: run the gate beside the stuck command.
            report(resourceClass=kind, phase="timeout", busy=busy, holders=holders(busy))
        return held

    base = lock_file("0.lock")
    while True:
        if try_lock(base):
            return (base,)
        # Hold shared intent only across admission, never while doing work.
        if try_lock(intent, fcntl.LOCK_SH):
            try:
                for fd in extra:
                    if try_lock(fd):
                        return (fd,)
            finally:
                fcntl.flock(intent, fcntl.LOCK_UN)
        wait()


def manager(*args):
    result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=3)
    if result.returncode:
        raise OSError(result.stderr.strip() or f"{args[0]} exited {result.returncode}")
    return result.stdout.strip()


def prioritize(kind):
    """Move this one-shot supervisor before spawning the command, so setup can never run it twice."""
    if sys.platform != "linux":
        return {}, "unsupported platform"
    try:
        root = manager("systemctl", "--user", "show", "--property=ControlGroup", "--value")
        if not root.startswith("/"):
            return {}, "no systemd user control group"
        directory = Path("/sys/fs/cgroup") / root.lstrip("/")
        controllers = (directory / "cgroup.controllers").read_text().split()
        if not {"cpu", "io"}.intersection(controllers):
            return {}, "neither CPU nor I/O delegated"
        group = f"yinzlifecycle-{kind}.slice"
        scope = f"yinz-{uuid.uuid4()}.scope"
        manager("busctl", "--user", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager", "StartTransientUnit", "ssa(sv)a(sa(sv))",
                scope, "fail", "2", "Slice", "s", group, "PIDs", "au", "1", str(os.getpid()), "0")
        # StartTransientUnit returns a job, not confirmation of migration.
        deadline = time.monotonic() + 2
        while not Path("/proc/self/cgroup").read_text().strip().endswith(f"/{group}/{scope}"):
            if time.monotonic() >= deadline:
                raise OSError("systemd scope did not start")
            time.sleep(0.01)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        return {}, str(error)

    weights = {}
    reasons = []
    for key in ("cpu", "io"):
        if key not in controllers:
            reasons.append(f"{key} not delegated")
            continue
        try:
            manager("systemctl", "--user", "set-property", "--runtime", group, f"{key.upper()}Weight={WEIGHTS[kind]}")
            value = (directory / "yinzlifecycle.slice" / group / f"{key}.weight").read_text()
            weights[key] = int(value.split("\n", 1)[0].removeprefix("default "))
            if weights[key] != WEIGHTS[kind]:
                reasons.append(f"unexpected {key} weight")
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            reasons.append(f"{key}: {error}")
    return weights, ", ".join(reasons) or None


def report(**fields):
    try:
        print(json.dumps({"event": "lifecycle-resources", **fields}), file=sys.stderr, flush=True)
    except (OSError, ValueError):
        pass  # A closed log must not change the result.


@contextmanager
def scheduled(kind, check_cancelled, lock_fds):
    if not enabled():
        yield
        return
    with ExitStack() as stack:
        queued = time.monotonic()
        held = reserve(kind, stack, check_cancelled)
        wait = int((time.monotonic() - queued) * 1000)
        check_cancelled()
        weights, fallback = prioritize(kind)
        check_cancelled()
        details = dict(resourceClass=kind, admissionMs=wait, weights=weights, fallback=fallback,
                       mode="systemd" if weights else "cooperative")
        report(**details, phase="start")
        lock_fds.extend(held)
        os.environ[ACTIVE] = kind
        started = time.monotonic()
        try:
            yield
        finally:
            del os.environ[ACTIVE]
            del lock_fds[len(lock_fds) - len(held):]
            # The command is done. Unlock explicitly, or a daemon it left behind keeps the slots.
            # Only a killed supervisor skips this, leaving them with its running command.
            for fd in held:
                fcntl.flock(fd, fcntl.LOCK_UN)
            report(**details, phase="finish", executionMs=int((time.monotonic() - started) * 1000))
