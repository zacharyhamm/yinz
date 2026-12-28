# Reported program status (OSC 7501)

Programs can update the status shown in Yinz without hooks. Yinz implements
[Program Status Protocol 0.4](https://www.superlogical.com/rex/docs/build/program-status).
For example, a program can report progress, request input and clear its record.

```sh
printf '\033]7501;state=working:progress=25\007'
printf '\033]7501;state=blocked:kind=question\007'
printf '\033]7501;state=clear\007'
```

- Send `?` as the body to query support. Yinz replies through the pane's PTY,
  including over SSH, using the same BEL or ST terminator. The query is optional.
- Each report replaces the record for its slash-separated `id` (root if absent).
  Use `idle`, `working`, `done`, `blocked` or `error`. A blocked `kind` can be
  `permission`, `question` or `auth`. Working and blocked accept 0–100 progress.
- Optional `title` and `msg` are single-line UTF-8 in standard base64, with
  optional padding. The [parser](../yinz-host-protocol/src/program_status.rs)
  limits a sequence to 4,096 bytes and retains up to 256 records per pane.
- `clear` removes a subtree, or every record if no ID is supplied. Records
  survive alternate screens and pane transfers. A full reset clears all.
  Shell prompt markers and process exit remove transient states.

## Display and fallback

Pane and agent JSON expose `program_status.records` and `program_status.current`.
A compatible current report overrides the displayed state. Blocked or failed
children can raise attention. Completing a child leaves the parent unchanged.
An `app` tag cannot assign an agent identity or override an incompatible agent.

Clear, new input, turn boundaries and changes of program or conversation
restore the fallback state. Old results can remain in history. There is no
silence timeout, and same-command restarts can be hard to detect.

**Keep lifecycle hooks enabled for automation.** Reports update presentation
only. They neither trigger lifecycle events or notifications nor establish
readiness, acknowledge prompts or prove that work has stopped. Use
[a submission wait](AGENT_CLI.md#outcomes-and-deadlines) to check a turn.
