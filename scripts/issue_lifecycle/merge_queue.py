"""Order queued merges and releases so that neighbouring merges can test at once.

Each waiter owns a place: a file in `<common Git directory>/yinz-lifecycle/merge-queue`
whose name sorts by arrival. Its lock lasts as long as its owner, or a command that
inherited the lock, so a killed owner never blocks the queue. A merge publishes the
commit it is testing as its candidate, and the merge behind it rebases onto that.
`takeMergeLock` in extensions/behaviors/release.ts follows the same protocol.

Places decide order only. The repository merge lock and main itself decide what lands.
"""

import fcntl
import json
import os
from pathlib import Path
from typing import NamedTuple


DIRECTORY = "merge-queue"
SUFFIX = ".place"


class Ahead(NamedTuple):
    """Another owner's place. A release never has a candidate."""

    label: str
    worktree: str | None
    candidate: str | None


def alive(path):
    """True while a place's owner, or a command that inherited its lock, is running."""
    try:
        with path.open("rb") as file:
            # Closing the file drops a shared lock that this check obtained.
            fcntl.flock(file, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except BlockingIOError:
        return True
    except FileNotFoundError:
        pass
    return False


def read(path):
    """A place's details, or None once its owner removed it."""
    try:
        return json.loads(path.read_text())
    except FileNotFoundError:
        return None


class Place:
    def __init__(self, fd, path):
        self.fd = fd
        self.path = path
        self.candidate = path.with_suffix(".candidate")

    def ahead(self):
        """The live places before this one, oldest first.

        This needs no lock. Every place ahead was locked before this one existed.
        """
        found = []
        for path in sorted(self.path.parent.glob(f"*{SUFFIX}")):
            if path.name >= self.path.name:
                break
            if not alive(path) or (details := read(path)) is None:
                continue
            try:
                candidate = path.with_suffix(".candidate").read_text()
            except FileNotFoundError:
                candidate = None
            found.append(Ahead(details["label"], details.get("worktree"), candidate))
        return found

    def publish(self, commit):
        """Offer `commit` as the base for the next merge, or withdraw the offer with None."""
        if commit is None:
            self.candidate.unlink(missing_ok=True)
            return
        # Readers hold no lock, so replace the whole file at once.
        temporary = self.candidate.with_suffix(".tmp")
        temporary.write_text(commit)
        os.replace(temporary, self.candidate)

    def leave(self):
        if self.fd is None:
            return
        self.publish(None)
        self.path.unlink(missing_ok=True)
        # Unlock explicitly, or a daemon that inherited the descriptor keeps the place.
        fcntl.flock(self.fd, fcntl.LOCK_UN)
        os.close(self.fd)
        self.fd = None


def dead_places(directory):
    return [path for path in sorted((directory / DIRECTORY).glob(f"*{SUFFIX}")) if not alive(path)]


def abandoned(directory):
    """Remove places whose owners are gone and yield their details. The caller holds the queue lock."""
    for path in dead_places(directory):
        if (details := read(path)) is not None:
            yield details
            path.with_suffix(".candidate").unlink(missing_ok=True)
            path.unlink(missing_ok=True)


def join(directory, details):
    """Take the last place. The caller holds the queue lock and has cleared abandoned places."""
    queue = directory / DIRECTORY
    queue.mkdir(exist_ok=True)
    last = max((int(path.stem) for path in queue.glob(f"*{SUFFIX}")), default=0)
    path = queue / f"{last + 1:012}{SUFFIX}"
    hidden = path.with_suffix(".new")
    fd = os.open(hidden, os.O_CREAT | os.O_TRUNC | os.O_RDWR | os.O_CLOEXEC, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        os.write(fd, json.dumps(details).encode())
        # The place appears complete and already locked.
        os.rename(hidden, path)
    except BaseException:
        os.close(fd)
        raise
    return Place(fd, path)
