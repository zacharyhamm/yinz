//! The `background_image` that a fullscreen window shows behind its see-through background.
//!
//! There is usually no desktop to see behind a fullscreen window, so the image takes its place.
//! The renderer blends it with the scene, which also works on a display without transparent
//! surfaces.
//!
//! A worker reads the file when the window first needs it, when a switch selects another
//! file, and after a reload. A replacement can have the same size and timestamps as the old file.

use super::*;
use crate::render::image_io::{self, Image};
use std::path::{Path, PathBuf};

pub(super) const BACKGROUND_WAKE: u64 = u64::MAX - 4;

/// The longest side of an image in pixels. One this large takes 256 MiB.
const MOST_PIXELS: u32 = 8192;

#[derive(Default)]
pub(super) struct Background {
    /// The active session's picture. The reader and texture belong to this path while
    /// `checked` and `loaded`, respectively, are set.
    path: Option<String>,
    /// Set when a reader starts. A reload clears this even if that reader is still
    /// running, so its result is stale and the next fullscreen turn needs a fresh read.
    checked: bool,
    loading: Option<Receiver<Result<Image>>>,
    loaded: bool,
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

fn load(path: &Path) -> Result<Image> {
    // Before opening it, which would wait for the other end of a named pipe.
    let metadata = std::fs::metadata(path).context("find the file")?;
    if !metadata.is_file() {
        return Err(anyhow!("it is not a regular file"));
    }
    let file = std::fs::File::open(path).context("open the file")?;
    image_io::decode_picture(std::io::BufReader::new(file), MOST_PIXELS).context("decode the image")
}

impl App {
    /// During startup the window can show a host before it has an endpoint. When switching
    /// between live sessions, the active endpoint keeps its picture until the switch commits.
    pub(super) fn background_image(&self) -> Option<&str> {
        if self.settings.opacity_value() >= 1.0 {
            return None;
        }
        let host = match &self.endpoint {
            session::Endpoint::Forwarded(host) => host.as_deref(),
            session::Endpoint::Local => self
                .connecting
                .as_ref()
                .map(|c| c.host.as_str())
                .or_else(|| self.reopen.as_ref().and_then(reopen::Reopen::remote_host))
                .or_else(|| match &self.picker {
                    Some(picker::Picker::Loading { host, .. }) => Some(host.as_str()),
                    Some(picker::Picker::Choosing { mixed: None, .. }) => {
                        self.opts.remote.as_deref()
                    },
                    _ => None,
                }),
        };
        self.settings.background_image_for(host)
    }

    /// A draw or a worker reply can precede the end-of-turn check after a host switch.
    /// Only invalidate the reader and texture when the effective file changes.
    fn sync_background_path(&mut self) {
        let path = self.background_image();
        if self.background.path.as_deref() != path {
            self.background.path = path.map(str::to_owned);
            self.background.checked = false;
            if self.background.loaded {
                self.drop_background();
            }
        }
    }

    fn needs_background(&mut self) -> bool {
        self.sync_background_path();
        self.background.path.is_some()
            && self
                .surfaces
                .as_ref()
                .is_some_and(|surfaces| self.is_fullscreen(&surfaces.window))
    }

    /// Decide whether the frame about to be drawn shows the image.
    pub(super) fn place_background(&mut self) {
        let needed = self.needs_background();
        self.set_background_visibility(needed && self.background.loaded);
    }

    pub(super) fn set_background_visibility(&mut self, shown: bool) {
        if self.background.shown != shown {
            // Tab textures include the background. Fullscreen can change without a resize.
            self.tabs.clear_snapshots();
            self.background.shown = shown;
        }
    }

    /// Load the image once the window needs it, and redraw when it comes into view or leaves it.
    pub(super) fn follow_background(&mut self) {
        let needed = self.needs_background();
        if needed {
            self.load_background();
        }
        if self.background.shown != (needed && self.background.loaded) {
            self.pacer.schedule();
        }
    }

    fn load_background(&mut self) {
        if self.background.checked || self.background.loading.is_some() {
            return;
        }
        let Some(configured) = &self.background.path else {
            return;
        };
        self.background.checked = true;
        let path = resolve(configured, self.paths.home_dir());
        let wake = self.wake_reader.clone();
        let (result, loading) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("native-background-image".into())
            .spawn(move || {
                let outcome = path.and_then(|path| load(&path));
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
        self.sync_background_path();
        // Keep the reader slot occupied until delivery, even across clears. The
        // normal end-of-turn follow will start only the latest request if needed.
        if !self.background.checked {
            return;
        }
        let kept = outcome.and_then(|image| {
            if let Some(surfaces) = &mut self.surfaces {
                surfaces
                    .renderer
                    .set_background(Some(&image))
                    .context("hand the image to the GPU")?;
            }
            self.background.loaded = true;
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
            self.background.path.as_deref().unwrap_or_default()
        );
        self.drop_background();
    }

    fn drop_background(&mut self) {
        self.background.loaded = false;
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
        self.sync_background_path();
        self.background.checked = false;
    }
}

#[cfg(test)]
#[path = "../unit/background_tests.rs"]
mod tests;
