//! Numbered sessions belong to the window's user. Only a visited bookmark owns a live reader.
use super::*;
use anyhow::ensure;
use std::path::Path;
use yinz_client::remote_sessions::{validate_host, validate_name, CONNECT_BUDGET};
use yinz_types::session_destination::{Bookmark, Destination, Reply};

const FILE: &str = "session-bookmarks.json";
const SLOTS: std::ops::RangeInclusive<u8> = 1..=9;

pub(super) fn load(dir: &Path) -> Result<Vec<Bookmark>> {
    let bytes = match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("read session bookmarks"),
    };
    let list: Vec<Bookmark> = serde_json::from_slice(&bytes).context("decode session bookmarks")?;
    let mut slots = HashSet::new();
    let mut sessions = HashSet::new();
    for bookmark in &list {
        validate_name(&bookmark.name)?;
        match &bookmark.destination {
            Destination::Remote(host) => validate_host(host)?,
            Destination::Local => {},
            Destination::CurrentServer => bail!("A bookmark needs a known machine"),
        }
        ensure!(
            SLOTS.contains(&bookmark.slot)
                && slots.insert(bookmark.slot)
                && sessions.insert((&bookmark.destination, &bookmark.name)),
            "Invalid or duplicate session bookmark"
        );
    }
    Ok(list)
}

fn edit(
    dir: &Path,
    machine: Destination,
    name: &str,
    clear: Option<u8>,
) -> Result<(Vec<Bookmark>, String)> {
    std::fs::create_dir_all(dir).context("create session bookmark directory")?;
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".session-bookmarks.lock"))
        .context("open session bookmark lock")?;
    lock.try_lock().context("lock session bookmarks")?;
    let mut list = load(dir)?;
    let notice = if let Some(index) = list.iter().position(|b| match clear {
        Some(slot) => b.slot == slot,
        None => b.destination == machine && b.name == name,
    }) {
        let old = list.remove(index);
        format!(
            "Removed bookmark {} for {} / {}",
            old.slot,
            old.destination.label(),
            old.name
        )
    } else {
        ensure!(clear.is_none(), "That bookmark is empty");
        ensure!(
            machine != Destination::CurrentServer,
            "The SSH host of this session is unknown"
        );
        validate_name(name)?;
        let slot = SLOTS
            .into_iter()
            .find(|slot| !list.iter().any(|b| b.slot == *slot))
            .context("All nine bookmarks are in use. Ctrl+Shift+Alt+1–9 clears a slot.")?;
        list.push(Bookmark {
            destination: machine,
            name: name.into(),
            slot,
        });
        format!("Bookmarked {name} · Ctrl+Shift+{slot} to return")
    };
    let mut staged = tempfile::NamedTempFile::new_in(dir).context("stage session bookmarks")?;
    serde_json::to_writer(&mut staged, &list).context("encode session bookmarks")?;
    staged
        .as_file()
        .sync_all()
        .context("sync session bookmarks")?;
    staged
        .persist(dir.join(FILE))
        .context("save session bookmarks")?;
    Ok((list, notice))
}

pub(super) struct Parked {
    pub(super) pending: PendingSwitch,
    pub(super) frame: Box<SwitchFrame>,
}

impl Parked {
    fn matches(&self, machine: &Destination, name: &str) -> bool {
        self.pending.destination == name && self.pending.endpoint().machine() == *machine
    }

    fn receive(&mut self, paints: &Paints, cell: crate::text::font::CellMetrics) -> Result<()> {
        self.frame
            .receive_background(&mut self.pending, paints, cell)
    }
}

impl SwitchFrame {
    pub(super) fn receive_background(
        &mut self,
        pending: &mut PendingSwitch,
        paints: &Paints,
        cell: crate::text::font::CellMetrics,
    ) -> Result<()> {
        let Some(message) = receive_message(Some(&pending.messages))? else {
            return Ok(());
        };
        let sender = &pending
            .sender
            .as_ref()
            .context("missing bookmark sender")?
            .0;
        let state = &mut self.state;
        let deadline = Instant::now() + session_requests::COMMIT_REPLY_LIMIT;
        let reply = match message {
            ServerToClientMsg::RenderFrame { frame } => {
                let applied = state
                    .apply_frame(&frame)
                    .context("apply background frame")?;
                if let FrameOrigin::Live { input_ack, .. } = &mut self.origin {
                    *input_ack = applied.input_ack.or(*input_ack);
                }
                state.take_copied_text();
                state.take_notifications();
                state.take_bells();
                ClientToServerMsg::RenderFrameAck { seq: applied.seq }
            },
            ServerToClientMsg::SetMouseMode { enabled } => {
                pending.mouse_mode = enabled;
                return Ok(());
            },
            ServerToClientMsg::ConfigFileUpdated => {
                pending.reload = true;
                return Ok(());
            },
            ServerToClientMsg::ForwardQueryToHost {
                token, query_bytes, ..
            } => {
                let size = state.size();
                window_host_reply(
                    token,
                    &query_bytes,
                    host_query_geometry(
                        None,
                        Size {
                            rows: size.rows,
                            cols: size.cols,
                        },
                        cell,
                    ),
                    paints,
                )
            },
            ServerToClientMsg::SessionRequest(request) if !request.token.is_empty() => {
                ClientToServerMsg::SessionReply(Reply {
                    token: request.token,
                    result: Err("This session is in the background".into()),
                })
            },
            // The coordinator can skip a departed client, but a connected refusal aborts the update.
            ServerToClientMsg::UpdateRequest(_) => bail!("releasing bookmark for session update"),
            ServerToClientMsg::RenamedSession { .. } | ServerToClientMsg::Exit { .. } => {
                bail!("Bookmarked session ended or changed name")
            },
            // A background session cannot open links, write the clipboard or switch the window.
            _ => return Ok(()),
        };
        session::send(sender, reply, Some(deadline))
    }
}

impl App {
    pub(super) fn bookmark_key(&mut self, press: &keyboard::Press, repeat: bool) -> Result<bool> {
        let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
        let clear = press.modifiers == (chord | ModifiersState::ALT);
        if press.modifiers != chord && !clear {
            return Ok(false);
        }
        let base = press.unmodified.as_ref().unwrap_or(&press.logical);
        let slot = [base, &press.logical].into_iter().find_map(|key| {
            let Key::Character(text) = key else {
                return None;
            };
            match text.as_bytes() {
                [digit @ b'1'..=b'9'] => Some(digit - b'0'),
                _ => None,
            }
        });
        if slot.is_none()
            && (clear || !matches!(base, Key::Character(key) if key.eq_ignore_ascii_case("b")))
        {
            return Ok(false);
        }
        if repeat || self.pending_switch.is_some() || self.restart.is_some() {
            return Ok(true);
        }
        let dir = self.paths.data_dir();
        let machine = self.endpoint.machine();
        let name = self.session_label();
        let result = if let Some(slot) = slot
            && !clear
        {
            load(dir)
                .and_then(|list| {
                    list.into_iter().find(|b| b.slot == slot).with_context(|| {
                        format!("Bookmark {slot} is empty. Ctrl+Shift+B bookmarks this session.")
                    })
                })
                .map(Some)
        } else {
            edit(dir, machine.clone(), name, slot).map(|(list, notice)| {
                self.requests.cancel_search();
                self.parked
                    .retain(|p| list.iter().any(|b| p.matches(&b.destination, &b.name)));
                self.switch_notice = Some(format!("{notice} · Esc dismisses"));
                None
            })
        };
        match result {
            Ok(Some(bookmark)) => {
                self.dismiss_switch_notice();
                if bookmark.destination != machine || bookmark.name != self.session_label() {
                    self.switch_bookmark(bookmark)?;
                }
            },
            Ok(None) => {},
            Err(error) => self.switch_notice = Some(format!("{error:#} · Esc dismisses")),
        }
        self.pacer.schedule();
        Ok(true)
    }

    pub(super) fn park_source(&mut self, next: &PendingSwitch, state: TerminalState, now: Instant) {
        let destination = next.endpoint().machine();
        self.parked
            .retain(|p| !p.matches(&destination, &next.destination));
        if !self.connection_geometry.received_frame
            || self.lost.borrow().is_some()
            || self.args.duration_secs.is_some()
            || !matches!(self.recorder, Recorder::Disabled)
            || self.paste_worker.pending()
            || self.buttons != (false, false, false)
        {
            return;
        }
        let machine = self.endpoint.machine();
        let name = self.session_label().to_owned();
        let Ok(list) = load(self.paths.data_dir()).inspect_err(|error| log::warn!("{error:#}"))
        else {
            return;
        };
        self.parked
            .retain(|p| list.iter().any(|b| p.matches(&b.destination, &b.name)));
        if (destination == machine && next.destination == name)
            || !list
                .iter()
                .any(|b| b.destination == machine && b.name == name)
            || (machine != Destination::Local
                && (self.prepared.is_none() || self.recovery.is_none()))
        {
            return;
        }
        let Some(sender) = &self.sender else {
            return;
        };
        // Releases of the shortcut modifiers go to the next session.
        let deadline = Instant::now() + session_requests::COMMIT_REPLY_LIMIT;
        let clear = (!self.modifiers.is_empty()).then(|| ClientToServerMsg::ModifiersHeld {
            modifiers: Default::default(),
        });
        for message in clear
            .into_iter()
            .chain([ClientToServerMsg::HostTerminalFocusChanged { focused: false }])
        {
            if let Err(error) = session::send(&sender.0, message, Some(deadline)) {
                log::warn!("cannot keep {name} connected: {error:#}");
                return;
            }
        }
        let Some(messages) = self.messages.take() else {
            return;
        };
        let pending = PendingSwitch {
            id: self.connection_id,
            destination: name,
            sender: self.sender.take(),
            messages,
            handshake: std::mem::take(&mut self.handshake),
            mouse_mode: self.mouse_mode,
            remote: self.park_forward(),
            deadline: now,
            opening: None,
            restart: None,
            attempt: None,
            prepare: None,
            reload: false,
        };
        let frame = Box::new(SwitchFrame {
            state,
            origin: FrameOrigin::Live {
                geometry: std::mem::replace(
                    &mut self.connection_geometry,
                    ConnectionGeometry::new(Size::default(), now),
                ),
                prediction: self.prediction.take().map(Box::new),
                input_ack: None,
            },
        });
        self.parked.push(Parked { pending, frame });
    }

    pub(super) fn take_parked(&mut self, machine: &Destination, name: &str) -> Option<Parked> {
        let index = self.parked.iter().position(|p| p.matches(machine, name))?;
        let mut parked = self.parked.swap_remove(index);
        if parked.pending.messages.ended(Duration::ZERO).is_some() {
            return None;
        }
        parked.pending.deadline = Instant::now()
            + if parked.pending.remote.is_some() {
                CONNECT_BUDGET
            } else {
                FIRST_FRAME_TIMEOUT
            };
        Some(parked)
    }

    pub(super) fn receive_parked(&mut self, id: u64) -> bool {
        let Some(index) = self.parked.iter().position(|p| p.pending.id == id) else {
            return false;
        };
        if let Err(error) = self.parked[index].receive(&self.paints, self.cache.metrics()) {
            log::debug!("releasing background session: {error:#}");
            self.parked.swap_remove(index);
        }
        true
    }
}
