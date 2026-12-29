//! The `background_image` that a fullscreen window shows behind its see-through background.
//!
//! There is usually no desktop to see behind a fullscreen window, so the image takes its place.
//! The renderer blends it with the scene, which also works on a display without transparent
//! surfaces.
//!
//! A worker reads the file when the window first needs it, and after a reload of the
//! configuration if the file changed. Until it is done the window looks as it does without one.

use super::*;
use crate::render::image_io::{self, Image};
use std::path::{Path, PathBuf};

pub(super) const BACKGROUND_WAKE: u64 = u64::MAX - 4;

/// The longest side of an image in pixels. One this large takes 256 MiB.
const MOST_PIXELS: u32 = 8192;

/// The file an image was read from, as it was then.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    path: PathBuf,
    modified: Option<SystemTime>,
    length: u64,
}

/// What a worker found: `None` if the file is still the known one.
type Outcome = Result<Option<(Source, Image)>>;

#[derive(Default)]
pub(super) struct Background {
    /// Whether the file was looked at since the settings were last read.
    checked: bool,
    loading: Option<Receiver<Outcome>>,
    /// The file whose image the renderer has.
    loaded: Option<Source>,
    shown: bool,
}

impl Background {
    /// Whether the image shows, as of the last [`App::place_background`]. It stays the same
    /// while a frame is drawn, so all parts of the frame agree.
    pub(super) fn shown(&self) -> bool {
        self.shown
    }
}

/// The file that the setting names. A relative path would depend on where the window was started.
fn resolve(configured: &str, home: Option<&Path>) -> Result<PathBuf> {
    let path = match configured.strip_prefix("~/") {
        // `join` would drop the home directory for a rest that starts with another slash.
        Some(rest) => home
            .context("find the home directory")?
            .join(rest.trim_start_matches('/')),
        None => PathBuf::from(configured),
    };
    if !path.is_absolute() {
        return Err(anyhow!("use a full path or one that starts with ~/"));
    }
    Ok(path)
}

fn load(path: PathBuf, known: Option<&Source>) -> Outcome {
    // Before opening it, which would wait for the other end of a named pipe.
    let metadata = std::fs::metadata(&path).context("find the file")?;
    if !metadata.is_file() {
        return Err(anyhow!("it is not a regular file"));
    }
    let source = Source {
        path,
        modified: metadata.modified().ok(),
        length: metadata.len(),
    };
    if known == Some(&source) {
        return Ok(None);
    }
    let file = std::fs::File::open(&source.path).context("open the file")?;
    let image = image_io::decode_picture(std::io::BufReader::new(file), MOST_PIXELS)
        .context("decode the image")?;
    Ok(Some((source, image)))
}

impl App {
    /// Whether the settings ask for an image that can show through the window.
    pub(super) fn has_background_image(&self) -> bool {
        self.settings.background_image().is_some() && self.settings.opacity_value() < 1.0
    }

    fn needs_background(&self) -> bool {
        self.has_background_image()
            && self
                .surfaces
                .as_ref()
                .is_some_and(|surfaces| self.is_fullscreen(&surfaces.window))
    }

    /// Decide whether the frame about to be drawn shows the image.
    pub(super) fn place_background(&mut self) {
        self.background.shown = self.background.loaded.is_some() && self.needs_background();
    }

    /// Load the image once the window needs it, and redraw when it comes into view or leaves it.
    pub(super) fn follow_background(&mut self) {
        let needed = self.needs_background();
        if needed && !self.background.checked {
            self.load_background();
        }
        if self.background.shown != (needed && self.background.loaded.is_some()) {
            self.pacer.schedule();
        }
    }

    fn load_background(&mut self) {
        self.background.checked = true;
        let Some(configured) = self.settings.background_image() else {
            return;
        };
        let path = resolve(configured, self.paths.home_dir());
        let known = self.background.loaded.clone();
        let wake = self.wake_reader.clone();
        let (result, loading) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("native-background-image".into())
            .spawn(move || {
                let outcome = path.and_then(|path| load(path, known.as_ref()));
                // A later load or a changed setting can have dropped the receiver.
                if result.send(outcome).is_ok() {
                    wake(BACKGROUND_WAKE);
                }
            })
            .context("start the background image reader");
        match worker {
            Ok(_) => self.background.loading = Some(loading),
            Err(error) => self.background_failed(&error),
        }
    }

    pub(super) fn finish_background(&mut self) {
        let loading = self.background.loading.as_ref();
        let Some(outcome) = loading.and_then(|loading| loading.try_recv().ok()) else {
            return;
        };
        self.background.loading = None;
        let kept = outcome.and_then(|loaded| {
            let Some((source, image)) = loaded else {
                return Ok(());
            };
            if let Some(surfaces) = &mut self.surfaces {
                surfaces
                    .renderer
                    .set_background(Some(&image))
                    .context("hand the image to the GPU")?;
            }
            self.background.loaded = Some(source);
            Ok(())
        });
        if let Err(error) = kept {
            self.background_failed(&error);
        }
        self.pacer.schedule();
    }

    fn background_failed(&mut self, error: &anyhow::Error) {
        log::warn!(
            "cannot show the terminal background_image {:?}: {error:#}",
            self.settings.background_image().unwrap_or_default()
        );
        self.drop_background();
    }

    fn drop_background(&mut self) {
        self.background.loading = None;
        self.background.loaded = None;
        if let Some(surfaces) = &mut self.surfaces {
            surfaces
                .renderer
                .set_background(None)
                .context("release the background image")
                .non_fatal();
        }
    }

    /// The settings were read again. An image that is still wanted stays until its file was
    /// looked at.
    pub(super) fn reload_background(&mut self) {
        self.background.checked = false;
        if !self.has_background_image() {
            self.drop_background();
        }
    }
}

#[cfg(test)]
#[path = "../unit/background_tests.rs"]
mod tests;
