use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use yinz_types::in_band_resize::WeakInBandResize;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::TerminalSize;

use yinz_runtime::channels;
use yinz_runtime::errors::prelude::*;
use yinz_types::diagnostics::ContextType;

use crate::route::NotificationEnd;
use crate::thread_bus::Bus;

// we separate these instruction to a different thread because some programs get deadlocked if
// you write into their STDIN while reading from their STDOUT (I'm looking at you, vim)
// while the same has not been observed to happen with resizes, it could conceivably happen and we have this
// here anyway, so
#[derive(Debug, Clone, strum_macros::IntoStaticStr)]
pub enum PtyWriteInstruction {
    ManagedTerminalPlaced {
        terminal_id: TerminalId,
        generation: u64,
        decision: crate::route::ManagedPlacementDecision,
    },
    MigrationBarrier {
        deadline: std::time::Instant,
        reply: crossbeam::channel::Sender<Result<(), String>>,
    },
    /// Drop input from a failed launch before allowing a retry to start.
    CancelWrites {
        terminal_id: TerminalId,
        generation: u64,
    },
    Write(Vec<u8>, TerminalId, Option<NotificationEnd>),
    RetainAgentTheme(TerminalId, yinz_types::agent::theme::AgentThemeEvent),
    RedrawPty(TerminalId, u16, u16, Option<u16>, Option<u16>),
    ResizePty(TerminalId, u16, u16, Option<u16>, Option<u16>),
    /// Report the size to a program that asked for in-band resize, once the PTY has it.
    ReportPtySize {
        terminal_id: TerminalId,
        /// The pane's size, for a PTY that this writer has not resized yet.
        size: TerminalSize,
        in_band_resize: WeakInBandResize,
    },
    TerminalPlaced {
        terminal_id: TerminalId,
        generation: u64,
        placement: Option<(
            yinz_types::pane_size::TerminalSize,
            yinz_types::internal_ids::TabId,
        )>,
    },
    StartCachingResizes,
    ApplyCachedResizes,
    Exit,
}

/// Maximum pending bytes per terminal before dropping the buffer.
const MAX_PENDING_BYTES: usize = 10 * 1024 * 1024;

/// When pending writes exist, poll for new instructions with this timeout
/// before retrying the drain. Keeps the thread responsive to new instructions
/// while still retrying stuck terminals.
const PENDING_DRAIN_TIMEOUT: Duration = Duration::from_millis(10);

/// A chunk of bytes waiting to be written to a terminal's stdin.
struct PendingWrite {
    bytes: Vec<u8>,
    offset: usize,
    _completion: Option<NotificationEnd>,
}

impl PendingWrite {
    fn fail(&mut self, error: &str) {
        if let Some(mut completion) = self._completion.take() {
            completion.set_error_message(error.to_owned());
        }
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        self.fail("PTY write did not finish");
    }
}

type PendingWrites = HashMap<TerminalId, VecDeque<PendingWrite>>;

fn queue_write(
    pending: &mut PendingWrites,
    terminal_id: TerminalId,
    bytes: Vec<u8>,
    mut completion: Option<NotificationEnd>,
) {
    let queue = pending.entry(terminal_id).or_default();
    let queued: usize = queue
        .iter()
        .map(|w| w.bytes.len().saturating_sub(w.offset))
        .sum();
    if queued + bytes.len() > MAX_PENDING_BYTES {
        log::error!(
            "dropping write buffer for terminal {} \
             ({} + {} bytes exceeds {} limit)",
            terminal_id,
            queued,
            bytes.len(),
            MAX_PENDING_BYTES,
        );
        let error = "PTY write queue overflow".to_owned();
        for write in queue.iter_mut() {
            write.fail(&error);
        }
        if let Some(completion) = &mut completion {
            completion.set_error_message(error.clone());
        }
        queue.clear();
    } else {
        queue.push_back(PendingWrite {
            bytes,
            offset: 0,
            _completion: completion.take_if(|completion| !completion.completes_when_queued()),
        });
        // Interactive input is answered here: its client must not wait for a
        // program to read.
        drop(completion);
    }
}

/// The sizes that PTYs really have, and the in-band reports waiting for a resize batch.
#[derive(Default)]
struct PtySizes {
    /// `None` after a failed resize. A terminal that an earlier server sized has no entry.
    applied: HashMap<TerminalId, Option<TerminalSize>>,
    batched: HashMap<TerminalId, TerminalSize>,
    reports: HashMap<TerminalId, (TerminalSize, WeakInBandResize)>,
}

impl PtySizes {
    fn record(&mut self, terminal_id: TerminalId, size: TerminalSize, succeeded: bool) {
        // A collapsed pane's PTY keeps the size it had.
        if size.is_positive() {
            self.applied.insert(terminal_id, succeeded.then_some(size));
        }
    }

    /// A new PTY starts with the size it was placed at, unless a resize came first.
    fn placed(&mut self, placement: &crate::pty::PtyInstruction) {
        use crate::pty::PtyInstruction;
        use crate::route::ManagedPlacementDecision;
        let (terminal_id, size) = match placement {
            PtyInstruction::TerminalPlaced {
                terminal_id,
                placement: Some((size, _)),
                ..
            }
            | PtyInstruction::ManagedTerminalPlaced {
                terminal_id,
                decision: ManagedPlacementDecision::Accepted { size, .. },
                ..
            } => (*terminal_id, *size),
            _ => return,
        };
        let applied = self.applied.entry(terminal_id).or_default();
        *applied = applied.or(Some(size));
    }

    fn apply_batch(&mut self, os_input: &mut dyn crate::os_input_output::ServerOsApi) {
        let applied = os_input.apply_cached_resizes();
        for (terminal_id, size) in std::mem::take(&mut self.batched) {
            let succeeded = applied.contains(&(terminal_id, size.cols, size.rows));
            self.record(terminal_id, size, succeeded);
        }
    }

    fn send_reports(&mut self, pending: &mut PendingWrites) {
        for (terminal_id, (requested, in_band_resize)) in self.reports.drain() {
            let size = match self.applied.get(&terminal_id) {
                Some(applied) => *applied,
                None => Some(requested),
            };
            if let Some(size) = size
                && let Some(in_band_resize) = in_band_resize.upgrade()
                && let Some(report) = in_band_resize.report(size)
            {
                queue_write(pending, terminal_id, report, None);
            }
        }
    }
}

pub fn pty_writer_main(bus: Bus<PtyWriteInstruction>) -> Result<()> {
    let err_context = || "failed to write to pty".to_string();
    let mut pending = PendingWrites::new();
    let mut sizes = PtySizes::default();
    let mut caching = false;
    let mut placements = Vec::new();
    let mut migration_barriers: Vec<(
        std::time::Instant,
        crossbeam::channel::Sender<Result<(), String>>,
    )> = Vec::new();

    loop {
        // If we have pending writes, use a short timeout so we can keep
        // draining. Otherwise, block until a new instruction arrives.
        let has_pending = pending.values().any(|q| !q.is_empty()) || !migration_barriers.is_empty();
        let event = if has_pending {
            match bus.recv_timeout(PENDING_DRAIN_TIMEOUT) {
                Ok(pair) => Some(pair),
                Err(channels::RecvTimeoutError::Timeout) => None,
                Err(channels::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        } else {
            Some(bus.recv().with_context(err_context)?)
        };

        let mut os_input = bus
            .os_input
            .clone()
            .context("no OS input API found")
            .with_context(err_context)?;
        let os_input = os_input.as_mut();

        // Process the instruction if we received one
        if let Some((event, mut err_ctx)) = event {
            yinz_runtime::errors::add_call(&mut err_ctx, ContextType::PtyWrite((&event).into()));
            match event {
                PtyWriteInstruction::MigrationBarrier { deadline, reply } => {
                    migration_barriers.push((deadline, reply))
                },
                PtyWriteInstruction::CancelWrites {
                    terminal_id,
                    generation,
                } => {
                    if let Some(mut queue) = pending.remove(&terminal_id) {
                        for write in &mut queue {
                            write.fail("command failed to start; pending PTY write cancelled");
                        }
                    }
                    bus.senders
                        .send_to_pty(crate::pty::PtyInstruction::StartupWritesCancelled {
                            terminal_id,
                            generation,
                        })
                        .context("acknowledge cancelled startup writes")?;
                },
                PtyWriteInstruction::Write(bytes, terminal_id, completion) => {
                    queue_write(&mut pending, terminal_id, bytes, completion);
                },
                PtyWriteInstruction::ResizePty(
                    terminal_id,
                    columns,
                    rows,
                    width_in_pixels,
                    height_in_pixels,
                ) => {
                    let resize_result = os_input
                        .set_terminal_size_using_terminal_id(
                            terminal_id,
                            columns,
                            rows,
                            width_in_pixels,
                            height_in_pixels,
                        )
                        .with_context(err_context);
                    let size = TerminalSize {
                        cols: columns,
                        rows,
                        width_in_pixels,
                        height_in_pixels,
                    };
                    if caching {
                        sizes.batched.insert(terminal_id, size);
                    } else {
                        sizes.record(terminal_id, size, resize_result.is_ok());
                    }
                    resize_result.non_fatal();
                },
                PtyWriteInstruction::ReportPtySize {
                    terminal_id,
                    size,
                    in_band_resize,
                } => {
                    sizes.reports.insert(terminal_id, (size, in_band_resize));
                },
                PtyWriteInstruction::RedrawPty(id, cols, rows, width, height) => {
                    if caching {
                        sizes.apply_batch(os_input);
                    }
                    let nudge = if cols == 1 { 2 } else { cols.saturating_sub(1) };
                    os_input
                        .set_terminal_size_using_terminal_id(id, nudge, rows, None, None)
                        .context("nudge pane size for redraw")
                        .non_fatal();
                    let restored = os_input
                        .set_terminal_size_using_terminal_id(id, cols, rows, width, height)
                        .context("restore pane size after redraw");
                    let size = TerminalSize {
                        cols,
                        rows,
                        width_in_pixels: width,
                        height_in_pixels: height,
                    };
                    sizes.record(id, size, restored.is_ok());
                    restored.non_fatal();
                    if caching {
                        os_input.cache_resizes();
                    }
                },
                PtyWriteInstruction::RetainAgentTheme(terminal_id, event) => {
                    os_input
                        .retain_agent_theme(terminal_id, event)
                        .context("retain learned agent palette")
                        .non_fatal();
                },
                PtyWriteInstruction::ManagedTerminalPlaced {
                    terminal_id,
                    generation,
                    decision,
                } => {
                    // The ID may have belonged to a closed pane.
                    sizes.applied.remove(&terminal_id);
                    placements.push(crate::pty::PtyInstruction::ManagedTerminalPlaced {
                        terminal_id,
                        generation,
                        decision,
                    });
                },
                PtyWriteInstruction::TerminalPlaced {
                    terminal_id,
                    generation,
                    placement,
                } => {
                    // The ID may have belonged to a closed pane.
                    sizes.applied.remove(&terminal_id);
                    placements.push(crate::pty::PtyInstruction::TerminalPlaced {
                        terminal_id,
                        generation,
                        placement,
                    });
                },
                PtyWriteInstruction::StartCachingResizes => {
                    // we do this because there are some logic traps inside the screen/tab/layout code
                    // the cause multiple resizes to be sent to the pty - while the last one is always
                    // the correct one, many programs and shells debounce those (I guess due to the
                    // trauma of dealing with GUI resizes of the controlling terminal window), and this
                    // then causes glitches and missing redraws
                    // so we do this to play nice and always only send the last resize instruction to
                    // each pane
                    // the logic for this happens in the main Screen event loop
                    if !caching {
                        os_input.cache_resizes();
                    }
                    caching = true;
                },
                PtyWriteInstruction::ApplyCachedResizes => {
                    sizes.apply_batch(os_input);
                    caching = false;
                },
                PtyWriteInstruction::Exit => {
                    return Ok(());
                },
            }
        }

        if !caching {
            for placement in placements.drain(..) {
                sizes.placed(&placement);
                bus.senders
                    .send_to_pty(placement)
                    .context("acknowledge terminal placement after resizing")?;
            }
            sizes.send_reports(&mut pending);
        }

        // Drain pending writes — one pass across all terminals.
        // For each terminal, write as much as the kernel accepts without
        // blocking, then move on to the next terminal.
        let terminal_ids: Vec<TerminalId> = pending.keys().copied().collect();
        for tid in terminal_ids {
            let queue = match pending.get_mut(&tid) {
                Some(q) if !q.is_empty() => q,
                _ => continue,
            };

            while let Some(front) = queue.front_mut() {
                let remaining = front.bytes.get(front.offset..).unwrap_or_default();
                if remaining.is_empty() {
                    front._completion.take();
                    queue.pop_front();
                    continue;
                }
                match os_input.write_to_tty_stdin(tid, remaining) {
                    Ok(0) => break, // EAGAIN — move to next terminal
                    Ok(n) => {
                        front.offset = front.offset.saturating_add(n);
                        if front.offset >= front.bytes.len() {
                            front._completion.take();
                            queue.pop_front();
                        }
                    },
                    Err(e) => {
                        // Terminal error (EBADF, EIO, etc) — clear its queue
                        let error = format!("PTY write failed: {e}");
                        for write in queue.iter_mut() {
                            write.fail(&error);
                        }
                        Err::<(), _>(e).with_context(err_context).non_fatal();
                        queue.clear();
                        break;
                    },
                }
            }
        }
        pending.retain(|_, q| !q.is_empty());
        migration_barriers.retain(|(deadline, reply)| {
            if pending.is_empty() && placements.is_empty() {
                let _ = reply.send(Ok(()));
                false
            } else if std::time::Instant::now() >= *deadline {
                let _ = reply.send(Err(
                    "terminal input is still pending; migration refused before release".into(),
                ));
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
#[path = "./unit/pty_writer_tests.rs"]
mod pty_writer_tests;
