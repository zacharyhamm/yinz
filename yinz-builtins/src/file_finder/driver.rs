//! The headless driver for the fzf overlay. The host owns files, panes, focus and picker replies.

use super::{
    decode_selection, finder_command, geometry, host_path, join, leaf, opener, parent,
    parse_listing, setting, Delivery, Listing, Opener, Reader, ReaderDestination,
};
use std::{collections::BTreeMap, mem, path::Path};
use yinz_plugin_sdk::{
    protocol::LaunchReply,
    types::{
        data::{EventType, MessageToPlugin, OverlayKind, OverlayPlacement, PluginInstanceInfo},
        internal_ids::TerminalId,
        pane_id::PaneId,
        pick::{PickCommand, PickKind},
    },
    Capabilities, Error, Event, Host, PipeMessage, Plugin, PluginCommand, TypedReply,
};

/// The largest selection or Git file worth reading.
const MAX_READ: usize = 4 * 1024 * 1024;

/// What the driver waits for. Leaving a state takes its value, so a late or repeated event finds
/// [`State::Idle`] and cannot finish the same request again.
#[derive(Default)]
enum State {
    #[default]
    Idle,
    /// The filesystem root is being mounted before the finder opens in this directory.
    Mounting(String),
    Finding(TerminalId),
    Viewing(TerminalId),
}

/// Opens an fzf overlay, then replaces it with the opener for the selected file. A host picker
/// request gets the selection as its answer instead.
#[derive(Default)]
pub struct FileFinder {
    state: State,
    config: BTreeMap<String, String>,
    /// The raw host path that the finder's script writes its selection to.
    output: String,
    /// Set for a picker request or `listing_json`. Otherwise the legacy script lists the files.
    listing: Option<Listing>,
    picker: bool,
}

impl Plugin for FileFinder {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        *self = Self {
            config,
            ..Self::default()
        };
        match self.request(host) {
            Ok(cwd) => self.state = State::Mounting(cwd),
            // A driver without a pane would otherwise stay and take every later launch. Closing
            // also makes the host answer a picker request.
            Err(reason) => {
                host.log(&format!("file-finder: {reason}"));
                send(host, PluginCommand::CloseSelf);
            },
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::HostFolderChanged(folder) if folder == Path::new("/") => {
                if let Some(cwd) = self.take_mounting() {
                    self.open_finder(&cwd, host);
                }
            },
            Event::FailedToChangeHostFolder(_) => {
                if self.take_mounting().is_some() {
                    if self.picker {
                        self.complete(Err("failed to mount filesystem root".into()), host);
                    } else {
                        self.finish(host);
                    }
                }
            },
            Event::CommandPaneExited(terminal, status, _)
            | Event::EditPaneExited(terminal, status, _) => self.exited(terminal, status, host),
            Event::PaneClosed(PaneId::Terminal(terminal)) if self.driving() == Some(terminal) => {
                self.finish(host);
            },
            Event::PluginConfigurationChanged(config) if !self.picker => self.config = config,
            _ => {},
        }
        false
    }

    /// The driver has no pane, so launching it again finds nothing to focus. The host sends this
    /// private message instead, and the driver brings back the finder or its viewer.
    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        if message.is_private
            && message.name == "launch_or_focus"
            && let Some(terminal) = self.driving()
        {
            focus(terminal, host);
        }
        false
    }
}

impl FileFinder {
    fn driving(&self) -> Option<TerminalId> {
        match self.state {
            State::Finding(terminal) | State::Viewing(terminal) => Some(terminal),
            State::Idle | State::Mounting(_) => None,
        }
    }

    fn take_mounting(&mut self) -> Option<String> {
        let State::Mounting(cwd) = &mut self.state else {
            return None;
        };
        let cwd = mem::take(cwd);
        self.state = State::Idle;
        Some(cwd)
    }

    /// Read the request and start mounting the filesystem root. Returns the raw host directory to
    /// list once the mount is ready.
    fn request(&mut self, host: &mut Host<'_>) -> Result<String, String> {
        let ids = host.get_plugin_ids().map_err(reason)?;
        // The plugin runs in a child process, so the server's PID has to come from the host.
        self.output = format!(
            "/tmp/yinz-file-finder-{}-{}.sel",
            ids.yinz_pid, ids.plugin_id
        );
        host.command(PluginCommand::Subscribe(
            [
                EventType::HostFolderChanged,
                EventType::FailedToChangeHostFolder,
                EventType::CommandPaneExited,
                EventType::EditPaneExited,
                EventType::PaneClosed,
                EventType::PluginConfigurationChanged,
            ]
            .into(),
        ))
        .map_err(reason)?;
        let request = host
            .call(
                PluginCommand::Pick(PickCommand::Request),
                |reply| match reply {
                    TypedReply::Pick(request) => Some(request),
                    _ => None,
                },
            )
            .map_err(reason)?;
        let cwd = match request {
            Some(request) => {
                self.picker = true;
                self.listing = Some(Listing::new(request.options, true).map_err(detail)?);
                request.cwd.to_string_lossy().into_owned()
            },
            None => {
                let initial = ids.initial_cwd.to_string_lossy().into_owned();
                match focused_cwd(host) {
                    Some(cwd) => join(&initial, &cwd),
                    None => initial,
                }
            },
        };
        host.command(PluginCommand::ChangeHostFolder("/".into()))
            .map_err(reason)?;
        Ok(cwd)
    }

    fn open_finder(&mut self, cwd: &str, host: &mut Host<'_>) {
        self.remove_output(host);
        let title = match project_label(cwd, host) {
            Some(label) => format!("Find file — {label}"),
            None => "Find file".into(),
        };
        if self.listing.is_none() {
            match parse_listing(setting(&self.config, "listing_json")) {
                Ok(listing) => self.listing = listing,
                Err(error) => return self.fail(None, &detail(error), host),
            }
        }
        let command = PluginCommand::OpenCommandPaneOverlay(
            finder_command(&self.config, self.listing.as_ref(), cwd, &self.output),
            OverlayPlacement::new(OverlayKind::Dismissible, geometry(&self.config)),
            BTreeMap::new(),
        );
        match open_terminal(command, host) {
            Ok(Some(terminal)) => {
                self.state = State::Finding(terminal);
                send(host, PluginCommand::RenameTerminalPane(terminal, title));
            },
            Ok(None) => {
                host.log("file-finder: failed to open the finder pane");
                if self.picker {
                    self.complete(Err("failed to open finder pane".into()), host);
                } else {
                    self.finish(host);
                }
            },
            Err(reason) => self.fail(None, &reason, host),
        }
    }

    fn exited(&mut self, terminal: TerminalId, status: Option<i32>, host: &mut Host<'_>) {
        // A replaced finder or an unrelated pane can exit at any time.
        if self.driving() != Some(terminal) {
            return;
        }
        if let State::Viewing(_) = mem::take(&mut self.state) {
            close(terminal, host);
            self.finish(host);
        } else if self.listing.is_some() && status != Some(0) {
            let reason = match status {
                Some(10) => "listing failed",
                Some(11) => "fzf is not installed",
                _ => "fzf failed",
            };
            self.fail(Some(terminal), reason, host);
        } else {
            self.selected(terminal, host);
        }
    }

    /// Act on what the finder left in its selection file. No file means it was cancelled.
    fn selected(&mut self, finder: TerminalId, host: &mut Host<'_>) {
        let structured = self.listing.is_some();
        let contents = match read_text(host_path(&self.output), host) {
            Ok(contents) => contents,
            Err(reason) if structured => {
                let reason = format!("cannot read picker output: {reason}");
                return self.fail(Some(finder), &reason, host);
            },
            Err(_) => String::new(),
        };
        self.remove_output(host);
        let selection = match decode_selection(&contents, structured) {
            Ok(selection) => selection,
            Err(error) => return self.fail(Some(finder), &detail(error), host),
        };
        if self.picker {
            return self.complete(Ok(selection.map(str::to_owned)), host);
        }
        let Some(selection) = selection else {
            close(finder, host);
            return self.finish(host);
        };
        let kind = self.listing.as_ref().map_or(PickKind::File, Listing::kind);
        let (replaced, context) = (PaneId::Terminal(finder), BTreeMap::new());
        let command = match opener(&self.config, kind, selection) {
            Ok(Opener::Editor(file)) => {
                PluginCommand::OpenEditPaneInPlaceOfPaneId(replaced, file, true, context)
            },
            Ok(Opener::Command(command)) => {
                PluginCommand::OpenCommandPaneInPlaceOfPaneId(replaced, command, true, context)
            },
            Ok(Opener::Reader(reader)) => return self.hand_off(finder, reader, host),
            Err(error) => return self.fail(Some(finder), &detail(error), host),
        };
        match open_terminal(command, host) {
            Ok(Some(viewer)) => {
                self.state = State::Viewing(viewer);
                focus(viewer, host);
            },
            Ok(None) => {
                host.log(&format!("file-finder: failed to open {selection}"));
                close(finder, host);
                self.finish(host);
            },
            Err(reason) => self.fail(Some(finder), &reason, host),
        }
    }

    fn hand_off(&mut self, finder: TerminalId, reader: Reader, host: &mut Host<'_>) {
        let target = match target(&reader, host) {
            Ok(target) => target,
            Err(reason) => return self.fail(Some(finder), &reason, host),
        };
        // Closing an overlay restores the previous focus, so do it before focusing the reader.
        close(finder, host);
        match deliver(target, reader, host) {
            Ok(()) => self.finish(host),
            Err(reason) => self.fail(None, &reason, host),
        }
    }

    /// Report why nothing opened, closing the finder if it is still there.
    fn fail(&mut self, finder: Option<TerminalId>, reason: &str, host: &mut Host<'_>) {
        if self.picker {
            return self.complete(Err(reason.to_owned()), host);
        }
        let message = format!("file-finder: {reason}");
        host.log(&message);
        send(host, PluginCommand::Notify(message, None, None));
        if let Some(finder) = finder {
            close(finder, host);
        }
        self.finish(host);
    }

    fn finish(&mut self, host: &mut Host<'_>) {
        if self.picker {
            return self.complete(Ok(None), host);
        }
        self.state = State::Idle;
        self.remove_output(host);
        send(host, PluginCommand::CloseSelf);
    }

    /// Answer the picker request. The host then retires this driver and its finder.
    fn complete(&mut self, result: Result<Option<String>, String>, host: &mut Host<'_>) {
        self.state = State::Idle;
        self.remove_output(host);
        send(host, PluginCommand::Pick(PickCommand::Complete { result }));
    }

    fn remove_output(&self, host: &mut Host<'_>) {
        // The file is missing before the first selection and after a cancelled one.
        let _ = host.command(PluginCommand::FsRemove {
            path: host_path(&self.output).into(),
            recursive: false,
        });
    }
}

/// The host's own words, without the SDK's prefix.
fn reason(error: Error) -> String {
    error.into_user().to_string().trim().to_owned()
}

fn detail(error: yinz_errors::prelude::anyError) -> String {
    format!("{error:#}")
}

fn send(host: &mut Host<'_>, command: PluginCommand) {
    if let Err(error) = host.command(command) {
        host.log(&format!("file-finder: {}", reason(error)));
    }
}

fn close(terminal: TerminalId, host: &mut Host<'_>) {
    send(host, PluginCommand::CloseTerminalPane(terminal));
}

fn focus(terminal: TerminalId, host: &mut Host<'_>) {
    send(
        host,
        PluginCommand::FocusTerminalPane(terminal, true, false),
    );
}

fn open_terminal(
    command: PluginCommand,
    host: &mut Host<'_>,
) -> Result<Option<TerminalId>, String> {
    host.call(command, |reply| match reply {
        TypedReply::Launch(LaunchReply::NullableTerminal(terminal)) => Some(terminal),
        _ => None,
    })
    .map_err(reason)
}

fn focused_cwd(host: &mut Host<'_>) -> Option<String> {
    let focused = host
        .call(PluginCommand::GetFocusedPaneInfo, |reply| match reply {
            TypedReply::FocusedPaneInfo(focused) => Some(focused),
            _ => None,
        })
        .ok()?;
    let command = PluginCommand::GetPaneCwd {
        pane_id: focused.pane_id,
    };
    host.call(command, |reply| match reply {
        TypedReply::String(cwd) => Some(cwd),
        _ => None,
    })
    .ok()
}

enum Target {
    Running(PluginInstanceInfo),
    Launch(String),
}

/// Find the plugin that should receive the selection, the lowest ID if several match.
fn target(reader: &Reader, host: &mut Host<'_>) -> Result<Target, String> {
    let id = match &reader.destination {
        ReaderDestination::Id(id) => *id,
        ReaderDestination::Url(url) => {
            let command = PluginCommand::GetPluginIdsForUrlWithConfiguration {
                url: url.clone(),
                configuration: reader.config.clone(),
            };
            let running = host
                .call(command, |reply| match reply {
                    TypedReply::Plugins(ids) => Some(ids),
                    _ => None,
                })
                .map_err(reason)?;
            match running.into_iter().min() {
                Some(id) => id,
                None if reader.delivery == Delivery::Message => {
                    return Err("message destination is not running".into())
                },
                None => return Ok(Target::Launch(url.clone())),
            }
        },
    };
    host.call(
        PluginCommand::GetPluginInfo(Some(id)),
        |reply| match reply {
            TypedReply::PluginInfo(info) => Some(info),
            _ => None,
        },
    )
    .map_err(reason)?
    .map(Target::Running)
    .ok_or_else(|| "reader disappeared before handoff".into())
}

fn deliver(target: Target, reader: Reader, host: &mut Host<'_>) -> Result<(), String> {
    let (id, background) = match target {
        Target::Running(info) => (info.plugin_id, info.background),
        Target::Launch(plugin_url) => {
            let mut configuration = reader.config;
            configuration.insert("caller_cwd".into(), reader.caller_cwd);
            let command = PluginCommand::OpenPluginPaneFloating {
                plugin_url: plugin_url.clone(),
                configuration,
                floating_pane_coordinates: None,
                context: BTreeMap::new(),
            };
            let launched = host
                .call(command, |reply| match reply {
                    TypedReply::Launch(LaunchReply::NullablePlugin(id)) => Some(id),
                    _ => None,
                })
                .map_err(reason)?;
            let id = launched.ok_or_else(|| format!("failed to open reader {plugin_url}"))?;
            (id, false)
        },
    };
    host.command(PluginCommand::MessageToPlugin(MessageToPlugin {
        destination_plugin_id: Some(id),
        message_name: reader.message,
        message_payload: Some(reader.payload),
        message_args: reader.args,
        ..Default::default()
    }))
    .map_err(reason)?;
    if reader.delivery == Delivery::Auto && !background {
        send(host, PluginCommand::FocusPluginPane(id, true, false));
    }
    Ok(())
}

fn read_text(path: String, host: &mut Host<'_>) -> Result<String, String> {
    let bytes = host.fs_read(path, Some(MAX_READ), None).map_err(reason)?;
    String::from_utf8(bytes).map_err(|_| "stream did not contain valid UTF-8".into())
}

/// Name the enclosing Git repository and its branch, or else the directory. The label only
/// decorates the title, so a failed lookup counts as missing metadata.
fn project_label(cwd: &str, host: &mut Host<'_>) -> Option<String> {
    if !cwd.starts_with('/') {
        return None;
    }
    let mut path = cwd.to_owned();
    loop {
        let metadata = host.call(
            PluginCommand::FsMetadata {
                path: host_path(&join(&path, ".git")).into(),
                follow_symlinks: true,
            },
            |reply| match reply {
                TypedReply::FsMetadata(metadata) => Some(metadata),
                _ => None,
            },
        );
        if let Ok(Some(metadata)) = metadata {
            let name = leaf(&path)?;
            return Some(match branch(&path, metadata.is_dir, host) {
                Some(branch) => format!("{name} ({branch})"),
                None => name.to_owned(),
            });
        }
        if path == "/" {
            return leaf(cwd).map(str::to_owned);
        }
        path = parent(&path);
    }
}

/// The checked-out branch, or `None` for a detached or unreadable HEAD.
fn branch(repository: &str, is_dir: bool, host: &mut Host<'_>) -> Option<String> {
    let dot_git = join(repository, ".git");
    let git_dir = if is_dir {
        dot_git
    } else {
        // A worktree or submodule has a file that points at its Git directory.
        let pointer = read_text(host_path(&dot_git), host).ok()?;
        let target = pointer.strip_prefix("gitdir:")?.trim();
        if target.is_empty() {
            return None;
        }
        join(repository, target)
    };
    let head = read_text(host_path(&join(&git_dir, "HEAD")), host).ok()?;
    let branch = head
        .trim()
        .strip_prefix("ref:")?
        .trim()
        .strip_prefix("refs/heads/")?;
    (!branch.is_empty()).then(|| branch.to_owned())
}

#[cfg(test)]
#[path = "unit/driver.rs"]
mod tests;
