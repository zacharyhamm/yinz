"""Local-only environment shared by the disposable lifecycle fixtures."""

import os


def fixture_environment(root, bin_directory):
    # The installed compiled Swamp distribution uses its existing offline module cache.
    environment = {name: os.environ[name] for name in ("LANG", "LC_ALL", "TERM") if name in os.environ}
    cache = os.environ.get("YINZ_SMOKE_DENO_DIR", os.path.expanduser("~/.cache/deno"))
    for name in ("home", "data", "state", "config", "cache", "git-template"):
        (root / name).mkdir(exist_ok=True)
    return {
        **environment,
        # Fixture gates must not queue for, or occupy, this user's live slots.
        "YINZ_LIFECYCLE_RESOURCES": "off",
        "PATH": str(bin_directory) + os.pathsep + os.environ.get("PATH", os.defpath),
        "HOME": str(root / "home"),
        "XDG_DATA_HOME": str(root / "data"),
        "XDG_STATE_HOME": str(root / "state"),
        "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_CACHE_HOME": str(root / "cache"),
        "DENO_DIR": cache,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_TEMPLATE_DIR": str(root / "git-template"),
        "CARGO_HOME": str(root / "cargo-home"),
    }
