# Agent command palette UX audit

The review followed two tasks through the native palette. First, find a
waiting session among several similar panes and decide where to intervene.
Second, reconstruct a turn from its prompt, messages and tool output, then
send a follow-up to the intended conversation. The review covered the root
palette, live picker, Agent info, archived runs, event readers and past prompts.

The findings come from tracing input through the widget and screen controller,
reviewing terminal render snapshots, and exercising simulated sessions in
tests. They are usability judgments, without participant data or measured
time savings. See the [controls guide](agentic-development.md#agents-in-the-command-palette)
for the resulting workflows.

## Findings and implemented changes

| # | Problem in the original flow | Change | How to check it |
| --- | --- | --- | --- |
| 1 | Pane numbers repeat across Yinz sessions. A remote execution host doesn't identify which session owns a pane. | Peer cards and the live info header put the session beside the pane number. Long names shorten before the number. | Compare local and peer panes with the same number, then shrink the terminal. Only the local focused pane should carry the focus marker. |
| 2 | Waiting agents below the fold required scanning a list of variable-height cards. | The picker heading counts matching agents by state. Tab and Shift+Tab cycle between waiting agents in that result set. | Filter to one provider. Cycle both ways past the last waiting pane, then filter to idle. The query must survive and the filter action must never count as an agent. |
| 3 | A reserved reply row could show an old answer instead of the question currently blocking work. | A waiting question gets space ahead of reply text and, on two-row cards, ahead of project metadata. | Give a waiting agent a long SSH target, a project, a question and a last reply. Check two-row and five-row cards. |
| 4 | Visible labels and exact filters disagreed. Reply previews were absent from search. Enter after typing could open the filter form. | Search indexes activity and retained reply previews. Resolved project and branch labels feed exact filters. A query selects its best matching agent. | Try a reply fragment with `project:` and `branch:`. Change the branch, let the labels refresh and check that old matches disappear. |
| 5 | The timeline hid its position and follow state. After paging, Enter could open a message outside the viewport. | The divider shows loaded position, event kind, time and live following state as space allows. Paging keeps the selection visible. | Pause, append events and load older ones. Counts should change while the selected text stays put. End resumes following on the latest page. |
| 6 | The initial footer advertised reading while Enter actually opened search. Reaching common actions required memorizing Tab counts. | Contextual hints and a searchable key sheet describe the active controls. Direct keys reach search, Details, the prompt and pane focus. | Use `?` at initial focus and at a button. Type the same shortcut characters in a query and draft. They must remain text. |
| 7 | Finding the instruction behind a long stretch of tool activity required stepping through each event. | Brackets move directly between loaded prompts and pause following. | Jump backward twice and forward once, append a message, then open the highlighted prompt. |
| 8 | Run search could lose context for a single long event. Live polling could also reset an event reader. | Reader find highlights literal source matches, including closed sections and tool payloads. Esc restores the reading position. Event readers no longer poll. | Find a string across a wrap, resize, navigate past the last match and exit. Verify folds, the parent run query and the draft are intact. |
| 9 | Pasting flattened line breaks, recalled multiline drafts occupied one row, and modified Enter could send. | A wrapped composer preserves line breaks, marks hard breaks and scrolls with the cursor. Only plain Enter sends. | Paste code with tabs, blank lines and wide characters. Edit by mouse and keyboard, undo, recall a past prompt, then verify the submitted text. |
| 10 | A missing or replaced conversation could look ready to send until a remote rejection. | A missing ID produces a draft-only hint. The screen checks live identity before dispatch and keeps rejected text available. The delivery guard and submission ID still apply. | Change the target while editing or remove its conversation ID. Verify no prompt is dispatched. Retry a provider rejection and check that the submission ID survives an unchanged retry. |

## Review boundaries

- Live search covers the latest retained reply preview. Use history search
  for older replies. The timeline counter covers loaded events, including
  grouped tool activity, and doesn't count unread messages.
- Reader find operates on the retained source of one event. It can match
  Markdown syntax and cannot recover omitted or redacted content.
- Drafts belong to the open view. Focus and Resume offer to copy the most
  recent draft before leaving. OSC 52 goes to the requesting client.
  Configured copy commands and clipboard history still apply. Return to
  the parent to send a prompt or resume an archived run. Stopping the wait
  cannot guarantee cancellation. Input queued during
  a send is limited to 64 items and 4096 pasted bytes. Overflow discards the
  queued follow-up with a warning. A successful send can replace the agent's
  own composer contents. A waiting state alone doesn't establish that sending
  a prompt can answer a provider dialog.
- The review exercises terminal grids, including narrow widths and Unicode.
  Actual modifier delivery depends on the terminal and key configuration.
