//! The view over an exited agent's pane: restart it, close it, or remove its worktree.
//!
//! Deletes only a checkout that the user confirmed in full and that is still the same, clean
//! and merged when the second Delete is pressed. A checkout of the base branch is never
//! deleted, since that branch cannot prove that its own commits are merged. Files that the
//! checkout ignores are in no commit and count as clean, so the confirmation names them.

use crate::common_ui::theme_changed;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use yinz_plugin_sdk::{
    types::{
        data::{BareKey, EventType, KeyWithModifier},
        internal_ids::TerminalId,
        style::Styling,
        units::FractionalSeconds,
    },
    ui::{
        serialize_text_with_coordinates,
        text::{truncate, truncate_with_ellipsis, wrap},
        Text,
    },
    Capabilities, Error, Event, Host, Plugin, PluginCommand, TypedReply,
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_LIMIT: usize = 1024 * 1024;
/// Names the operation in a command's context, which its result echoes.
const CONTEXT_KEY: &str = "agent-exit";
const EXITED: &str = "Agent exited.";
/// What the host appends to output that it cut at `OUTPUT_LIMIT`.
const TRUNCATED: &str = "\n[truncated]";
/// How many ignored entries the confirmation names, and how wide each name may be.
const NAMED_ENTRIES: usize = 3;
const NAME_COLUMNS: usize = 30;

/// One entry of `git worktree list`.
#[derive(Clone)]
struct Worktree {
    path: String,
    head: String,
    /// None for a detached HEAD.
    branch: Option<String>,
}

/// The secondary worktree on offer, and the main worktree that Git runs in to remove it.
#[derive(Clone)]
struct Checkout {
    worktree: Worktree,
    primary: String,
}

impl Checkout {
    /// Whether the worktree is on the `base` branch.
    fn holds(&self, base: Option<&str>) -> bool {
        base.is_some() && self.worktree.branch.as_deref() == base
    }
}

/// What the worktree ignores. `git worktree remove` deletes it without a word.
#[derive(Clone, PartialEq)]
enum Ignored {
    /// The entries as Git prints them. A folder that is ignored as a whole is one entry.
    Listed {
        entries: Vec<String>,
        /// The host cut the output, so there are more entries than these.
        truncated: bool,
    },
    Unavailable,
}

impl Ignored {
    const NOTHING: Self = Self::Listed {
        entries: vec![],
        truncated: false,
    };

    fn read(outcome: Outcome) -> Self {
        let Ok(output) = outcome else {
            return Self::Unavailable;
        };
        // Every whole entry ends in a NUL, so only cut output can end in the marker.
        let cut = output.strip_suffix(TRUNCATED);
        let whole = cut.map_or(output.as_str(), |cut| {
            cut.rsplit_once('\0').map_or("", |(whole, _)| whole)
        });
        Self::Listed {
            entries: whole
                .split('\0')
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect(),
            truncated: cut.is_some(),
        }
    }

    /// Why a deletion that was confirmed with `self` must stop, now that Git reports `current`.
    fn refusal(&self, current: &Self) -> Option<&'static str> {
        match (self, current) {
            _ if self == current => None,
            (Self::Unavailable, current) if *current == Self::NOTHING => None,
            (Self::Listed { .. }, Self::Unavailable) => {
                Some("The ignored files can no longer be checked; worktree and branch preserved.")
            },
            _ => Some("The ignored files changed; worktree and branch preserved."),
        }
    }

    /// The text for the confirmation, for a pane that has `rows` left for it. The names may take
    /// one row more than the count, but never one that the pane does not have. A name that does
    /// not fit is left out, because a shorter one after it can matter as much.
    fn describe(&self, rows: usize, columns: usize) -> Option<String> {
        let (entries, truncated) = match self {
            Self::Unavailable => {
                return Some("Ignored files could not be checked. Any are deleted too.".into());
            },
            Self::Listed { entries, truncated } => (entries, *truncated),
        };
        let mut text = match entries.len() {
            _ if truncated => "Also deletes many ignored files".to_owned(),
            0 => return None,
            1 => "Also deletes 1 ignored entry".to_owned(),
            count => format!("Also deletes {count} ignored entries"),
        };
        let height = |text: &str| wrap_all([text], columns).len();
        let mut separator = ": ";
        let rows = rows.min(height(&format!("{text}:")) + 1);
        for entry in entries.iter().take(NAMED_ENTRIES) {
            let name = entry.replace(char::is_control, "\u{fffd}");
            let name = truncate(&name, NAME_COLUMNS.min(columns));
            let longer = format!("{text}{separator}{name}");
            if height(&longer) <= rows {
                text = longer;
                separator = ", ";
            }
        }
        Some(text)
    }
}

/// One confirmed deletion, checked against the checkout that the user saw.
struct Deletion {
    original: Checkout,
    base: String,
    /// Refs that can still prove the merge. The local base joins once it is known to be another
    /// branch than the worktree's, and `origin/<base>` after this attempt's own fetch succeeds.
    candidates: Vec<String>,
    diagnostics: Vec<String>,
}

/// What to do with the result of the running Git command.
enum Step {
    InspectRoot,
    InspectList {
        path: String,
    },
    Recheck(Checkout),
    /// List what the confirmation must name.
    ListIgnored,
    ResolveBase(Deletion),
    Fetch(Deletion),
    Verify(Deletion),
    Status(Deletion),
    Prove {
        deletion: Deletion,
        reference: String,
    },
    /// List it again, directly before the removal.
    CompareIgnored(Checkout),
    RemoveWorktree(Checkout),
    DeleteBranch,
}

struct Pending {
    id: String,
    step: Step,
    deadline: Option<Instant>,
}

/// Git's output, or a message that explains why there is none.
type Outcome = Result<String, String>;

pub struct AgentExit {
    clock: Box<dyn Fn() -> Instant>,
    directory: Option<String>,
    pane: Option<TerminalId>,
    /// The project's base branch when the view opened, unless its configuration was unreadable.
    base: Option<String>,
    checkout: Option<Checkout>,
    /// What the checkout ignored when the confirmation was prepared.
    ignored: Ignored,
    worktree_removed: bool,
    status: String,
    last_failure: Option<String>,
    /// Whether the last render showed the whole confirmation.
    confirmation_visible: bool,
    confirming: bool,
    busy: bool,
    deletion_failed: bool,
    /// The panes are closing. Keys may already be queued while the host does that.
    closed: bool,
    pending: Option<Pending>,
    last_id: u64,
    theme: Option<Styling>,
}

impl Default for AgentExit {
    fn default() -> Self {
        Self::with_clock(Instant::now)
    }
}

impl AgentExit {
    pub fn with_clock(clock: impl Fn() -> Instant + 'static) -> Self {
        Self {
            clock: Box::new(clock),
            directory: None,
            pane: None,
            base: None,
            checkout: None,
            ignored: Ignored::NOTHING,
            worktree_removed: false,
            status: EXITED.into(),
            last_failure: None,
            confirmation_visible: false,
            confirming: false,
            busy: false,
            deletion_failed: false,
            closed: false,
            pending: None,
            last_id: 0,
            theme: None,
        }
    }

    /// Run Git and hand its result to `step`. A refused command is a failed result.
    fn git(&mut self, args: &[&str], step: Step, timeout: Option<Duration>, host: &mut Host<'_>) {
        self.last_id += 1;
        let id = self.last_id.to_string();
        let command = PluginCommand::RunCommand(
            ["git"]
                .iter()
                .chain(args)
                .map(|arg| arg.to_string())
                .collect(),
            BTreeMap::new(),
            "/".into(),
            BTreeMap::from([(CONTEXT_KEY.into(), id.clone())]),
            Some(OUTPUT_LIMIT),
            None,
        );
        let deadline = timeout.map(|timeout| (self.clock)() + timeout);
        let sent = host.command(command).and_then(|_| match timeout {
            Some(timeout) => set_timeout(timeout, host),
            None => Ok(()),
        });
        match sent {
            Ok(()) => self.pending = Some(Pending { id, step, deadline }),
            Err(error) => self.resume(step, Err(error_text(error)), host),
        }
    }

    fn list_worktrees(&mut self, directory: &str, step: Step, host: &mut Host<'_>) {
        let args = ["-C", directory, "worktree", "list", "--porcelain", "-z"];
        self.git(&args, step, None, host);
    }

    /// `git status --ignored` would list every file of a folder that ignores itself, or walk
    /// each ignored folder in full.
    fn list_ignored(&mut self, directory: &str, step: Step, host: &mut Host<'_>) {
        let args = [
            "-C",
            directory,
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
            "-z",
        ];
        self.git(&args, step, None, host);
    }

    fn command_finished(
        &mut self,
        code: Option<i32>,
        stdout: &[u8],
        stderr: &[u8],
        context: &BTreeMap<String, String>,
        host: &mut Host<'_>,
    ) {
        let id = context.get(CONTEXT_KEY);
        // Clear the operation first, so a late or repeated result finds nothing to resume.
        let Some(pending) = self.pending.take_if(|pending| Some(&pending.id) == id) else {
            return;
        };
        let stdout = String::from_utf8_lossy(stdout);
        let outcome = if code == Some(0) {
            Ok(stdout.into_owned())
        } else {
            let code = code.map_or_else(|| "signal".into(), |code| code.to_string());
            let stderr = String::from_utf8_lossy(stderr);
            let detail = match stderr.trim() {
                "" => stdout.trim(),
                stderr => stderr,
            };
            Err(format!("Error: git failed ({code}): {detail}"))
        };
        self.resume(pending.step, outcome, host);
    }

    /// Timers carry no identity, so compare the clock with the deadline.
    fn timer_fired(&mut self, host: &mut Host<'_>) {
        let Some(deadline) = self.pending.as_ref().and_then(|pending| pending.deadline) else {
            return;
        };
        let remaining = deadline.saturating_duration_since((self.clock)());
        let failure = if remaining.is_zero() {
            // Git keeps running. Its late result is ignored.
            format!(
                "Error: git timed out after {} ms",
                FETCH_TIMEOUT.as_millis()
            )
        } else {
            match set_timeout(remaining, host) {
                Ok(()) => return,
                Err(error) => error_text(error),
            }
        };
        if let Some(pending) = self.pending.take() {
            self.resume(pending.step, Err(failure), host);
        }
    }

    fn resume(&mut self, step: Step, outcome: Outcome, host: &mut Host<'_>) {
        match (step, outcome) {
            (Step::InspectRoot, Ok(output)) => {
                let path = output.trim().to_owned();
                let step = Step::InspectList { path: path.clone() };
                self.list_worktrees(&path, step, host);
            },
            (Step::InspectList { path }, Ok(output)) => {
                self.checkout = secondary(worktrees(&output), &path)
                    .filter(|checkout| !checkout.holds(self.base.as_deref()));
                host.request_render();
            },
            (Step::InspectRoot | Step::InspectList { .. }, Err(message)) => {
                // Outside a repository there is nothing to delete, and restart still works.
                host.log(&message);
                host.request_render();
            },
            (Step::Recheck(checkout), Ok(output)) => {
                match secondary(worktrees(&output), &checkout.worktree.path) {
                    Some(current) => {
                        let path = current.worktree.path.clone();
                        self.checkout = Some(Checkout {
                            primary: checkout.primary,
                            ..current
                        });
                        self.list_ignored(&path, Step::ListIgnored, host);
                    },
                    None => self.refuse(
                        "The secondary worktree is unavailable; deletion was refused.",
                        host,
                    ),
                }
            },
            (Step::ListIgnored, outcome) => {
                if let Err(message) = &outcome {
                    host.log(message);
                }
                self.ignored = Ignored::read(outcome);
                self.ask_confirmation(host);
            },
            (Step::ResolveBase(mut deletion), outcome) => {
                let reference = format!("refs/heads/{}", deletion.base);
                match outcome {
                    Ok(output) => {
                        // The base can be a symbolic ref, an alias of the worktree's branch.
                        let branch = output.trim().strip_prefix("refs/heads/");
                        if branch.is_some() && deletion.original.holds(branch) {
                            self.refuse_base(&deletion.base, host);
                            return;
                        }
                        deletion.candidates.push(reference);
                    },
                    Err(message) => {
                        deletion.diagnostics.push(format!("{reference}: {message}"));
                    },
                }
                self.fetch(deletion, host);
            },
            (Step::Fetch(mut deletion), outcome) => {
                match outcome {
                    Ok(_) => deletion
                        .candidates
                        .push(format!("refs/remotes/origin/{}", deletion.base)),
                    Err(message) => deletion
                        .diagnostics
                        .push(format!("Fetch origin/{}: {message}", deletion.base)),
                }
                let primary = deletion.original.primary.clone();
                self.list_worktrees(&primary, Step::Verify(deletion), host);
            },
            (Step::Verify(deletion), Ok(output)) => self.verify(deletion, &output, host),
            (Step::Status(deletion), Ok(output)) => {
                if output.trim().is_empty() {
                    self.prove(deletion, host);
                } else {
                    self.refuse(
                        "Worktree has uncommitted changes (including untracked files); \
                         worktree and branch preserved.",
                        host,
                    );
                }
            },
            (Step::Prove { deletion, .. }, Ok(output)) if output.trim().is_empty() => {
                let path = deletion.original.worktree.path.clone();
                self.list_ignored(&path, Step::CompareIgnored(deletion.original), host);
            },
            (
                Step::Prove {
                    mut deletion,
                    reference,
                },
                outcome,
            ) => {
                if let Err(message) = outcome {
                    deletion.diagnostics.push(format!("{reference}: {message}"));
                }
                self.prove(deletion, host);
            },
            (Step::CompareIgnored(original), outcome) => {
                if let Some(refusal) = self.ignored.refusal(&Ignored::read(outcome)) {
                    self.refuse(refusal, host);
                    return;
                }
                let Checkout { worktree, primary } = original.clone();
                let args = ["-C", &primary, "worktree", "remove", "--", &worktree.path];
                self.git(&args, Step::RemoveWorktree(original), None, host);
            },
            (Step::RemoveWorktree(original), Ok(_)) => {
                self.worktree_removed = true;
                self.delete_branch(&original, host);
            },
            (Step::DeleteBranch, Ok(_)) => self.finish_deletion(host),
            (
                Step::Recheck(_)
                | Step::Verify(_)
                | Step::Status(_)
                | Step::RemoveWorktree(_)
                | Step::DeleteBranch,
                Err(message),
            ) => self.fail(&message, host),
        }
    }

    /// The first Delete: refresh the checkout, then show what would be deleted.
    fn prepare_confirmation(&mut self, checkout: Checkout, host: &mut Host<'_>) {
        self.busy = true;
        self.confirmation_visible = false;
        self.status = "Checking current checkout before deletion...".into();
        if self.worktree_removed {
            self.ask_confirmation(host);
        } else {
            let primary = checkout.primary.clone();
            self.list_worktrees(&primary, Step::Recheck(checkout), host);
        }
    }

    fn ask_confirmation(&mut self, host: &mut Host<'_>) {
        self.confirming = true;
        self.deletion_failed = false;
        self.busy = false;
        host.request_render();
    }

    /// The second Delete. `confirming` stays set, so the confirmation remains on screen.
    fn delete(&mut self, original: Checkout, host: &mut Host<'_>) {
        self.busy = true;
        self.status = "Deleting worktree...".into();
        if self.worktree_removed {
            self.delete_branch(&original, host);
            return;
        }
        let base = match default_branch(&original.worktree.path, host) {
            Ok(base) => base,
            Err(message) => {
                self.fail(&message, host);
                return;
            },
        };
        // The configuration or the checkout may have changed since the view opened.
        if original.holds(Some(&base)) {
            self.refuse_base(&base, host);
            return;
        }
        let primary = original.primary.clone();
        let reference = format!("refs/heads/{base}");
        let step = Step::ResolveBase(Deletion {
            original,
            candidates: vec![],
            base,
            diagnostics: vec![],
        });
        let args = [
            "-C",
            &primary,
            "rev-parse",
            "--symbolic-full-name",
            &reference,
        ];
        self.git(&args, step, None, host);
    }

    fn refuse_base(&mut self, base: &str, host: &mut Host<'_>) {
        self.refuse(
            &format!(
                "This worktree has the base branch {base} checked out; worktree and branch \
                 preserved."
            ),
            host,
        );
    }

    fn fetch(&mut self, deletion: Deletion, host: &mut Host<'_>) {
        let primary = deletion.original.primary.clone();
        let base = &deletion.base;
        let refspec = format!("+refs/heads/{base}:refs/remotes/origin/{base}");
        let args = ["-C", &primary, "fetch", "--no-tags", "origin", &refspec];
        self.git(&args, Step::Fetch(deletion), Some(FETCH_TIMEOUT), host);
    }

    /// Compare the checkout with the confirmed one, then check that it is clean.
    fn verify(&mut self, deletion: Deletion, listed: &str, host: &mut Host<'_>) {
        let original = &deletion.original.worktree;
        let listed = worktrees(listed);
        let Some(index) = listed.iter().position(|entry| entry.path == original.path) else {
            self.refuse("The worktree disappeared; deletion was refused.", host);
            return;
        };
        let current = &listed[index];
        if index == 0 || current.head != original.head || current.branch != original.branch {
            self.refuse("The worktree identity changed; deletion was refused.", host);
            return;
        }
        let path = original.path.clone();
        let args = [
            "-C",
            &path,
            "status",
            "--porcelain",
            "--untracked-files=all",
        ];
        self.git(&args, Step::Status(deletion), None, host);
    }

    /// Look for commits that the next candidate does not contain.
    fn prove(&mut self, mut deletion: Deletion, host: &mut Host<'_>) {
        if deletion.candidates.is_empty() {
            let base = &deletion.base;
            self.refuse(
                &format!(
                    "Cannot verify commits merged into local {base} or freshly fetched \
                     origin/{base}; worktree and branch preserved.\n{}",
                    deletion.diagnostics.join("\n")
                ),
                host,
            );
            return;
        }
        let reference = deletion.candidates.remove(0);
        let primary = deletion.original.primary.clone();
        let range = format!("{reference}..{}", deletion.original.worktree.head);
        let args = ["-C", &primary, "rev-list", "--max-count=1", &range, "--"];
        let step = Step::Prove {
            deletion,
            reference,
        };
        self.git(&args, step, None, host);
    }

    fn delete_branch(&mut self, original: &Checkout, host: &mut Host<'_>) {
        let Some(branch) = &original.worktree.branch else {
            self.finish_deletion(host);
            return;
        };
        let reference = format!("refs/heads/{branch}");
        // The confirmed old value makes Git refuse a branch that has moved.
        let args = [
            "-C",
            &original.primary,
            "update-ref",
            "-d",
            &reference,
            &original.worktree.head,
        ];
        self.git(&args, Step::DeleteBranch, None, host);
    }

    fn finish_deletion(&mut self, host: &mut Host<'_>) {
        self.close(host);
        if !self.closed {
            // Nothing is left to delete. Only closing the pane can be retried.
            self.checkout = None;
            self.deletion_failed = false;
        }
    }

    fn fail(&mut self, message: &str, host: &mut Host<'_>) {
        self.status = format!("Deletion failed: {message}");
        self.last_failure = Some(self.status.clone());
        self.deletion_failed = true;
        self.confirming = false;
        self.busy = false;
        host.request_render();
    }

    fn refuse(&mut self, message: &str, host: &mut Host<'_>) {
        self.fail(&format!("Error: {message}"), host);
    }

    fn close(&mut self, host: &mut Host<'_>) {
        let command = self.pane.map(PluginCommand::CloseTerminalPane);
        self.leave(command, host);
    }

    fn restart(&mut self, host: &mut Host<'_>) {
        let command = self.pane.map(PluginCommand::RerunCommandPane);
        self.leave(command, host);
    }

    /// Act on the agent's pane, then close this view. A refusal keeps the view open.
    fn leave(&mut self, command: Option<PluginCommand>, host: &mut Host<'_>) {
        if let Some(Err(error)) = command.map(|command| host.command(command)) {
            self.status = error_text(error);
            self.busy = false;
            // The confirmation would hide the error.
            self.confirming = false;
            host.request_render();
            return;
        }
        self.closed = true;
        if let Err(error) = host.command(PluginCommand::CloseSelf) {
            host.log(&error.to_string());
        }
    }

    fn key_pressed(&mut self, key: &KeyWithModifier, host: &mut Host<'_>) {
        if self.busy || !key.key_modifiers.is_empty() {
            return;
        }
        match (key.bare_key, &self.checkout) {
            (BareKey::Delete, Some(checkout)) => {
                let checkout = checkout.clone();
                if !self.confirming {
                    self.prepare_confirmation(checkout, host);
                } else if self.confirmation_visible {
                    self.delete(checkout, host);
                }
            },
            (BareKey::Esc, _) if self.confirming => {
                self.confirming = false;
                self.deletion_failed = self.worktree_removed;
                self.status = if self.worktree_removed {
                    self.last_failure
                        .clone()
                        .unwrap_or_else(|| "Cleanup is incomplete.".into())
                } else {
                    EXITED.into()
                };
            },
            (BareKey::Esc, _) => self.close(host),
            (BareKey::Enter, _) if !self.confirming && !self.worktree_removed => {
                self.restart(host);
            },
            _ => {},
        }
    }

    /// The confirmation, and whether all of it fits.
    fn confirmation(
        &self,
        checkout: &Checkout,
        rows: usize,
        columns: usize,
    ) -> (Vec<String>, bool) {
        let Worktree { path, head, branch } = &checkout.worktree;
        let question = if self.worktree_removed {
            "Worktree removed. Delete remaining branch?"
        } else {
            "Delete worktree and branch?"
        };
        let branch = branch.as_deref().unwrap_or("detached HEAD (checkout only)");
        let checkout = [
            format!("Worktree: {path}"),
            format!("Branch: {branch}"),
            format!("Revision: {head}"),
        ];
        let mut lines = wrap_all(
            [question]
                .into_iter()
                .chain(checkout.iter().map(String::as_str)),
            columns,
        );
        let conditions = wrap_all(
            [
                "Deletion requires a clean worktree and commits merged into the local base \
                 branch or its freshly fetched origin branch.",
                "Delete again: confirm deletion. Esc: cancel.",
            ],
            columns,
        );
        if !self.worktree_removed {
            let left = rows.saturating_sub(lines.len() + conditions.len());
            lines.extend(wrap_all(
                self.ignored.describe(left, columns).as_deref(),
                columns,
            ));
        }
        lines.extend(conditions);
        let visible = columns > 0 && lines.len() <= rows;
        if !visible {
            let footer = wrap_all(
                ["Deletion disabled: enlarge pane to review.", "Esc: cancel."],
                columns,
            );
            lines.truncate(rows.saturating_sub(footer.len()));
            lines.extend(footer);
        }
        (lines, visible)
    }

    fn controls(&self) -> Vec<&'static str> {
        if self.busy {
            return vec!["Waiting for this operation to finish..."];
        }
        match (self.deletion_failed, self.worktree_removed) {
            (true, true) => vec![
                "Worktree removed; branch cleanup remains.",
                "Delete: retry cleanup  Esc: close pane",
            ],
            (true, false) => vec![
                "Worktree cleanup is incomplete.",
                "Enter: restart agent",
                "Delete: retry cleanup  Esc: close pane",
            ],
            // Cleanup finished, but the host refused to close the agent's pane.
            (false, true) => vec!["Esc: close pane"],
            (false, false) => {
                let mut controls = vec!["Enter: restart agent  Esc: close pane"];
                if self.checkout.is_some() {
                    controls.push("Delete: Delete worktree & branch and close pane");
                }
                controls
            },
        }
    }

    fn overview(&self, rows: usize, columns: usize) -> Vec<String> {
        let directory = self.directory.as_deref().unwrap_or("unknown");
        let directory = format!("Directory: {directory}");
        let status = self.status.split('\n').filter(|line| !line.is_empty());
        let mut lines = wrap_all(status.chain([directory.as_str()]), columns);
        let controls = wrap_all(self.controls(), columns);
        // Keep the controls on screen when the status is long.
        lines.truncate(rows.saturating_sub(controls.len()));
        lines.extend(controls);
        lines
    }
}

impl Plugin for AgentExit {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn pane(_: &BTreeMap<String, String>) -> bool {
        true
    }

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.pane = configuration
            .get("agent_pane_id")
            .and_then(|id| id.parse().ok())
            .map(TerminalId::new);
        self.directory = configuration.get("agent_cwd").cloned();
        let events = [
            EventType::Key,
            EventType::RunCommandResult,
            EventType::Timer,
            EventType::ModeUpdate,
        ];
        if let Err(error) = host.command(PluginCommand::Subscribe(events.into())) {
            self.status = error_text(error);
            return;
        }
        let target = configuration.get("agent_target").map(String::as_str);
        let directory = match self.directory.clone() {
            Some(directory) if !directory.is_empty() && target != Some("ssh") => directory,
            _ => {
                self.status = "No local checkout is available.".into();
                return;
            },
        };
        match read_project(&directory, host) {
            Ok((_, Some(error))) => self.status = error,
            Ok((branch, None)) => self.base = Some(base_branch(branch)),
            Err(message) => self.status = message,
        }
        if matches!(target, Some("local" | "bubblewrap")) {
            let args = [
                "-C",
                &directory,
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
            ];
            self.git(&args, Step::InspectRoot, None, host);
        } else {
            self.status = "Checkout identity is unavailable.".into();
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if self.closed {
            return false;
        }
        match event {
            Event::Key(key) => {
                self.key_pressed(&key, host);
                return true;
            },
            Event::RunCommandResult(code, stdout, stderr, context) => {
                self.command_finished(code, &stdout, &stderr, &context, host);
            },
            Event::Timer(_) => self.timer_fired(host),
            Event::ModeUpdate(mode) => return theme_changed(&mut self.theme, &mode),
            _ => {},
        }
        false
    }

    fn render(&mut self, rows: usize, columns: usize, _: &mut Host<'_>) -> String {
        let (lines, visible) = match &self.checkout {
            Some(checkout) if self.confirming => self.confirmation(checkout, rows, columns),
            _ => (self.overview(rows, columns), false),
        };
        self.confirmation_visible = visible;
        lines
            .iter()
            .take(rows)
            .enumerate()
            .map(|(row, line)| {
                let text = Text::new(truncate_with_ellipsis(line, columns, ""));
                serialize_text_with_coordinates(&text, 0, row, Some(columns), Some(1))
            })
            .collect()
    }
}

fn set_timeout(after: Duration, host: &mut Host<'_>) -> Result<(), Error> {
    let seconds = FractionalSeconds::new(after.as_secs_f64());
    host.command(PluginCommand::SetTimeout(seconds)).map(|_| ())
}

fn error_text(error: Error) -> String {
    format!("Error: {}", error.into_user().to_string().trim())
}

/// The configured base branch and any error in the project's configuration.
fn read_project(
    directory: &str,
    host: &mut Host<'_>,
) -> Result<(Option<String>, Option<String>), String> {
    let command = PluginCommand::ProjectConfigRead {
        directory: directory.into(),
    };
    let snapshot = host
        .call(command, |reply| match reply {
            TypedReply::ProjectConfig(snapshot) => Some(snapshot),
            _ => None,
        })
        .map_err(error_text)?;
    let error = snapshot.error.filter(|error| !error.is_empty());
    Ok((snapshot.config.default_branch, error))
}

fn default_branch(directory: &str, host: &mut Host<'_>) -> Result<String, String> {
    match read_project(directory, host)? {
        (_, Some(error)) => Err(format!("Error: {error}")),
        (branch, None) => Ok(base_branch(branch)),
    }
}

fn base_branch(configured: Option<String>) -> String {
    configured.unwrap_or_else(|| "main".into())
}

/// Parse `git worktree list --porcelain -z`. Entries without a HEAD are left out.
fn worktrees(output: &str) -> Vec<Worktree> {
    let mut listed = vec![];
    let (mut path, mut head, mut branch) = (None, None, None);
    for field in output.split('\0').chain([""]) {
        if field.is_empty() {
            let entry = (path.take(), head.take(), branch.take());
            if let (Some(path), Some(head), branch) = entry {
                listed.push(Worktree { path, head, branch });
            }
        } else if let Some(value) = field.strip_prefix("worktree ") {
            path = Some(value.to_owned()).filter(|path| !path.is_empty());
        } else if let Some(value) = field.strip_prefix("HEAD ") {
            head = Some(value.to_owned()).filter(|head| !head.is_empty());
        } else if let Some(value) = field.strip_prefix("branch refs/heads/") {
            branch = Some(value.to_owned());
        }
    }
    listed
}

/// Find `path` in the list, unless it is the main worktree, which Git lists first.
fn secondary(listed: Vec<Worktree>, path: &str) -> Option<Checkout> {
    let primary = listed.first()?.path.clone();
    let worktree = listed.into_iter().find(|entry| entry.path == path)?;
    (worktree.path != primary).then_some(Checkout { worktree, primary })
}

fn wrap_all<'a>(lines: impl IntoIterator<Item = &'a str>, columns: usize) -> Vec<String> {
    lines
        .into_iter()
        .flat_map(|line| wrap(line, columns.max(1)))
        .collect()
}

#[cfg(test)]
#[path = "unit/agent_exit.rs"]
mod tests;
