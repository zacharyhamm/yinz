//! Paste reads that cannot run on the window thread. In clipboard publisher mode a paste
//! waits for the window's own earlier copies and then reads through the isolated reader,
//! so it runs on one worker and posts [`PASTE_WAKE`] with its text.
use super::*;

/// A read that returns the text to paste, or `None` after reporting why there is none.
pub(crate) type PasteJob = Box<dyn FnOnce() -> Option<String> + Send>;

#[derive(Default)]
struct Slot {
    busy: bool,
    /// The connection that asked and the text read for it.
    done: Option<(u64, String)>,
}

/// At most one paste read in flight; a gesture while one runs is ignored.
#[derive(Default)]
pub(super) struct PasteWorker(Arc<Mutex<Slot>>);

impl PasteWorker {
    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            dead_code,
            reason = "only the Linux clipboard publisher defers paste reads"
        )
    )]
    pub(super) fn start(&self, connection: u64, read: PasteJob, wake: &ReaderWake) {
        let Ok(mut slot) = self.0.lock() else {
            return;
        };
        if slot.busy {
            log::info!("a clipboard paste is already being read; ignoring this one");
            return;
        }
        slot.busy = true;
        drop(slot);
        let shared = self.0.clone();
        let wake = wake.clone();
        let spawned = std::thread::Builder::new()
            .name("native-clipboard-paste".into())
            .spawn(move || {
                let text = read();
                if let Ok(mut slot) = shared.lock() {
                    slot.busy = false;
                    slot.done = text.map(|text| (connection, text));
                }
                wake(PASTE_WAKE);
            });
        if let Err(error) = spawned {
            report!("could not start the clipboard paste reader: {}", error);
            if let Ok(mut slot) = self.0.lock() {
                slot.busy = false;
            }
        }
    }

    pub(super) fn take(&self) -> Option<(u64, String)> {
        self.0.lock().ok()?.done.take()
    }

    #[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
    pub(crate) fn busy(&self) -> bool {
        self.0.lock().is_ok_and(|slot| slot.busy)
    }
}
