"""Resolve new-issue worker defaults from the canonical control checkout."""

import json
import re
import subprocess

from .config import config_path, read_config


BUILTIN_AGENTS = ("claude", "codex", "muse", "pi", "agy")
# Yinz's kind syntax; only a running session knows the registered plugin kinds.
KIND = re.compile(r"[a-z0-9_-]{1,32}")


def _agent(value, source, *, partial=False):
    if not isinstance(value, dict):
        raise ValueError(f"{source} must be an object with kind, model and/or effort")
    unknown = value.keys() - {"kind", "model", "effort"}
    if unknown:
        raise ValueError(f"{source}: unknown fields: {', '.join(sorted(unknown))}")
    if "kind" in value and not (isinstance(value["kind"], str) and KIND.fullmatch(value["kind"])):
        raise ValueError(f"{source}.kind must be 1-32 lowercase letters, digits, underscores or hyphens")
    if not partial and "kind" not in value:
        raise ValueError(f"{source}.kind is required")
    for key in ("model", "effort"):
        entry = value.get(key)
        if entry is not None and (not isinstance(entry, str) or not entry.strip()):
            raise ValueError(f"{source}.{key} must be a nonempty string or null (provider default)")
    return value


def resolve_agent(control, inputs):
    """Return a resolved selection, or None for the explicit-agent flow."""
    if inputs.keys() - {"agent"}:
        raise ValueError("start accepts only an optional agent object")
    config = read_config(control)
    selection = {}
    if "agent" in config:
        selection = dict(_agent(config["agent"], f"{config_path(control)}: agent"))
    if "agent" in inputs:
        override = _agent(inputs["agent"], "start agent", partial=True)
        if "kind" in override and override["kind"] != selection.get("kind"):
            selection = {}
        selection.update(override)
        _agent(selection, "resolved start agent (set kind in the input or control configuration)")
    return {key: value for key, value in selection.items() if value is not None} or None


def is_plugin_kind(agent):
    """Built-in kinds need no running session; a plugin kind exists only in one."""
    return agent is not None and agent["kind"] not in BUILTIN_AGENTS


def require_prompt_kind(agent, identity):
    """Refuse a plugin kind that the controlling session cannot prompt. Read-only."""
    if not is_plugin_kind(agent):
        return
    kind = agent["kind"]
    if identity is None:
        raise ValueError(f'agent kind "{kind}" is not built in, so a running Yinz session must confirm it; '
                         "run this command from a Yinz pane")
    session = identity["session"]
    try:
        result = subprocess.run(["yinz", "--session", session, "agent", "launch-support", "--json"],
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        support = json.loads(result.stdout)
        if result.returncode or support["outcome"] != "ok":
            raise ValueError(result.stderr or result.stdout)
        kinds = support.get("prompt_kinds")
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        raise ValueError(f'cannot check agent kind "{kind}" in session {session}: {error}') from error
    if kinds is None:
        raise ValueError(f"session {session} does not report which agent kinds accept prompts, so agent kind "
                         f'"{kind}" cannot be checked; update Yinz and restart the session')
    if kind not in kinds:
        raise ValueError(f'agent kind "{kind}" is not registered with prompt support in session {session}; '
                         f"available kinds: {', '.join(kinds) or 'none'}")
