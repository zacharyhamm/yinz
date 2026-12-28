---
name: yinz-sessions
description: Discover Yinz context and manage projects, sessions, tabs, panes, remote terminals, and bounded output waits through the Yinz CLI.
---

## Identify the target

Inside Yinz, run `yinz action context`. Pass the full inherited `YINZ_PANE_REF`
through helpers and retries. Focus can change. If the caller or project is
missing, select it explicitly. Outside Yinz, use `yinz list-sessions --short`
and `yinz --session NAME action …`. `YINZ_SESSION_NAME` alone is insufficient.

Inspect the session first. Replace example IDs with IDs from that session.

```sh
yinz action list-panes --all --json
yinz action list-tabs --json
yinz action dump-screen --pane-id terminal_3
```

## Control panes

Use `yinz action COMMAND --help` for options. `new-pane --remote-host HOST`
runs a program over SSH. Use `warp-pane` or `warp-tab` to move running work
between local sessions and `yinz pty-host` to reclaim surviving programs.

```sh
yinz action pane-rerun terminal_3
yinz action pane-swap terminal_3 terminal_4
yinz action pane-move-to-tab terminal_3 --tab-id 2
yinz action pane-pin terminal_3
yinz action pane-unpin terminal_3
```

Swap requires unambiguously adjacent tiled panes. Only floating panes can
be pinned. Check the result with `list-panes` after `dispatched` or a timeout
before retrying a change.

```sh
yinz action pane-wait terminal_3 --contains 'Ready' --timeout 30
yinz action pane-wait terminal_3 --exited --timeout 60
yinz action pane-wait terminal_3 --closed --timeout 30
```

Check command success before reading the JSON. `--contains` matches literal
viewport text, even if already present. `--exited` reports process exit.
Read `exit_status` for the result. `--closed` waits for pane removal.
For agent acceptance and completion, use `yinz agent` and the yinz-agents skill.

## Projects

Use `yinz action project-list`, `project-remember work --root /absolute/path`
and `project-forget work` with the `project-store` background plugin.

```sh
yinz action project-rename work product
yinz action project-merge duplicate product
yinz action project-assign product --tab-id 2
yinz action project-open product
yinz action project-config-read product
yinz action project-config-write product --file config-change.json
```

Inspect both projects before merging. The target keeps its settings.
Assignment, opening and configuration require `agent-service`. Write a JSON
object with the new `source` and the exact previously read source as
`expected` (null for an absent file). Stale writes fail.

Verify assignments with `action context` or `action list-tabs --json`.
Assignments survive renames, live updates and plugin reloads. Reassign
tabs after recreating or resurrecting a session.
