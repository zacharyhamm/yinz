//! Reads the app's keys from a terminal.
use super::Display;
use crate::decoder::Decoder;
use anyhow::anyhow;
use smithay::reexports::{
    calloop::{
        generic::Generic,
        timer::{TimeoutAction, Timer},
        Interest, Mode, PostAction, RegistrationToken,
    },
    rustix::{
        event::{poll, PollFd, PollFlags, Timespec},
        io::{read, Errno},
    },
};
use std::{os::fd::OwnedFd, rc::Rc, time::Duration};

/// How long the start of a sequence waits for the rest before it is a key of its own. The client
/// of a session waits as long.
const ALONE: Duration = Duration::from_millis(50);
/// How many keys wait for the app before the rest stays in the terminal, as for any program that
/// does not read.
const MOST_KEYS: usize = 4096;

pub(super) struct Typing {
    terminal: Rc<OwnedFd>,
    source: RegistrationToken,
    decoder: Decoder,
    /// How often something was read.
    reads: u64,
    /// The source is off, because enough keys wait.
    paused: bool,
}

impl Display {
    /// Take the app's keys from this terminal, which sends each of them at once. The display is
    /// its only reader.
    pub(crate) fn read_keys_from(&mut self, terminal: OwnedFd) -> anyhow::Result<()> {
        let terminal = Rc::new(terminal);
        let source = Generic::new(terminal.clone(), Interest::READ, Mode::Level);
        let source = self
            .timers
            .insert_source(source, |_, _, display| Ok(display.read_keys()))
            // The error holds the source, which cannot be shared with `anyhow`.
            .map_err(|error| anyhow!("watch the terminal: {}", error.error))?;
        self.typing = Some(Typing {
            terminal,
            source,
            decoder: Decoder::default(),
            reads: 0,
            paused: false,
        });
        Ok(())
    }

    fn read_keys(&mut self) -> PostAction {
        let Some(typing) = &mut self.typing else {
            return PostAction::Remove;
        };
        let mut bytes = [0; 4096];
        let count = match read(&typing.terminal, &mut bytes) {
            Ok(count) if count > 0 => count,
            Err(Errno::INTR | Errno::WOULDBLOCK) => return PostAction::Continue,
            // The pane is closing.
            Ok(_) | Err(_) => {
                self.typing = None;
                return PostAction::Remove;
            },
        };
        typing.reads += 1;
        let keys = typing.decoder.feed(&bytes[..count]);
        let waits = typing.decoder.may_end();
        for key in keys {
            self.type_key(key);
        }
        if waits {
            self.end_sequence_later();
        }
        if self.waiting_keys() < MOST_KEYS {
            return PostAction::Continue;
        }
        if let Some(typing) = &mut self.typing {
            typing.paused = true;
        }
        PostAction::Disable
    }

    /// Take what was read last for a key if nothing follows it.
    fn end_sequence_later(&mut self) {
        let Some(Typing { reads, .. }) = self.typing else {
            return;
        };
        let end = move |_, _: &mut (), display: &mut Self| {
            if let Some(typing) = &mut display.typing
                // What comes next has not been read if this process was held up.
                && typing.reads == reads
                && !has_more(&typing.terminal)
                && let Some(key) = typing.decoder.end()
            {
                display.type_key(key);
            }
            TimeoutAction::Drop
        };
        if let Err(error) = self.timers.insert_source(Timer::from_duration(ALONE), end) {
            log::warn!("could not wait for the rest of a key: {error}");
        }
    }

    /// Read on once the app has taken enough keys.
    pub(super) fn resume_reading(&mut self) {
        let waiting = self.waiting_keys();
        let Some(typing) = self.typing.as_mut().filter(|typing| typing.paused) else {
            return;
        };
        if waiting > MOST_KEYS / 2 {
            return;
        }
        typing.paused = false;
        if let Err(error) = self.timers.enable(&typing.source) {
            log::warn!("no more keys for {}: {error}", self.app.name());
        }
    }
}

fn has_more(terminal: &OwnedFd) -> bool {
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut [PollFd::new(terminal, PollFlags::IN)], Some(&now)).is_ok_and(|ready| ready > 0)
}
