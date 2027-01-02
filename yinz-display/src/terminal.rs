//! The pane's terminal while an app has the user's keys.
use anyhow::Context;
use nix::{
    sys::termios::{cfmakeraw, tcflush, tcgetattr, tcsetattr, FlushArg, SetArg, Termios},
    unistd::{getpgrp, tcgetpgrp},
};
use std::{
    fs::File,
    io::Write,
    os::fd::{AsFd, OwnedFd},
};

/// Ask for a sequence that tells each key from any other (the kitty keyboard protocol), and for
/// marks around pastes.
const TAKE: &[u8] = b"\x1b[>1u\x1b[?2004h";
const GIVE_BACK: &[u8] = b"\x1b[?2004l\x1b[<1u";

/// A terminal that sends every key instead of acting on some, and shows none. Dropping it gives
/// the terminal back as it was, and discards what nobody has read.
pub(crate) struct Terminal {
    terminal: File,
    before: Termios,
}

impl Terminal {
    /// Take the terminal that is this process's standard input. None if that is no terminal, or
    /// if another program has it, such as the shell that runs this one in the background.
    pub(crate) fn take() -> anyhow::Result<Option<Self>> {
        let terminal = std::io::stdin();
        if !is_ours(&terminal) {
            return Ok(None);
        }
        let terminal = terminal.as_fd().try_clone_to_owned();
        let terminal = File::from(terminal.context("open the terminal again")?);
        let before = tcgetattr(&terminal).context("read the modes of the terminal")?;
        let mut modes = before.clone();
        cfmakeraw(&mut modes);
        // Only the input changes.
        modes.output_flags = before.output_flags;
        tcsetattr(&terminal, SetArg::TCSADRAIN, &modes)
            .context("change the modes of the terminal")?;
        let taken = Self { terminal, before };
        (&taken.terminal)
            .write_all(TAKE)
            .context("ask the terminal for every key")?;
        Ok(Some(taken))
    }

    /// The terminal, to read from.
    pub(crate) fn input(&self) -> anyhow::Result<OwnedFd> {
        let input = self.terminal.as_fd().try_clone_to_owned();
        input.context("share the terminal")
    }

    fn give_back(&self) -> anyhow::Result<()> {
        let written = (&self.terminal).write_all(GIVE_BACK);
        // This also discards what was typed.
        tcsetattr(&self.terminal, SetArg::TCSAFLUSH, &self.before).context("restore its modes")?;
        written.context("end the modes of the keyboard")
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // The pane can be gone. Any program that has the terminal now has set its own modes.
        if is_ours(&self.terminal)
            && let Err(error) = self.give_back()
        {
            log::warn!("could not give the terminal back: {error:#}");
        }
    }
}

/// Whether this process may read from this terminal and change it. Only one that runs in the
/// foreground may.
fn is_ours(terminal: impl AsFd) -> bool {
    tcgetpgrp(terminal) == Ok(getpgrp())
}

/// Discard what the user typed and no program has read. They could not see it below an app that
/// did not get it, and the shell would run it.
pub(crate) fn discard_typed_text() {
    let terminal = std::io::stdin();
    // In the background, the text is for the program that has the terminal.
    if !is_ours(&terminal) {
        return;
    }
    if let Err(error) = tcflush(&terminal, FlushArg::TCIFLUSH) {
        log::warn!("could not discard what was typed over the app: {error}");
    }
}
