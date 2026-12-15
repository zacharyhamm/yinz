"""A Linux subreaper for one foreground command lineage at a time."""

import ctypes
import os
from pathlib import Path
import select
import signal
import subprocess
import tempfile
import time


def subreaper():
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0):  # PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "Cannot establish Linux child subreaper")


def children():
    pid = os.getpid()
    return [int(child) for child in Path(f"/proc/{pid}/task/{pid}/children").read_text().split()]


def reap_adopted(peers=()):
    for pid in set(children()).difference(peers):
        try:
            os.waitpid(pid, os.WNOHANG)
        except ChildProcessError:
            pass
    return set(children()).difference(peers)


def stop(process, peers=()):
    """Keep the caller's locks until the kernel confirms the lineage is gone."""
    started = time.monotonic()
    reported = False
    while True:
        process.poll()
        remaining = (set(children()).difference(peers) if process.returncode is None
                     else reap_adopted(peers))
        if not remaining:
            return
        elapsed = time.monotonic() - started
        sig = signal.SIGTERM if elapsed < 0.5 else signal.SIGKILL
        try:
            os.killpg(process.pid, sig)
        except ProcessLookupError:
            pass
        for pid in remaining:
            try:
                fd = os.pidfd_open(pid)
            except ProcessLookupError:
                continue
            try:
                if pid in children():
                    signal.pidfd_send_signal(fd, sig)
            except ProcessLookupError:
                pass
            finally:
                os.close(fd)
        if elapsed > 6 and not reported:
            os.write(2, b"Guarded command cleanup is stuck in the kernel; retaining locks\n")
            reported = True
        time.sleep(0.02)


def wait(process, deadline, validate, peers=()):
    timeout = max(0, deadline - time.monotonic())
    fd = None
    try:
        fd = os.pidfd_open(process.pid)
        while process.poll() is None:
            validate()
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(process.args, timeout)
            select.select([fd], [], [], min(0.02, remaining))
        if reap_adopted(peers):
            raise RuntimeError(f"Command left a live descendant: {process.args}")
        validate()
        return process.returncode
    except BaseException:
        stop(process, peers)
        raise
    finally:
        if fd is not None:
            os.close(fd)


def run(args, cwd, env, *, timeout, validate=lambda: None, input_bytes=None, log=None):
    """Use file-backed output so descendants cannot pin output draining."""
    with tempfile.TemporaryFile() as stdin, tempfile.TemporaryFile() as capture, (
        tempfile.TemporaryFile() if log is None else log.open("xb")
    ) as output:
        if input_bytes is not None:
            stdin.write(input_bytes)
            stdin.seek(0)
        validate()
        peers = children()
        process = subprocess.Popen(
            args, cwd=cwd, env=env, stdin=stdin if input_bytes is not None else subprocess.DEVNULL,
            stdout=output, stderr=capture if log is None else subprocess.STDOUT,
            start_new_session=True, close_fds=True,
        )
        try:
            code = wait(process, time.monotonic() + timeout, validate, peers)
        finally:
            if log is not None:
                output.flush()
                os.fsync(output.fileno())
        output.seek(0)
        capture.seek(0)
        return subprocess.CompletedProcess(args, code, output.read() if log is None else b"", capture.read())
