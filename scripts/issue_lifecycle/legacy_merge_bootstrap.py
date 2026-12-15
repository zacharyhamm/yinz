#!/usr/bin/env python3
"""Private, local adapter for one checked legacy lifecycle landing."""

from contextlib import ExitStack
from functools import lru_cache
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid

if __package__:
    from . import git_ops as git, supervision
    from .workspace import agenda_workspace
else:
    # Entry points load their adjacent source, including on first provisioning.
    if __name__ == "__main__":
        sys.pycache_prefix = "/dev/null/legacy-bootstrap"
        sys.dont_write_bytecode = True
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    import git_ops as git
    import supervision
    from workspace import agenda_workspace


PREFIX = "YINZ_LEGACY_BOOTSTRAP_"
PIN = PREFIX + "PIN"
INSPECTION_SECONDS = 900
PREPARED_SECONDS = 30
READ_SECONDS = 30
SOURCES = ("scripts/issue-lifecycle", "scripts/issue_lifecycle", "extensions", "workflows")
ROUTES = ("verify", "merge", "drive")


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def file_digest(path):
    info = path.stat()
    return digest_identity(path, info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)


def stat_identity(info):
    return info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def record_identity(path, *, follow_symlinks=True):
    try:
        return stat_identity(path.stat(follow_symlinks=follow_symlinks))
    except FileNotFoundError:
        return None


def check_record_identities(watched, *, checkout=False):
    kind = "checkout or index" if checkout else "completion evidence"
    for path, expected in watched.items():
        require(record_identity(path, follow_symlinks=not checkout) == expected,
                f"Bootstrap {kind} changed in flight: {path}")


@lru_cache(maxsize=8192)
def digest_identity(path, device, inode, size, modified, changed):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def directory_sync(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def mkdir(path):
    if not path.exists():
        mkdir(path.parent)
        path.mkdir(mode=0o700)
        directory_sync(path.parent)


def read(path):
    with path.open() as file:
        result = json.load(file)
    require(isinstance(result, dict), f"Invalid record {path}")
    return result


def publish(path, value, *, new=False):
    mkdir(path.parent)
    fd, temporary = tempfile.mkstemp(dir=path.parent, prefix=".bootstrap-")
    try:
        with os.fdopen(fd, "w") as file:
            json.dump(value, file, sort_keys=True)
            file.write("\n")
            file.flush()
            os.fsync(file.fileno())
        if new:
            os.link(temporary, path)
        else:
            os.replace(temporary, path)
        directory_sync(path.parent)
    finally:
        Path(temporary).unlink(missing_ok=True)


def require(condition, message):
    if not condition:
        raise git.LifecycleError(message)


def check_environment():
    # The OS user and approved argv are trusted. Child processes get neither
    # routing overrides nor a readable bytecode cache from another checkout.
    env = {key: value for key, value in git.child_environment().items()
           if not key.startswith(("SWAMP_", "AGENDA_", "PYTHON", "GIT_", PREFIX))}
    for key in ("GIT_CONFIG_NOSYSTEM", "GIT_CONFIG_GLOBAL", "GIT_TEMPLATE_DIR"):
        if key in os.environ:
            env[key] = os.environ[key]
    for key in ("HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"):
        env.pop(key, None)
    env["GIT_NO_REPLACE_OBJECTS"] = "1"
    return env


def trusted_environment():
    env = {key: value for key, value in git.child_environment().items()
           if not key.startswith(("SWAMP_", "AGENDA_", "PYTHON", "GIT_", PREFIX))}
    for key in ("GIT_CONFIG_NOSYSTEM", "GIT_CONFIG_GLOBAL", "GIT_TEMPLATE_DIR"):
        if key in os.environ:
            env[key] = os.environ[key]
    env.update(GIT_NO_REPLACE_OBJECTS="1", GIT_EDITOR="/usr/bin/true",
               GIT_SEQUENCE_EDITOR="/usr/bin/true", SWAMP_NO_INBOX_NOTICE="1",
               SWAMP_NO_TELEMETRY="1", SWAMP_NO_UPDATE_CHECK="1")
    return env


def tool_identity(name):
    path = shutil.which(name)
    require(path, f"Required executable is missing: {name}")
    path = Path(path).absolute()
    return {"path": str(path), "resolved": str(path.resolve(strict=True)),
            "sha256": file_digest(path)}


def local_config(control):
    files = (".swamp.yaml", ".yinz/issue-lifecycle.json")
    return {name: file_digest(control / name) if (control / name).is_file() else None for name in files}


def swamp_routes(root):
    return {
        "SWAMP_EXTENSIONS_DIR": str(root / "extensions"),
        "SWAMP_BEHAVIORS_DIR": str(root / "extensions/behaviors"),
        "SWAMP_WORKFLOWS_DIR": str(root / "bootstrap-workflows"),
    }


def swamp_dependency_inputs():
    # The installed Swamp executable uses its embedded Deno and local npm cache.
    home = Path(os.environ["HOME"]) / ".swamp"
    deno = home / "deno/deno"
    package = home / "deno-cache/npm/registry.npmjs.org/zod/4.6.7"
    require(deno.is_file() and os.access(deno, os.X_OK) and (package / "package.json").is_file(),
            "Pinned Swamp requires its installed embedded Deno and cached Zod 4.6.7")
    inputs = [deno, package / "package.json", *package.rglob("*.js"), *package.rglob("*.cjs")]
    return {str(path): file_digest(path) for path in inputs}


def verify_pin(path, *, routes=True):
    require(path.is_absolute() and path.resolve(strict=True) == path,
            "Bootstrap manifest path must be canonical")
    pin = read(path)
    binding = pin.get("digest")
    body = {key: value for key, value in pin.items() if key != "digest"}
    require(binding == digest(body), "Bootstrap manifest digest changed")
    require(stat.S_IMODE(path.parent.stat().st_mode) == 0o500, "Bootstrap bundle must be private and read-only")
    root = path.parent
    expected = set(pin["files"]) | {path.name}
    found = {str(file.relative_to(root)) for file in root.rglob("*") if not file.is_dir()}
    require(found == expected, "Bootstrap bundle file set changed")
    for name, identity in pin["files"].items():
        file = root / name
        require(not file.is_symlink() and [stat.S_IMODE(file.stat().st_mode), file_digest(file)] == identity,
                f"Bootstrap source changed: {file}")
    for name, identity in pin["tools"].items():
        current = tool_identity(name) if routes else {
            **identity, "resolved": str(Path(identity["path"]).resolve(strict=True)),
            "sha256": file_digest(Path(identity["path"])),
        }
        require(current == identity, f"Bootstrap executable changed: {name}")
    control = Path(pin["control"])
    require(local_config(control) == pin["config"], "Canonical lifecycle or Swamp configuration changed")
    require(swamp_dependency_inputs() == pin["swampDependencies"], "Pinned Swamp dependency inputs changed")
    require(environment_roots() == pin["environment"], "Bootstrap data or cache route changed")
    if routes:
        require(all(os.environ.get(name) == path for name, path in swamp_routes(root).items()),
                "Bootstrap workflow or extension route changed")
    return pin


def environment_roots():
    env = trusted_environment()
    return {key: str(Path(env[key]).resolve()) for key in (
        "HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "DENO_DIR"
    ) if env.get(key)}


def raw_git(path, *args, env=None, check=True):
    result = supervision.run(
        ["git", "-C", str(path), *args], path, trusted_environment() if env is None else env,
        timeout=READ_SECONDS, validate=git.check_cancelled,
    )
    if check:
        require(result.returncode == 0, f"git {' '.join(args)}: {result.stderr.decode(errors='replace').strip()}")
    return result


def oid(path, ref):
    return raw_git(path, "rev-parse", "--verify", ref).stdout.decode().strip()


def no_replacements(repo):
    require(not raw_git(repo, "for-each-ref", "refs/replace/").stdout,
            "Bootstrap refuses Git replacement refs")


def exact_checkout(path, expected, *, staged=False, watched=None):
    """Compare stored tree, index and filesystem without trusting Git stat data."""
    if watched is not None:
        index_path = Path(os.fsdecode(raw_git(path, "rev-parse", "--path-format=absolute", "--git-path", "index")
                                      .stdout.removesuffix(b"\n")))
        for entry in (index_path, index_path.resolve(strict=True), path):
            watched[entry] = stat_identity(entry.lstat())
    for key in ("core.sparseCheckout", "index.sparse"):
        value = raw_git(path, "config", "--type=bool", "--get", key, check=False)
        require(value.returncode == 1 or (value.returncode == 0 and value.stdout == b"false\n"),
                f"Bootstrap refuses {key} at {path}")
    require(raw_git(path, "diff", "--cached", "--ita-invisible-in-index", "--quiet", expected, "--",
                    check=False).returncode == 0, f"Index differs from {expected} at {path}")
    tree = {}
    for entry in raw_git(path, "ls-tree", "-rz", "--full-tree", expected).stdout.split(b"\0")[:-1]:
        fields, name = entry.split(b"\t", 1)
        mode, kind, blob = fields.split()
        require(kind == b"blob" and mode in (b"100644", b"100755", b"120000"),
                f"Unsupported tracked tree entry {name!r}")
        tree[name] = (mode, blob)
    index = {}
    for entry in raw_git(path, "ls-files", "-v", "--stage", "--sparse", "-z").stdout.split(b"\0")[:-1]:
        fields, name = entry.split(b"\t", 1)
        flag, mode, blob, stage = fields.split()
        require(flag == b"H" and stage == b"0" and name not in index,
                f"Masked or non-stage-zero index entry {name!r} at {path}")
        index[name] = (mode, blob)
    require(index == tree, f"Complete index differs from {expected} at {path}")
    algorithm = raw_git(path, "rev-parse", "--show-object-format").stdout.decode().strip()
    require(algorithm in ("sha1", "sha256"), "Unsupported Git object format")
    checked_dirs = set()
    for name, (mode, blob) in tree.items():
        child = path / os.fsdecode(name)
        for parent in child.parents:
            if parent == path or parent in checked_dirs:
                break
            info = parent.lstat()
            require(stat.S_ISDIR(info.st_mode), f"Invalid tracked parent directory: {parent}")
            if watched is not None:
                watched[parent] = stat_identity(info)
            checked_dirs.add(parent)
        info = child.lstat()
        if watched is not None:
            watched[child] = stat_identity(info)
        if mode == b"120000":
            require(stat.S_ISLNK(info.st_mode), f"Tracked symlink differs: {child}")
            contents = os.fsencode(os.readlink(child))
            actual = hashlib.new(algorithm, b"blob %d\0" % len(contents) + contents)
        else:
            require(stat.S_ISREG(info.st_mode) and bool(info.st_mode & stat.S_IXUSR) == (mode == b"100755"),
                    f"Tracked type or executable mode differs: {child}")
            actual = hashlib.new(algorithm, b"blob %d\0" % info.st_size)
            with child.open("rb") as file:
                while chunk := file.read(1024 * 1024):
                    actual.update(chunk)
        require(actual.hexdigest().encode() == blob, f"Tracked bytes differ: {child}")
    if staged:
        require(not git.unfinished_operation(path)
                and not raw_git(path, "ls-files", "--others", "--exclude-standard", "-z").stdout,
                f"Untracked files or unfinished Git operation at {path}")
    else:
        git.clean(path, optional_locks=watched is None)
    if watched is not None:
        # Git freshens the content-addressed shared index when reading it.
        shared = raw_git(path, "rev-parse", "--path-format=absolute", "--shared-index-path").stdout.removesuffix(b"\n")
        if shared:
            shared_path = Path(os.fsdecode(shared))
            watched[shared_path] = stat_identity(shared_path.lstat())


def direct_main(repo, expected=None):
    require(raw_git(repo, "symbolic-ref", "-q", "refs/heads/main", check=False).returncode == 1,
            "Bootstrap requires a direct refs/heads/main")
    current = oid(repo, "refs/heads/main")
    require(expected is None or current == expected, f"Local main changed: expected {expected}, found {current}")
    require(raw_git(repo, "symbolic-ref", "-q", "HEAD").stdout.strip() == b"refs/heads/main",
            "The canonical checkout must be on main")
    return current


def issue_identity(repo, worktree, branch, expected):
    require(worktree != repo and git.canonical_repo(str(worktree)) == (worktree, git.canonical_repo(str(repo))[1]),
            "Bootstrap issue worktree registration changed")
    require(raw_git(worktree, "symbolic-ref", "-q", "HEAD").stdout.strip() == os.fsencode(f"refs/heads/{branch}")
            and oid(worktree, "HEAD") == expected, "Bootstrap issue branch or HEAD changed")


def issue_view(repo, worktree, branch, expected, *, watched=None):
    issue_identity(repo, worktree, branch, expected)
    git.isolated_target(worktree)
    exact_checkout(worktree, expected, watched=watched)


def platform(repo, common, worktree):
    require(sys.platform == "linux" and os.uname().machine == "x86_64"
            and tuple(map(int, os.uname().release.split(".")[:2])) >= (5, 8)
            and sys.version_info[:2] == (3, 12), "Bootstrap requires qualified Linux x86_64 and Python 3.12")
    require(raw_git(repo, "--version").stdout.strip() == b"git version 2.43.0", "Bootstrap requires Git 2.43.0")
    ref_storage = raw_git(repo, "config", "--get", "extensions.refStorage", check=False)
    require(ref_storage.returncode == 1 or ref_storage.stdout.strip() == b"files",
            "Bootstrap requires Git files refs")
    paths = [repo, common, common / "objects", worktree]
    for checkout in (repo, worktree):
        for name in ("index", "HEAD"):
            paths.append(Path(raw_git(checkout, "rev-parse", "--path-format=absolute", "--git-path", name)
                              .stdout.decode().strip()))
    require(not (common / "objects/info/alternates").exists()
            and not (common / "objects/info/http-alternates").exists(), "Bootstrap refuses alternate Git object stores")
    device = repo.stat().st_dev
    for path in paths:
        mount = supervision.run(["/usr/bin/findmnt", "-n", "-o", "FSTYPE", "-T", str(path.resolve(strict=True))],
                                repo, trusted_environment(), timeout=READ_SECONDS, validate=git.check_cancelled)
        require(mount.returncode == 0 and mount.stdout.strip() == b"ext4" and path.stat().st_dev == device,
                f"Bootstrap requires Git and checkout storage on one ext4 device: {path}")
    require(hasattr(ctypes.CDLL(None), "syncfs"), "Linux syncfs is unavailable")
    return device


def sync_git(repo, device):
    fd = os.open(repo, os.O_DIRECTORY | os.O_RDONLY)
    try:
        require(os.fstat(fd).st_dev == device, "Pinned Git filesystem changed")
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.syncfs(fd) != 0:
            raise OSError(ctypes.get_errno(), "Git filesystem durability barrier failed")
    finally:
        os.close(fd)


def run_argv(argv, worktree, log, timeout):
    env = check_environment()
    try:
        with tempfile.TemporaryDirectory(prefix="bytecode-", dir=log.parent) as cache:
            # -B alone still consumes stale timestamp bytecode from the checkout.
            env.update(PYTHONPYCACHEPREFIX=cache, PYTHONDONTWRITEBYTECODE="1")
            result = supervision.run(argv, worktree, env, timeout=timeout, log=log, validate=git.check_cancelled)
    finally:
        directory_sync(log.parent)
    return result.returncode


def setup_bundle(args):
    control = args.control.resolve(strict=True)
    args.bundle = args.bundle.parent.resolve(strict=True) / args.bundle.name
    require(not args.bundle.exists() and not args.bundle.is_relative_to(control),
            "Use a new bundle directory outside the checkouts")
    require(re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,63}", args.workspace) and 0 < args.item < 2**53
            and args.waiver.strip() == args.waiver and args.waiver, "Invalid issue or literal waiver")
    no_replacements(control)
    require(oid(control, args.source + "^{commit}") == args.source, "Provide the full reviewed source commit")
    common = git.canonical_repo(str(control))[1]
    for entry in git.registered_worktrees(control):
        require(not args.bundle.is_relative_to(Path(entry["worktree"])), "Bundle must be outside Git worktrees")
    require(all(Path(directory).is_absolute() for directory in os.get_exec_path()),
            "Bootstrap tool search requires absolute PATH entries")
    tools = {name: tool_identity(name) for name in ("git", "swamp", "agenda", "python3.12", "/bin/sh", "/usr/bin/findmnt")}
    dependency_inputs = swamp_dependency_inputs()
    require((control / ".swamp.yaml").is_file(), "Bootstrap requires the canonical Swamp checkout")
    args.bundle.mkdir(mode=0o700)
    archive = raw_git(control, "archive", args.source, "--", *SOURCES).stdout
    with tempfile.TemporaryFile() as file:
        file.write(archive)
        file.seek(0)
        with tarfile.open(fileobj=file) as tar:
            members = tar.getmembers()
            require(all(member.isfile() or member.isdir() for member in members), "Bundle contains nonregular sources")
            tar.extractall(args.bundle, members, filter="data")
    root = args.bundle.resolve()
    stored = raw_git(control, "ls-tree", "-rz", "--full-tree", args.source, "--", *SOURCES).stdout
    algorithm = raw_git(control, "rev-parse", "--show-object-format").stdout.decode().strip()
    expected = set()
    for entry in stored.split(b"\0")[:-1]:
        header, name = entry.split(b"\t", 1)
        mode, kind, blob = header.split()
        file = root / os.fsdecode(name)
        require(kind == b"blob" and mode in (b"100644", b"100755") and file.is_file(),
                f"Missing or unsupported pinned blob: {name!r}")
        contents = file.read_bytes()
        actual = hashlib.new(algorithm, b"blob %d\0" % len(contents) + contents).hexdigest()
        require(actual.encode() == blob and bool(file.stat().st_mode & stat.S_IXUSR) == (mode == b"100755"),
                f"Archived source differs from the reviewed Git blob: {name!r}")
        expected.add(file)
    require(expected == {file for file in root.rglob("*") if file.is_file()},
            "Archived pin set differs from reviewed sources")
    workflows = root / "bootstrap-workflows"
    workflows.mkdir()
    nonce = uuid.uuid4()
    router = root / "extensions/behaviors/_lib/bootstrap_dispatch.ts"
    anchor = 'const sourceIdentity = "";'
    content = router.read_text()
    require(content.count(anchor) == 1, "Pinned behavior source has no unique bootstrap identity anchor")
    router.write_text(content.replace(anchor, f'const sourceIdentity = "{nonce.hex}";'))
    routes = {}
    for kind in ROUTES:
        original = f"yinz-issue-{kind}"
        name = f"{original}-bootstrap-{nonce.hex}"
        workflow_id = str(uuid.uuid5(nonce, kind))
        routes[kind] = {"name": name, "id": workflow_id}
        path = root / "workflows" / f"workflow-{original}.yaml"
        content = re.sub(r"^id: .*", f"id: {workflow_id}", path.read_text(), count=1, flags=re.M)
        content = re.sub(r"^name: .*", f"name: {name}", content, count=1, flags=re.M)
        (workflows / f"workflow-{name}.yaml").write_text(content)
    files = {}
    manifest = root / "manifest.json"
    for file in root.rglob("*"):
        if file.is_file():
            mode = 0o500 if file.stat().st_mode & stat.S_IXUSR else 0o400
            file.chmod(mode)
            files[str(file.relative_to(root))] = [mode, file_digest(file)]
    pin = {"control": str(control), "common": str(common), "source": args.source,
           "workspace": args.workspace, "item": args.item, "waiver": args.waiver,
           "files": files, "tools": tools, "workflows": routes, "sourceIdentity": nonce.hex,
           "config": local_config(control), "swampDependencies": dependency_inputs,
           "environment": environment_roots()}
    publish(manifest, {**pin, "digest": digest(pin)}, new=True)
    manifest.chmod(0o400)
    for directory in sorted((p for p in root.rglob("*") if p.is_dir()), reverse=True):
        directory.chmod(0o500)
        directory_sync(directory)
    root.chmod(0o500)
    directory_sync(root)
    directory_sync(root.parent)
    print(manifest)


def dispatch(manifest, arguments):
    pin = verify_pin(manifest, routes=False)
    env = trusted_environment()
    root = manifest.parent
    env.update(swamp_routes(root))
    env[PIN] = str(manifest)
    # Only the pinned launcher and its pinned imports may route the workflow.
    launcher = root / "scripts/issue-lifecycle"
    python = pin["tools"]["python3.12"]["path"]
    os.execve(python, [python, "-I", "-B", "-c",
                       "import sys,runpy; p=sys.argv.pop(1); sys.path.insert(0,p.rsplit('/',1)[0]); runpy.run_path(p,run_name='__main__')",
                       str(launcher), "--control", pin["control"], *arguments], env)


def hooks(repo):
    result = {}
    for name in ("reference-transaction", "post-merge"):
        path = Path(os.fsdecode(raw_git(repo, "rev-parse", "--git-path", f"hooks/{name}").stdout.rstrip(b"\n")))
        path = path if path.is_absolute() else repo / path
        result[name] = {"path": str(path), "sha256": file_digest(path)} if path.is_file() and os.access(path, os.X_OK) else None
    return result


def reference_hook(phase):
    hook_config = read(Path(os.environ[PREFIX + "HOOK_CONFIG"]))
    evidence = hook_config["transaction"]
    actual = sys.stdin.buffer.read()
    # The files backend also reports the checked-out HEAD alias for main.
    expected = ("{baseCommit} {rebasedCommit} refs/heads/main\n"
                "{baseCommit} {rebasedCommit} HEAD\n").format(**evidence).encode()
    journal = Path(hook_config["journal"])
    require(phase in ("prepared", "committed", "aborted") and actual == expected,
            f"Unexpected reference-transaction event {phase}: {actual!r}")
    original = hook_config["hook"]
    status = 0
    if original:
        path = Path(original["path"])
        require(file_digest(path) == original["sha256"], "Effective Git hook changed")
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        config = hook_config["gitConfigParameters"]
        if config is None:
            env.pop("GIT_CONFIG_PARAMETERS", None)
        else:
            env["GIT_CONFIG_PARAMETERS"] = config
        status = subprocess.run([str(path), phase], input=actual, stdout=sys.stderr, env=env).returncode
    if phase == "prepared" and status:
        publish(journal / "rejected.json", {**evidence, "phase": phase, "exitCode": status}, new=True)
    elif status == 0:
        publish(journal / f"{phase}.json", evidence, new=True)
    return status


def bootstrap_owners(directory, key):
    return [owner for owner in git.read_owners(directory)
            if owner["issueKey"] == key and "bootstrapAttemptId" in owner]


def bootstrap_status(directory, key, manifest):
    owners = bootstrap_owners(directory, key)
    if not owners:
        return {"status": "unreserved"}
    require(len(owners) == 1, "Conflicting bootstrap reservations")
    owner = owners[0]
    attempt = git.attempt_path(directory, {"attemptId": owner["bootstrapAttemptId"]}, create=False)
    records = directory / "bootstrap" / attempt.stem
    result = {"status": "reserved", "pin": str(manifest), "records": str(records), **owner}
    diagnostics = records / "diagnostics.json"
    if diagnostics.is_file():
        result.update(read(diagnostics))
    return result


class Guard:
    def __init__(self, manifest, request, locks):
        require(Path(__file__).resolve() == manifest.parent / "scripts/issue_lifecycle/legacy_merge_bootstrap.py",
                "Waiter must execute the pinned bootstrap source")
        self.manifest = manifest
        self.pin = verify_pin(manifest)
        self.repo = Path(self.pin["control"])
        self.common = Path(self.pin["common"])
        self.directory = self.common / "yinz-lifecycle"
        self.key = f'{self.pin["workspace"]}/{self.pin["item"]}'
        self.locks = locks
        self.merge_locked = False
        self.deadline = None
        self.check_pin(request)
        require(git.canonical_repo(str(self.repo)) == (self.repo, self.common), "Bootstrap Git root changed")
        self.model = git.text_field(request, "modelId")

    def check_pin(self, request=None):
        require(verify_pin(self.manifest) == self.pin, "Bootstrap manifest changed during dispatch")
        if request is not None:
            require(request.get("repoPath") == str(self.repo)
                    and (request.get("workspace"), request.get("itemId")) == (self.pin["workspace"], self.pin["item"]),
                    "Bootstrap issue or control checkout mismatch")
        no_replacements(self.repo)

    def lock_issue(self):
        name = hashlib.sha256(self.key.encode()).hexdigest()
        (self.directory / "issues").mkdir(parents=True, exist_ok=True)
        self.locks.enter_context(git.merge_lock(self.common, name=f"issues/{name}", label="issue"))

    def merge_lock(self):
        if not self.merge_locked:
            self.locks.enter_context(git.merge_lock(self.common))
            self.merge_locked = True

    def owner(self):
        return bootstrap_owners(self.directory, self.key)

    def owns_entry(self, binding):
        return self.owner() == [{"issueKey": self.key, "worktree": binding["worktree"],
                                 "branch": binding["expectedBranch"], "bootstrapAttemptId": binding["attemptId"]}]

    def attempt_directory(self, attempt):
        path = git.attempt_path(self.directory, {"attemptId": attempt}, create=False)
        return self.directory / "bootstrap" / path.stem

    def binding(self, request):
        fields = ("attemptId", "issueKey", "issueDigest", "agendaWorkspace", "agendaItemId", "worktree",
                  "expectedBranch", "expectedHead", "skipCiRequest", "generation", "planVersion",
                  "mergeRequest", "verificationId", "checks")
        binding = {key: request[key] for key in fields}
        require((binding["issueKey"], binding["agendaWorkspace"], binding["agendaItemId"], binding["skipCiRequest"])
                == (self.key, self.pin["workspace"], self.pin["item"], self.pin["waiver"]),
                "Bootstrap issue identity or literal waiver changed")
        require(binding["expectedHead"] == self.pin["source"], "Bootstrap source and reviewed commit differ")
        require(binding["checks"] and len({check["id"] for check in binding["checks"]}) == len(binding["checks"])
                and all(re.fullmatch(r"[a-zA-Z0-9_-]+", check["id"]) and check["command"]
                        and all(isinstance(arg, str) and "\x00" not in arg for arg in check["command"])
                        for check in binding["checks"]), "Invalid bootstrap check list")
        return {**binding, "pin": self.pin["digest"], "modelId": self.model}

    def reserve(self, request):
        binding = self.binding(request)
        self.merge_lock()
        attempt = binding["attemptId"]
        records = self.attempt_directory(attempt)
        legacy = git.attempt_path(self.directory, binding, create=False)
        worktree = Path(binding["worktree"])
        owner = {"issueKey": self.key, "worktree": str(worktree), "branch": binding["expectedBranch"]}
        with git.merge_lock(self.common, READ_SECONDS, name="worktree-ownership", label="worktree ownership"):
            owners = git.read_owners(self.directory)
            require(not self.owner() and owners.count(owner) == 1 and not legacy.exists() and not records.exists(),
                    "Bootstrap owner or attempt is already reserved or unprepared")
            for prior in legacy.parent.glob("*.json"):
                prior_value = read(prior)
                require(prior_value.get("status") not in ("merged", "verified")
                        or (prior_value.get("issueKey"), prior_value.get("originalCommit"))
                        != (self.key, binding["expectedHead"]), f"Existing reusable receipt: {prior}")
            self.check_pin()
            self.check_issue(binding)
            self.check_views(binding, binding["expectedHead"], direct_main(self.repo))
            platform(self.repo, self.common, worktree)
            directory_sync(self.common)
            owners[owners.index(owner)] = {**owner, "bootstrapAttemptId": attempt}
            publish(self.directory / "worktree-owners.json", {"owners": owners})
            publish(records / "entry.json", {"binding": binding, "spent": False}, new=True)
            publish(legacy, {"status": "bootstrap", "attemptId": attempt, "issueKey": self.key}, new=True)
            raw_git(self.repo, "worktree", "lock", "--reason", f"Legacy bootstrap {attempt}", "--", str(worktree))
            directory_sync(Path(raw_git(worktree, "rev-parse", "--absolute-git-dir").stdout.decode().strip()))
        return self.status()

    def status(self):
        return bootstrap_status(self.directory, self.key, self.manifest)

    def entry(self, attempt):
        records = self.attempt_directory(attempt)
        proof = read(records / "entry.json")
        binding = proof["binding"]
        marker = git.attempt_path(self.directory, binding, create=False)
        require(self.owns_entry(binding) and binding["attemptId"] == attempt and binding["modelId"] == self.model
                and binding["pin"] == self.pin["digest"] and read(marker) ==
                {"status": "bootstrap", "attemptId": attempt, "issueKey": self.key}
                and type(proof["spent"]) is bool, "Incomplete or displaced bootstrap reservation")
        registered = [entry for entry in git.registered_worktrees(self.repo)
                      if entry["worktree"] == binding["worktree"]]
        require(len(registered) == 1 and registered[0].get("branch") == "refs/heads/" + binding["expectedBranch"]
                and registered[0].get("locked") == f"Legacy bootstrap {attempt}", "Native worktree lock changed")
        return records, proof

    def check_issue(self, binding, *, allow_done=False):
        if not allow_done:
            git.check_issue(binding, self.repo)
            return
        workspace = binding["agendaWorkspace"]
        item_id = binding["agendaItemId"]
        agenda_workspace(self.repo, workspace, run=lambda args: git.command(args, self.repo)[1])
        item = json.loads(git.command(["agenda", "--workspace", workspace, "--json",
                                      "item", "show", str(item_id)], self.repo)[1])["item"]
        require(item["id"] == item_id and item["kind"] == "task" and not item["blocked"]
                and item["discarded_at"] is None and item["status"] in ("pending", "in-progress", "waiting", "done")
                and item["completed"] is (item["status"] == "done")
                and git.digest_issue(workspace, item) == binding["issueDigest"], "Bootstrap Agenda item changed")
        return item["status"]

    def check_views(self, binding, candidate, base, *, staged=False):
        no_replacements(self.repo)
        direct_main(self.repo, base)
        exact_checkout(self.repo, candidate if staged else base, staged=staged)
        issue_view(self.repo, Path(binding["worktree"]), binding["expectedBranch"], candidate)

    def check_request(self, request):
        self.check_pin()
        worktree = Path(git.text_field(request, "worktree"))
        require(request["expectedHead"] == self.pin["source"], "Bootstrap verification commit differs from the pin")
        issue_view(self.repo, worktree, request["expectedBranch"], request["expectedHead"])
        exact_checkout(self.repo, direct_main(self.repo))
        if request["action"] == "bootstrap-view":
            platform(self.repo, self.common, worktree)
            return {"pin": self.pin["digest"], "waiver": self.pin["waiver"]}
        path = self.directory / "bootstrap-verifications" / str(uuid.uuid4())
        mkdir(path)
        log = path / "check.log"
        started = time.monotonic()
        outcome = {}
        try:
            code = run_argv(request["argv"], worktree, log, git.CHECK_TIMEOUT_SECONDS)
        except subprocess.TimeoutExpired:
            code = None
            outcome["timedOut"] = True
        duration = int((time.monotonic() - started) * 1000)
        self.check_pin()
        issue_view(self.repo, worktree, request["expectedBranch"], request["expectedHead"])
        exact_checkout(self.repo, direct_main(self.repo))
        return {**outcome, "exitCode": code, "durationMs": duration,
                "worktreeUnchanged": True, "bootstrapLog": str(log)}

    def integrate(self, request):
        binding = self.binding(request)
        attempt = binding["attemptId"]
        self.merge_lock()
        self.check_pin()
        records, proof = self.entry(attempt)
        require(proof["binding"] == binding, "Published bootstrap intent differs from the reservation")
        receipt = records / "receipt.json"
        if proof["spent"]:
            return self.receipt(attempt, finalize=True)
        journal = records / "journal"
        require(not receipt.exists() and not journal.exists(), "Bootstrap first-entry proof conflicts with existing evidence")
        self.check_issue(binding)
        base = direct_main(self.repo)
        original = binding["expectedHead"]
        self.check_views(binding, original, base)
        worktree = Path(binding["worktree"])
        device = platform(self.repo, self.common, worktree)
        effective_hooks = hooks(self.repo)
        publish(records / "entry.json", {**proof, "spent": True})
        candidate = None
        stage = "rebase"
        try:
            raw_git(worktree, "rebase", "--no-autostash", base)
            candidate = oid(worktree, "HEAD")
            require(candidate != base and raw_git(self.repo, "merge-base", "--is-ancestor", base, candidate,
                                                   check=False).returncode == 0, "Invalid rebased candidate")
            results = []
            bindings = {"attemptId": attempt, "baseCommit": base, "rebasedCommit": candidate,
                        "bindingDigest": digest(binding)}
            tree = oid(worktree, candidate + "^{tree}")
            stage = "scoped-checks"
            mkdir(records / "checks")
            for check in binding["checks"]:
                self.check_pin()
                self.check_views(binding, candidate, base)
                log = records / "checks" / (check["id"] + ".log")
                started = time.monotonic()
                code = run_argv(check["command"], worktree, log, git.CHECK_TIMEOUT_SECONDS)
                outcome = {**bindings, "id": check["id"], "argv": check["command"], "cwd": str(worktree),
                           "exitCode": code, "durationMs": int((time.monotonic() - started) * 1000),
                           "log": str(log), "logDigest": file_digest(log)}
                self.check_pin()
                self.check_views(binding, candidate, base)
                publish(log.with_suffix(".json"), outcome, new=True)
                require(code == 0, f"Scoped check {check['id']} failed ({code}); log: {log}")
                results.append(outcome)
            record = {**bindings, "tree": tree, "issueKey": self.key, "issueDigest": binding["issueDigest"],
                      "originalCommit": original, "worktree": str(worktree), "branch": binding["expectedBranch"],
                      "status": "verified", "checks": results, "bootstrapPin": self.pin["digest"],
                      "ci": {"status": "skipped", "command": git.CI_COMMAND, "request": self.pin["waiver"]}}
            publish(receipt, record, new=True)
            stage = "inspection"
            self.inspect_checkpoint(records, bindings, binding, record)
            stage = "preparing-reference"
            self.check_pin()
            self.check_issue(binding)
            self.check_views(binding, candidate, base)
            self.entry(attempt)
            require(hooks(self.repo) == effective_hooks and oid(worktree, "HEAD^{tree}") == tree,
                    "Candidate tree or effective hooks changed")
            raw_git(self.repo, "update-ref", "ORIG_HEAD", base)
            raw_git(self.repo, "read-tree", "-m", "-u", base, candidate)
            self.check_views(binding, candidate, base, staged=True)
            stage = "reference-transaction"
            self.transaction(records, bindings, binding, effective_hooks)
            stage = "post-merge"
            self.check_pin()
            direct_main(self.repo, candidate)
            hook = effective_hooks["post-merge"]
            require(hooks(self.repo) == effective_hooks, "Effective hooks changed before post-merge")
            if hook:
                post = supervision.run([hook["path"], "0"], self.repo, trusted_environment(),
                                       timeout=READ_SECONDS, validate=git.check_cancelled)
                require(post.returncode == 0, f"post-merge hook failed: {post.stderr.decode(errors='replace')}")
            self.check_views(binding, candidate, candidate)
            self.check_issue(binding)
            self.check_pin()
            stage = "durability"
            sync_git(self.repo, device)
            git.check_cancelled()
            publish(records / "checkout.json", {**bindings, "tree": tree, "filesystem": device,
                                                "syncfs": "completed"}, new=True)
            return self.receipt(attempt, finalize=True)
        except BaseException as error:
            publish(records / "diagnostics.json", {"stage": stage, "baseCommit": base, "candidate": candidate,
                                                   "failure": str(error) or type(error).__name__,
                                                   "worktree": str(worktree), "logs": str(records / "checks"),
                                                   "observed": self.failure_view(records, worktree)})
            raise git.LifecycleError(f"Bootstrap {attempt} blocked at {stage}; retained {worktree}; "
                                     f"records and logs: {records}; {error}") from error

    def failure_view(self, records, worktree):
        # The supervised operation has stopped. These read-only probes remain
        # bounded when the dispatch channel itself has already closed.
        observed = {}
        for key, path, args in (
            ("main", self.repo, ["rev-parse", "--verify", "refs/heads/main"]),
            ("issueHead", worktree, ["rev-parse", "--verify", "HEAD"]),
            ("mainStatus", self.repo, ["--no-optional-locks", "status", "--porcelain", "--untracked-files=all"]),
            ("issueStatus", worktree, ["--no-optional-locks", "status", "--porcelain", "--untracked-files=all"]),
        ):
            try:
                result = supervision.run(["git", *args], path, trusted_environment(), timeout=2)
                observed[key] = {"exitCode": result.returncode, "output": result.stdout.decode(errors="replace")}
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                observed[key] = {"error": str(error)}
        observed["journal"] = sorted(path.name for path in (records / "journal").glob("*.json"))
        return observed

    def inspect_checkpoint(self, records, bindings, binding, receipt):
        inspection = {**bindings, "nonce": str(uuid.uuid4()), "expires": time.time() + INSPECTION_SECONDS,
                      "pin": self.pin["digest"], "issueDigest": binding["issueDigest"],
                      "worktree": binding["worktree"], "tree": receipt["tree"], "checks": receipt["checks"]}
        path = records / "inspection.json"
        response = records / "inspection-response.json"
        publish(path, inspection, new=True)
        message = f"Bootstrap inspection required: {path}"
        if git._scoped_command is not None:
            print(json.dumps({"notice": message}), flush=True)
        else:
            print(message, file=sys.stderr, flush=True)
        while not response.exists():
            git.check_cancelled()
            require(time.time() < inspection["expires"], f"Bootstrap inspection expired: {path}")
            time.sleep(0.05)
        require(time.time() < inspection["expires"] and read(response) == inspection and read(path) == inspection,
                "Missing, stale or mismatched bootstrap inspection response")
        publish(records / "inspection-consumed.json", inspection, new=True)

    def transaction(self, records, evidence, binding, effective_hooks):
        base, candidate = evidence["baseCommit"], evidence["rebasedCommit"]
        journal = records / "journal"
        mkdir(journal)
        env = trusted_environment()
        configuration = records / "hook.json"
        publish(configuration, {"transaction": evidence, "journal": str(journal),
                                "hook": effective_hooks["reference-transaction"],
                                "gitConfigParameters": env.get("GIT_CONFIG_PARAMETERS")}, new=True)
        env.update({PREFIX + "HOOK_CONFIG": str(configuration),
                    PREFIX + "PYTHON": self.pin["tools"]["python3.12"]["path"],
                    PREFIX + "HELPER": str(Path(__file__).resolve())})
        shim = self.manifest.parent / "scripts/issue_lifecycle/bootstrap-hooks"
        args = ["git", "-c", f"core.hooksPath={shim}", "update-ref", "--stdin"]
        with (records / "update-ref.log").open("xb") as diagnostics:
            process = subprocess.Popen(args, cwd=self.repo, env=env, stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, stderr=diagnostics, start_new_session=True)
            try:
                process.stdin.write(f"start\noption no-deref\nupdate refs/heads/main {candidate} {base}\nprepare\n".encode())
                process.stdin.flush()
                self.deadline = time.monotonic() + PREPARED_SECONDS
                expected = b"start: ok\nprepare: ok\n"
                received = b""
                while len(received) < len(expected):
                    git.check_cancelled()
                    if select.select([process.stdout], [], [], 0.05)[0]:
                        chunk = os.read(process.stdout.fileno(), 4096)
                        require(chunk, f"Git refused prepare: {(records / 'update-ref.log').read_text(errors='replace')}")
                        received += chunk
                    require(expected.startswith(received), "Unexpected Git reference transaction protocol response")
                require(read(journal / "prepared.json") == evidence and not (journal / "rejected.json").exists(),
                        "Missing or conflicting durable prepare record")
                self.check_pin()
                self.entry(binding["attemptId"])
                self.check_issue(binding)
                self.check_views(binding, candidate, base, staged=True)
                require(hooks(self.repo) == effective_hooks, "Effective Git hooks changed while prepared")
                git.check_cancelled()
                process.stdin.write(b"commit\n")
                process.stdin.close()
                require(supervision.wait(process, self.deadline, git.check_cancelled) == 0
                        and process.stdout.read() == b"commit: ok\n"
                        and read(journal / "committed.json") == evidence
                        and not (journal / "aborted.json").exists()
                        and not (journal / "rejected.json").exists(), "Git commit of ref is unwitnessed")
            except BaseException:
                if process.poll() is None and not process.stdin.closed:
                    try:
                        process.stdin.write(b"abort\n")
                        process.stdin.close()
                    except BrokenPipeError:
                        pass
                supervision.stop(process)
                raise
            finally:
                self.deadline = None
                process.stdout.close()
                if not process.stdin.closed:
                    process.stdin.close()
                diagnostics.flush()
                os.fsync(diagnostics.fileno())

    def receipt(self, attempt, *, finalize=False):
        receipt, _ = self.receipt_with_issue_status(attempt, finalize=finalize)
        return receipt

    def receipt_with_issue_status(self, attempt, *, finalize=False, watched=None, checkouts=None):
        self.merge_lock()
        self.check_pin()
        records, proof = self.entry(attempt)
        binding = proof["binding"]
        path = records / "receipt.json"
        if not proof["spent"]:
            require(not path.exists() and not (records / "journal").exists(), "Conflicting unspent bootstrap evidence")
            return {"status": "unspent", "attemptId": attempt}, None
        watched = {} if watched is None else watched
        # Capture before validating so a replacement cannot become the evidence baseline.
        paths = [records / name for name in (
            "entry.json", "receipt.json", "checkout.json",
            "inspection.json", "inspection-response.json", "inspection-consumed.json",
            "journal/prepared.json", "journal/committed.json", "journal/aborted.json", "journal/rejected.json",
        )]
        paths.append(git.attempt_path(self.directory, binding, create=False))
        paths.extend(records / "checks" / (check["id"] + suffix)
                     for check in binding["checks"] for suffix in (".log", ".json"))
        watched.update((path, record_identity(path)) for path in paths)
        require(path.is_file(), f"Missing receipt for spent bootstrap {attempt}; retained {binding['worktree']}; records: {records}")
        receipt = read(path)
        require(receipt["status"] in ("verified", "merged") and receipt["bootstrapPin"] == self.pin["digest"]
                and receipt["bindingDigest"] == digest(binding) and receipt["attemptId"] == attempt
                and receipt["originalCommit"] == binding["expectedHead"]
                and receipt["issueKey"] == binding["issueKey"] and receipt["issueDigest"] == binding["issueDigest"]
                and receipt["worktree"] == binding["worktree"] and receipt["branch"] == binding["expectedBranch"]
                and receipt["ci"] == {"status": "skipped", "command": git.CI_COMMAND, "request": self.pin["waiver"]},
                "Bootstrap receipt binding changed")
        candidate = receipt["rebasedCommit"]
        base = receipt["baseCommit"]
        transaction = {key: receipt[key] for key in ("attemptId", "baseCommit", "rebasedCommit", "bindingDigest")}
        require(receipt["tree"] == oid(self.repo, candidate + "^{tree}")
                and oid(self.repo, base + "^{commit}") == base, "Bootstrap stored candidate or base changed")
        require(len(receipt["checks"]) == len(binding["checks"]), "Bootstrap check outcomes are incomplete")
        for result, check in zip(receipt["checks"], binding["checks"], strict=True):
            log = records / "checks" / (check["id"] + ".log")
            require(result == read(log.with_suffix(".json")) and result["id"] == check["id"]
                    and type(result["exitCode"]) is int and result["exitCode"] == 0
                    and result["argv"] == check["command"] and result["cwd"] == binding["worktree"]
                    and result["log"] == str(log) and result["logDigest"] == file_digest(log)
                    and all(result.get(key) == value for key, value in transaction.items()),
                    f"Bootstrap check evidence changed: {log}")
        inspection = read(records / "inspection-consumed.json")
        require(inspection == read(records / "inspection.json") == read(records / "inspection-response.json")
                and all(inspection.get(key) == value for key, value in transaction.items())
                and inspection["checks"] == receipt["checks"] and inspection["tree"] == receipt["tree"]
                and inspection["pin"] == self.pin["digest"] and inspection["worktree"] == binding["worktree"]
                and inspection["issueDigest"] == binding["issueDigest"],
                "Missing or conflicting manual checkpoint evidence")
        journal = records / "journal"
        require(not (journal / "aborted.json").exists() and not (journal / "rejected.json").exists()
                and read(journal / "prepared.json") == transaction
                and read(journal / "committed.json") == transaction, "Missing or conflicting transaction witness")
        worktree = Path(binding["worktree"])
        device = platform(self.repo, self.common, worktree)
        require(read(records / "checkout.json") == {**transaction, "tree": receipt["tree"], "filesystem": device,
                                                   "syncfs": "completed"}, "Missing or conflicting Git durability witness")
        # Recheck Agenda after the tracked scans, then compare the identities those scans validated.
        checkouts = {} if checkouts is None else checkouts
        status = self.check_issue(binding, allow_done=True)
        main = direct_main(self.repo)
        issue_view(self.repo, worktree, binding["expectedBranch"], candidate, watched=checkouts)
        exact_checkout(self.repo, main, watched=checkouts)
        require(self.check_issue(binding, allow_done=True) == status,
                "Bootstrap Agenda item status changed during checkout validation")
        self.check_pin()
        require(git.canonical_repo(str(self.repo)) == (self.repo, self.common), "Bootstrap Git root changed")
        direct_main(self.repo, main)
        issue_identity(self.repo, worktree, binding["expectedBranch"], candidate)
        require(self.entry(attempt) == (records, proof), "Bootstrap completion entry changed")
        if receipt["status"] == "verified":
            require(main == candidate, "Verified-only bootstrap requires main at the exact candidate")
        else:
            require(receipt["mergedCommit"] == candidate and raw_git(
                self.repo, "merge-base", "--is-ancestor", candidate, main, check=False).returncode == 0,
                "Bootstrapped candidate is no longer contained in main")
        check_record_identities(checkouts, checkout=True)
        check_record_identities(watched)
        git.check_cancelled()
        if receipt["status"] == "verified" and finalize:
            receipt.update(status="merged", mergedCommit=candidate, mergedAt=git.now())
            publish(path, receipt)
        return receipt, status == "done"

    def confirmation(self, request):
        action = request["transition"]
        watched = {}
        if action == "done":
            self.merge_lock()
            records, proof = self.entry(request["attemptId"])
            file = records / "completion.json"
            watched[file] = record_identity(file)
            intent = read(file)
            require(intent["attemptId"] == request["attemptId"] and intent["bindingDigest"] == digest(proof["binding"])
                    and intent["candidate"] == request["candidate"] and intent["stateDigest"] == request["payload"]
                    and intent["status"] == "confirmed", "Done state differs from the bound completion intent")
        receipt, already_done = self.receipt_with_issue_status(request["attemptId"], watched=watched)
        require(receipt["status"] == "merged" and receipt["mergedCommit"] == request["candidate"]
                and receipt["issueDigest"] == request["issueDigest"] and action in ("merged", "done", "file_follow_up"),
                "Guarded state transition differs from the witnessed merge")
        if action == "done":
            require(already_done and intent["bindingDigest"] == receipt["bindingDigest"],
                    "Done state differs from the witnessed Agenda completion")
        # Each confirmation is a new live request, bound to the exact payload.
        git.check_cancelled()
        scope = {key: request[key] for key in ("attemptId", "candidate", "issueDigest", "transition", "payload")}
        return {"challenge": request["challenge"], "scope": digest(scope)}

    def guarded_agenda(self, binding, argv, watched, checkouts):
        def validate_writer():
            git.check_cancelled()
            require(verify_pin(self.manifest) == self.pin, "Bootstrap completion pin changed")
            require(self.owns_entry(binding), "Bootstrap completion worktree owner changed in flight")
            check_record_identities(checkouts, checkout=True)
            check_record_identities(watched)

        return supervision.run(["agenda", *argv], self.repo, trusted_environment(),
                               timeout=READ_SECONDS, validate=validate_writer)

    def follow_up(self, request):
        attempt = request["attemptId"]
        _, proof = self.entry(attempt)
        binding = proof["binding"]
        args = request["argv"]
        require(args[:3] == ["--workspace", binding["agendaWorkspace"], "--json"],
                "Follow-up request changed Agenda workspace")
        operation = args[3:5]
        read_only = operation in (["item", "list"], ["link", "list"])
        allowed = (
            read_only
            or (operation == ["item", "add"] and len(args) == 8 and args[6] == "--note"
                and args[5].startswith(f"Follow-up from #{binding['agendaItemId']}: "))
            or (operation == ["link", "add"] and args[5] == str(binding["agendaItemId"])
                and args[-2:] == ["--kind", "related"])
        )
        require(allowed, "Unexpected bootstrap follow-up operation")
        watched = {}
        checkouts = {}
        receipt, already_done = self.receipt_with_issue_status(attempt, watched=watched, checkouts=checkouts)
        require(receipt["status"] == "merged" and receipt["bindingDigest"] == digest(binding),
                "Agenda operation requires a matching finalized bootstrap")
        require(not already_done or read_only, "Bootstrapped Agenda item is already done")
        result = self.guarded_agenda(binding, args, watched, checkouts)
        require(result.returncode == 0, result.stderr.decode(errors="replace") or "Agenda follow-up failed")
        return json.loads(result.stdout)

    def complete(self, request):
        attempt = request["attemptId"]
        receipt, already_done = self.receipt_with_issue_status(attempt)
        require(receipt["status"] == "merged", "Bootstrap completion requires a finalized receipt")
        records, proof = self.entry(attempt)
        binding = proof["binding"]
        require(receipt["bindingDigest"] == digest(binding), "Bootstrap completion entry changed")
        file = records / "completion.json"
        intent = {"attemptId": attempt, "bindingDigest": digest(binding), "candidate": receipt["mergedCommit"],
                  "outcome": request["outcome"], "stateDigest": request["stateDigest"], "status": "pending"}
        current = read(file) if file.exists() else None
        if current is None:
            require(not already_done, "Agenda is done without matching bootstrap completion intent")
            publish(file, intent, new=True)
        else:
            require(all(current[key] == intent[key] for key in ("attemptId", "bindingDigest", "candidate")),
                    "Bootstrap completion intent changed")
            intent = current
        if not already_done and intent["status"] in ("pending", "stopped"):
            self.check_issue(binding)
        watched = {file: record_identity(file)}
        checkouts = {}
        final_receipt, done_at_write = self.receipt_with_issue_status(attempt, watched=watched, checkouts=checkouts)
        require(final_receipt == receipt and read(file) == intent and record_identity(file) == watched[file],
                "Bootstrap completion evidence changed before Agenda launch")
        require(not already_done or done_at_write, "Agenda completion changed during validation")
        if done_at_write:
            require(intent["status"] in ("running", "stopped", "confirmed"), "Agenda is done without an admitted writer")
        else:
            require(intent["status"] in ("pending", "stopped"), "Earlier Agenda writer may still have applied completion")
            publish(file, {**intent, "status": "running"})
            try:
                watched[file] = record_identity(file)
                result = self.guarded_agenda(
                    binding, ["--workspace", binding["agendaWorkspace"], "--json", "item", "done",
                              str(binding["agendaItemId"])], watched, checkouts,
                )
            except BaseException:
                publish(file, {**intent, "status": "stopped"})
                raise
            publish(file, {**intent, "status": "stopped"})
            require(result.returncode == 0, f"Agenda completion result is uncertain; inspect {file}")
            response = json.loads(result.stdout)
            items = response["items"]
            require(len(items) == 1 and items[0]["id"] == binding["agendaItemId"] and items[0]["status"] == "done"
                    and items[0]["completed"] is True and response["completion"]["created_items"] == []
                    and response["completion"].get("created", 0) == 0, "Invalid Agenda completion response")
            _, completed = self.receipt_with_issue_status(attempt)
            require(completed, "Agenda completion readback failed")
        publish(file, {**intent, "status": "confirmed"})
        return {"outcome": intent["outcome"], "stateDigest": intent["stateDigest"]}

    def operation(self, request):
        action = request["action"]
        self.check_pin()
        if action == "bootstrap-reserve":
            return self.reserve(request)
        if action == "bootstrap-status":
            return self.status()
        if action == "integrate":
            return self.integrate(request)
        if action == "receipt":
            require(not request.get("failedOnly"), "Bootstrap diagnostics use bootstrap-status")
            return self.receipt(request["attemptId"])
        if action == "bootstrap-confirm":
            return self.confirmation(request)
        if action == "bootstrap-complete":
            return self.complete(request)
        if action == "bootstrap-follow-up":
            return self.follow_up(request)
        if action in ("check", "bootstrap-view"):
            return self.check_request(request)
        ordinary = {"agenda-workspace": git.configured_workspace, "inspect": git.inspect,
                    "verification-settings": git.verification_settings_action,
                    "rebase-probe": git.rebase_probe, "bootstrap-fence": git.bootstrap_fence}
        require(action in ordinary, f"Operation {action} is outside the guarded landing")
        return ordinary[action](request)


class Channel:
    """JSON lines, with cancellation signalled by EOF independently of replies."""

    def __init__(self):
        self.fd = sys.stdin.fileno()
        self.pending = bytearray()
        self.eof = False

    def read_ready(self, timeout):
        if select.select([self.fd], [], [], timeout)[0]:
            data = os.read(self.fd, 65536)
            self.eof = not data
            self.pending.extend(data)
            require(len(self.pending) <= 16 * 1024 * 1024, "Oversized bootstrap request")

    def receive(self):
        while b"\n" not in self.pending and not self.eof:
            self.read_ready(0.1)
            if git._cancelled:
                raise git.Cancelled("Guarded dispatcher cancelled")
        if self.eof:
            return None
        frame, self.pending = self.pending.split(b"\n", 1)
        return json.loads(frame)

    def live(self):
        self.read_ready(0)
        if self.eof:
            raise git.Cancelled("Guarded dispatcher channel closed")


def waiter(manifest):
    channel = Channel()
    guard = None
    signal.signal(signal.SIGTERM, git.cancel)
    signal.signal(signal.SIGINT, git.cancel)
    supervision.subreaper()

    def live():
        channel.live()
        if guard and guard.deadline is not None:
            require(time.monotonic() < guard.deadline, "Guarded prepared deadline expired")

    def run(args, cwd, *, check=True, capture=True, reap_group=False, timeout=None):
        result = supervision.run(args, cwd, trusted_environment(), timeout=timeout or READ_SECONDS,
                                 validate=git.check_cancelled)
        stdout, stderr = result.stdout.decode(errors="surrogateescape"), result.stderr.decode(errors="surrogateescape")
        if check and result.returncode:
            raise git.LifecycleError(f"{' '.join(args)} failed ({result.returncode}): {stderr or stdout}")
        if not capture:
            print(stdout + stderr, file=sys.stderr, flush=True)
        return result.returncode, stdout.strip(), stderr.strip()

    git._scoped_check_cancelled = live
    git._scoped_command = run
    with ExitStack() as locks:
        request = channel.receive()
        if request is None:
            return 0
        while request is not None:
            try:
                if guard is None:
                    require(request["action"] == "bootstrap-bind", "First bootstrap request must bind the dispatcher")
                    bound = Guard(manifest, request, locks)
                    bound.lock_issue()
                    guard = bound
                    result = {"pin": guard.pin["digest"], "waiver": guard.pin["waiver"]}
                else:
                    require(request.get("repoPath") == str(guard.repo), "Bootstrap request switched control checkout")
                    result = guard.operation(request)
                print(json.dumps({"result": result}, ensure_ascii=True), flush=True)
            except git.Cancelled:
                raise
            except (git.LifecycleError, OSError, ValueError, KeyError, TypeError, RuntimeError,
                    subprocess.SubprocessError) as error:
                print(str(error), file=sys.stderr, flush=True)
                print(json.dumps({"error": str(error) or type(error).__name__}), flush=True)
            if channel.eof:
                break
            request = channel.receive()
    return 0


def acknowledge(path, attempt, nonce, candidate):
    inspection = read(path)
    require(path.name == "inspection.json" and path.parent.name == attempt
            and inspection["attemptId"] == attempt and inspection["nonce"] == nonce
            and inspection["rebasedCommit"] == candidate and time.time() < inspection["expires"],
            "Inspection acknowledgement does not match a live checkpoint")
    publish(path.parent / "inspection-response.json", inspection, new=True)


def main():
    if sys.argv[1:2] == ["hook"]:
        return reference_hook(sys.argv[2])
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(required=True, dest="action")
    setup = actions.add_parser("pin")
    setup.add_argument("--control", required=True, type=Path)
    setup.add_argument("--bundle", required=True, type=lambda value: Path(value).absolute())
    setup.add_argument("--source", required=True)
    setup.add_argument("--workspace", required=True)
    setup.add_argument("--item", type=int, required=True)
    setup.add_argument("--waiver", required=True)
    for name in ("dispatch", "waiter"):
        command = actions.add_parser(name)
        command.add_argument("manifest", type=Path)
        if name == "dispatch":
            command.add_argument("arguments", nargs=argparse.REMAINDER)
    ack = actions.add_parser("acknowledge")
    ack.add_argument("inspection", type=Path)
    ack.add_argument("attempt")
    ack.add_argument("nonce")
    ack.add_argument("candidate")
    args = parser.parse_args()
    if args.action == "waiter":
        return waiter(args.manifest)
    if args.action == "pin":
        supervision.subreaper()
        setup_bundle(args)
    elif args.action == "dispatch":
        dispatch(args.manifest, args.arguments)
    elif args.action == "acknowledge":
        acknowledge(args.inspection, args.attempt, args.nonce, args.candidate)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (git.LifecycleError, OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Legacy bootstrap: {error}", file=sys.stderr, flush=True)
        sys.exit(1)
