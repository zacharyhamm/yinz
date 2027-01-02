//! Read independent raw images from a single PTY read in parallel. Only the
//! file I/O runs ahead. The grid still executes every command, cursor move
//! and reply at the same point in the stream.
use super::*;
use crate::kitty_graphics::interceptor::{KittyApcInterceptor, Piece};
use crate::parallel;
use std::borrow::Cow;
use std::collections::HashSet;

type Parsed = Result<KittyCommand, KittyError>;

/// Scoped to one call to the interceptor's `split`. Keep the original command
/// with each result so a skipped or unexpected APC cannot receive its pixels.
#[derive(Default)]
pub struct KittyUploadBatch<'a>(std::vec::IntoIter<(&'a [u8], Option<Parsed>)>);

impl<'a> KittyUploadBatch<'a> {
    pub(super) fn next(&mut self, raw: &[u8]) -> Option<Parsed> {
        let (expected, result) = self.0.next()?;
        if expected != raw {
            self.0 = Default::default();
            return None;
        }
        result
    }

    pub(super) fn read(
        &mut self,
        first: &KittyCommand,
        name: Option<&[u8]>,
        following: &'a [u8],
    ) -> Option<Parsed> {
        if matches!(first.medium, KittyMedium::Direct) {
            return None;
        }
        let mut objects = HashSet::new();
        #[cfg(unix)]
        let mut files = HashSet::new();
        let mut total = 0;
        let mut jobs = Vec::new();
        let mut results = Vec::new();
        let mut add = |command: KittyCommand, name: Vec<u8>| {
            let Some(size @ 1..=8_388_608) = command.raw_size() else {
                return false;
            };
            if command.medium != first.medium
                || command.more_chunks
                || !matches!(
                    command.action,
                    KittyAction::Transmit | KittyAction::TransmitAndDisplay | KittyAction::Frame
                )
                || total + size > 32 * 1024 * 1024
                || jobs.len() == 256
            {
                return false;
            }
            // A shared object disappears on read. Only distinct POSIX names
            // are independent. Never mix ordinary paths and unlinking media.
            match command.medium {
                KittyMedium::File => {},
                KittyMedium::SharedMemory => {
                    if !name.starts_with(b"/")
                        || name[1..].contains(&b'/')
                        || !objects.insert(name.clone())
                    {
                        return false;
                    }
                },
                #[cfg(unix)]
                KittyMedium::TempFile => {
                    // The sequential path handles symlinks and repeated names.
                    // Two aliases of one file must not race an unlink.
                    use std::os::unix::fs::MetadataExt;
                    let Ok(path) = std::str::from_utf8(&name) else {
                        return false;
                    };
                    let Ok(file) = std::fs::symlink_metadata(path) else {
                        return false;
                    };
                    if !file.is_file() || !files.insert((file.dev(), file.ino())) {
                        return false;
                    }
                },
                _ => return false,
            }
            total += size;
            jobs.push((command, name));
            true
        };
        if !add(first.clone(), name?.to_vec()) {
            return None;
        }
        let mut interceptor = KittyApcInterceptor::new();
        for piece in interceptor.split(following) {
            match piece {
                Piece::CaptureStarted => {},
                Piece::Run(run) if cursor_move(run) => {},
                Piece::Captured(Cow::Borrowed(raw)) => {
                    let (control, payload) = split_control_payload(raw);
                    let Ok(command) = parse_control_data(control) else {
                        break;
                    };
                    if command.medium != first.medium {
                        break;
                    }
                    let Ok(name) = decode_base64(unpadded(payload)) else {
                        break;
                    };
                    if !add(command, name) {
                        break;
                    }
                    results.push((raw, None));
                },
                _ => break,
            }
        }
        if jobs.len() < 2 {
            return None;
        }
        // Keep the lookahead results even for a single worker. Otherwise
        // a read of many small tiles would reparse each suffix in turn.
        let workers = parallel::workers(total, 4 * 1024 * 1024).min(jobs.len());
        let mut first_result = None;
        let slots =
            std::iter::once(&mut first_result).chain(results.iter_mut().map(|(_, slot)| slot));
        parallel::for_each(
            jobs.into_iter().zip(slots),
            workers,
            |((command, name), result)| {
                *result = Some(run_payload_pipeline(command, Some(name), false));
            },
        );
        self.0 = results.into_iter();
        first_result
    }
}

/// Never look through a query, a mode change, text or a partial escape.
fn cursor_move(bytes: &[u8]) -> bool {
    matches!(bytes, [0x1b, b'[', parameters @ .., b'A'..=b'H' | b'f' | b'd']
        if parameters.iter().all(|b| matches!(b, b'0'..=b'9' | b';')))
}
