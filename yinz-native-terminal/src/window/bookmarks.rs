//! Numbered sessions belong to the window's user. Only a visited bookmark owns a live reader.
use super::*;
use anyhow::ensure;
use yinz_client::remote_sessions::CONNECT_BUDGET;
use yinz_runtime::RuntimePaths;
use yinz_types::session_destination::{Bookmark, ClientRequest, Destination, Reply, SwitchRequest};

const FILE: &str = "session-bookmarks.json";
pub(super) const DISMISS_HINT: &str = " · Esc dismisses";
pub(super) const RESTART_PENDING: &str =
    "This window is finishing a restart. Try switching again in a moment.";
const INPUT_PENDING: &str =
    "Try switching again after the paste finishes or you finish composing text.";

mod renames;
mod store;
mod verification;
pub(super) use renames::Renames;
pub(super) use store::load;
use store::{edit, Edit};
pub(super) use verification::Checks;

pub(super) struct Parked {
    pub(super) pending: PendingSwitch,
    pub(super) frame: Box<SwitchFrame>,
}

impl Parked {
    fn matches(&self, machine: &Destination, name: &str) -> bool {
        self.pending.destination == name && self.pending.endpoint().machine() == *machine
    }
}

impl SwitchFrame {
    /// Return the full list on a picker refresh so the window can prune even the polling client.
    pub(super) fn receive_background(
        &mut self,
        pending: &mut PendingSwitch,
        paints: &Paints,
        paths: &RuntimePaths,
        renames: &mut Renames,
        deadline: Option<Instant>,
    ) -> Result<Option<Vec<Bookmark>>> {
        let Some(message) = receive_message(Some(&pending.messages))? else {
            return Ok(None);
        };
        let sender = &pending
            .sender
            .as_ref()
            .context("missing bookmark sender")?
            .0;
        let state = &mut self.state;
        let mut refreshed = None;
        let reply = match message {
            ServerToClientMsg::RenderFrame { frame } => {
                let frame = pending.handshake.render_frame(frame)?;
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
                return Ok(None);
            },
            ServerToClientMsg::SetPixelMotion(wanted) => {
                pending.pixel_motion = wanted;
                return Ok(None);
            },
            ServerToClientMsg::ConfigFileUpdated => {
                pending.reload = true;
                return Ok(None);
            },
            // Nobody sees this session's toasts here, and it raises none for a hidden window.
            ServerToClientMsg::DesktopNotification { content } => {
                pending.attention |= tells_of_something(&content);
                return Ok(None);
            },
            ServerToClientMsg::ForwardQueryToHost {
                token, query_bytes, ..
            } => {
                let FrameOrigin::Live { geometry, cell, .. } = &self.origin else {
                    bail!("missing live bookmark geometry")
                };
                let size = state.size();
                window_host_reply(
                    token,
                    &query_bytes,
                    host_query_geometry(
                        geometry.reported,
                        Size {
                            rows: size.rows,
                            cols: size.cols,
                        },
                        *cell,
                    ),
                    paints,
                )
            },
            ServerToClientMsg::SessionRequest(request) if !request.token.is_empty() => {
                // An open picker keeps polling. Freeze its discovery without starting hidden scans.
                let mut read =
                    || load(paths.data_dir()).inspect(|list| refreshed = Some(list.clone()));
                let result = match (&self.origin, request.request) {
                    (FrameOrigin::Live { inventory, .. }, ClientRequest::Inventory(id)) => {
                        inventory
                            .as_ref()
                            .filter(|(current, _)| *current == id)
                            .map(|(_, snapshot)| {
                                session_requests::with_bookmarks(snapshot.as_ref().clone(), read())
                            })
                            .unwrap_or_else(|| {
                                session_requests::loading(&pending.endpoint().machine())
                            })
                    },
                    (
                        FrameOrigin::Live { manager, .. },
                        ClientRequest::Switch(SwitchRequest::ManageBookmarks { .. }),
                    ) => read()
                        .map_err(|error| format!("{error:#}"))
                        .and_then(|list| {
                            manager.poll(pending.endpoint().machine(), &pending.destination, list)
                        }),
                    _ => Err("This session is in the background".into()),
                };
                ClientToServerMsg::SessionReply(Reply {
                    token: request.token,
                    result,
                })
            },
            // The coordinator can skip a departed client, but a connected refusal aborts the update.
            ServerToClientMsg::UpdateRequest(_) => bail!("releasing bookmark for session update"),
            ServerToClientMsg::RenamedSession { name } => {
                renames.follow(
                    paths,
                    &pending.endpoint().machine(),
                    &pending.destination,
                    name.as_str(),
                );
                pending.destination = name.into_string();
                return load(paths.data_dir()).map(Some);
            },
            ServerToClientMsg::Exit { .. } => bail!("Bookmarked session ended"),
            // A background session cannot open links, write the clipboard or switch the window.
            _ => return Ok(None),
        };
        let deadline =
            deadline.unwrap_or_else(|| Instant::now() + session_requests::COMMIT_REPLY_LIMIT);
        session::send(sender, reply, Some(deadline))?;
        Ok(refreshed)
    }
}

/// What a shortcut for bookmarks is about.
pub(super) struct Chord {
    /// None for the bookmark of this session.
    slot: Option<u8>,
    clear: bool,
}

pub(super) fn chord(press: &keyboard::Press) -> Option<Chord> {
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    let clear = press.modifiers == (chord | ModifiersState::ALT);
    if press.modifiers != chord && !clear {
        return None;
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
    let toggles = !clear && matches!(base, Key::Character(key) if key.eq_ignore_ascii_case("b"));
    (slot.is_some() || toggles).then_some(Chord { slot, clear })
}

impl App {
    pub(super) fn evict_bookmarks(
        &mut self,
        mut remove: impl FnMut(&mut Parked) -> bool,
        deadline: Instant,
        reserved: usize,
    ) {
        let removed: Vec<_> = self.parked.extract_if(.., |p| remove(p)).collect();
        let mut removed = removed.into_iter();
        while let Some(parked) = removed.next() {
            self.release_parked(parked, deadline, removed.len() + reserved);
        }
    }

    fn release_parked(&mut self, parked: Parked, deadline: Instant, reserved: usize) {
        if parked.pending.remote.is_some() {
            self.bookmark_checks.revoke_ssh();
        }
        self.retire_updates(parked.pending.id);
        parked.pending.dispose(deadline, reserved);
    }

    fn release_ended_parked(&mut self, parked: Parked) {
        self.bookmark_reader_ended(
            parked.pending.endpoint().machine(),
            &parked.pending.destination,
        );
        self.release_parked(parked, Instant::now() + restart::DETACH_WRITE_LIMIT, 0);
    }

    pub(super) fn retain_bookmarks(&mut self, list: &[Bookmark]) {
        let remove: Vec<_> = self
            .parked
            .iter()
            .filter(|p| {
                !list
                    .iter()
                    .any(|b| p.matches(&b.destination, self.bookmark_renames.name(b)))
            })
            .map(|p| p.pending.id)
            .collect();
        self.evict_bookmarks(
            |p| remove.contains(&p.pending.id),
            Instant::now() + restart::DETACH_WRITE_LIMIT,
            0,
        );
    }

    pub(super) fn bookmarked(&self, machine: &Destination, name: &str) -> bool {
        load(self.paths.data_dir())
            .inspect_err(|e| log::warn!("loading session bookmarks: {e:#}"))
            .is_ok_and(|list| {
                list.iter()
                    .any(|b| b.destination == *machine && self.bookmark_renames.name(b) == name)
            })
    }

    pub(super) fn parked_match(&self, name: &str) -> bool {
        self.parked
            .iter()
            .any(|p| p.matches(&self.endpoint.machine(), name))
    }

    fn composing(&self) -> bool {
        self.empty_preedit || self.composition.gate() != crate::input::composition::Gate::Open
    }

    fn changes_session(&self, next: &PendingSwitch) -> bool {
        self.endpoint.machine() != next.endpoint().machine()
            || next.destination != self.session_label()
    }

    fn can_park(&self, next: &PendingSwitch) -> bool {
        let machine = self.endpoint.machine();
        self.connection_geometry.received_frame
            && self.lost.borrow().is_none()
            && self.args.duration_secs.is_none()
            && matches!(self.recorder, Recorder::Disabled)
            && !self.paste_worker.pending()
            && self.buttons == (false, false, false)
            && self.sender.is_some()
            && self.messages.is_some()
            && self.changes_session(next)
            && (machine == Destination::Local
                || (self.prepared.is_some() && self.recovery.is_some()))
            && !self
                .restart
                .as_ref()
                .is_some_and(|r| r.unanswered(self.connection_id))
    }

    /// Decide before confirmation whether held keys must stay with the source, even if it can't park.
    pub(super) fn check_switch_input(&self, next: &PendingSwitch) -> Result<bool, &'static str> {
        if next.attempt.is_some() || next.restart.is_some() {
            return Ok(false);
        }
        if self.awaiting_transition() {
            return Err(RESTART_PENDING);
        }
        let composing = self.composing();
        let protect = next.bookmark
            || (composing || !self.pane_keys.is_empty())
                && self.changes_session(next)
                && self.bookmarked(&self.endpoint.machine(), self.session_label());
        if next.bookmark && self.paste_worker.pending() || protect && composing {
            return Err(INPUT_PENDING);
        }
        Ok(protect)
    }

    pub(super) fn show_bookmark_failure(&mut self, name: &str, error: &anyhow::Error) {
        log::error!("could not switch native window to {name}: {error:#}");
        self.bookmark_checks.notice = None;
        self.switch_notice = Some(format!(
            "Could not switch to {name}.\n{error:#}{DISMISS_HINT}"
        ));
        self.pacer.schedule();
    }

    pub(super) fn refuse_bookmark(&mut self, name: &str) -> bool {
        let reason = if self.awaiting_transition() {
            RESTART_PENDING
        } else if self.paste_worker.pending() || self.composing() {
            INPUT_PENDING
        } else {
            return false;
        };
        self.show_bookmark_failure(name, &anyhow!(reason));
        true
    }

    pub(super) fn initialize_local_bookmark(&mut self) {
        if let Err(error) = self.bind_current_local() {
            log::warn!("initialize local bookmark: {error:#}");
            self.switch_notice
                .get_or_insert_with(|| format!("{error:#}{DISMISS_HINT}"));
            self.pacer.schedule();
        }
    }

    // Bind only a known local attachment. A window that starts on SSH can wait
    // until the shortcut is pressed before discovering or starting local sessions.
    fn bind_current_local(&self) -> Result<()> {
        if session::interactive(&self.args)
            && !self.switch_cancelled()
            && matches!(self.endpoint, session::Endpoint::Local)
            && let Some(name) = self.args.session_name.as_deref()
        {
            store::bind_local(&self.paths, name)?;
        }
        Ok(())
    }

    fn open_first_local(&mut self) -> Result<()> {
        if self.refuse_bookmark("local session") {
            return Ok(());
        }
        self.capture_pending = None;
        let id = self.next_connection_id;
        self.next_connection_id += 1;
        let mut pending = PendingSwitch::stage_local(
            self,
            id,
            "local session".into(),
            |paths, args, opts, size, deadline, participation| {
                let sessions =
                    yinz_session::sessions::get_responding_sessions_in_index_order(paths)
                        .map_err(std::io::Error::from)
                        .context("list local sessions for bookmark 1")?;
                let preferred = sessions.first().map_or("local", |(name, _)| name.as_str());
                // Discovery may outlive the switch. Only the window may persist a choice.
                let reserved = store::local_name(paths.data_dir())?;
                let name = reserved.as_deref().unwrap_or(preferred);
                let target = SessionConnection {
                    name: Some(name.into()),
                    ..Default::default()
                };
                session::connect_listed(
                    paths,
                    args,
                    opts,
                    size,
                    Some(&target),
                    Some(deadline),
                    participation,
                    &sessions,
                )
            },
        )?;
        pending.bookmark = true;
        self.pending_switch = Some(pending);
        Ok(())
    }

    pub(super) fn load_bookmarks(&mut self) -> Result<Vec<Bookmark>> {
        let list = load(self.paths.data_dir())?;
        self.retain_bookmarks(&list);
        Ok(list)
    }

    fn parked_host(&self, machine: &Destination) -> bool {
        self.parked
            .iter()
            .any(|p| p.pending.endpoint().machine() == *machine)
    }

    fn check_bookmark_host(&self, machine: &Destination) -> Result<()> {
        if let Destination::Remote(host) = machine
            && !self.parked_host(machine)
        {
            yinz_client::session_discovery::check_remote(
                &self.paths,
                &self.endpoint.machine(),
                host,
            )?;
        }
        Ok(())
    }

    pub(super) fn edit_bookmark(&mut self, request: SwitchRequest) -> Result<()> {
        ensure!(
            self.pending_switch.is_none() && self.restart.is_none(),
            "Wait for the session switch or restart to finish"
        );
        let change = match request {
            SwitchRequest::RemoveBookmark(ref bookmark) => Edit::Remove(bookmark),
            SwitchRequest::AssignBookmark { bookmark, expected } => {
                self.check_bookmark_host(&bookmark.destination)?;
                Edit::Assign(bookmark, expected)
            },
            SwitchRequest::MoveBookmark {
                bookmark,
                slot,
                expected,
            } => Edit::Move(bookmark, slot, expected),
            _ => bail!("Expected a bookmark edit"),
        };
        let (list, _) = edit(&self.paths, change)?;
        self.retain_bookmarks(&list);
        Ok(())
    }

    pub(super) fn bookmark_key(&mut self, press: &keyboard::Press, repeat: bool) -> Result<bool> {
        let Some(Chord { slot, clear }) = chord(press) else {
            return Ok(false);
        };
        if repeat || self.pending_switch.is_some() || self.restart.is_some() {
            return Ok(true);
        }
        // A shortcut's result supersedes an earlier automatic cleanup notice.
        self.bookmark_checks.notice = None;
        match self.bookmark_action(slot, clear) {
            Ok(Some((bookmark, from))) => {
                self.dismiss_switch_notice();
                if bookmark.destination != self.endpoint.machine()
                    || bookmark.name != self.session_label()
                {
                    self.switch_bookmark(bookmark, from)?;
                }
            },
            Ok(None) => {},
            Err(error) => self.switch_notice = Some(format!("{error:#}{DISMISS_HINT}")),
        }
        self.pacer.schedule();
        Ok(true)
    }

    fn bookmark_action(
        &mut self,
        slot: Option<u8>,
        clear: bool,
    ) -> Result<Option<(Bookmark, Option<u8>)>> {
        let machine = self.endpoint.machine();
        if !clear && matches!(slot, Some(1) | None) {
            self.bind_current_local()?;
        }
        let Some(slot) = slot.filter(|_| !clear) else {
            let change = match slot {
                Some(slot) => Edit::Clear(slot),
                None => Edit::Toggle(machine, self.session_label(), &self.bookmark_renames),
            };
            let (list, notice) = edit(&self.paths, change)?;
            self.retain_bookmarks(&list);
            self.switch_notice = Some(format!("{notice}{DISMISS_HINT}"));
            return Ok(None);
        };

        if slot == 1 && store::local_name(self.paths.data_dir())?.is_none() {
            self.dismiss_switch_notice();
            self.open_first_local()?;
            return Ok(None);
        }
        let list = self.load_bookmarks()?;
        let from = list
            .iter()
            .find(|b| {
                b.destination == machine && self.bookmark_renames.name(b) == self.session_label()
            })
            .map(|b| b.slot);
        let Some(mut bookmark) = list.into_iter().find(|b| b.slot == slot) else {
            let hint = match from {
                Some(slot) => format!("This session is already bookmark {slot}."),
                None => "Ctrl+Shift+B assigns the first free number.".into(),
            };
            bail!("Bookmark {slot} is empty. {hint}");
        };
        bookmark.name = self.bookmark_renames.name(&bookmark).to_owned();
        Ok(Some((bookmark, from)))
    }

    pub(super) fn park_source(
        &mut self,
        next: &PendingSwitch,
        state: TerminalState,
        now: Instant,
    ) -> bool {
        let destination = next.endpoint().machine();
        self.evict_bookmarks(
            |p| p.matches(&destination, &next.destination),
            Instant::now() + restart::DETACH_WRITE_LIMIT,
            0,
        );
        if !self.can_park(next) || self.composing() || self.switch_cancelled() {
            return false;
        }
        let machine = self.endpoint.machine();
        let name = self.session_label().to_owned();
        let Ok(list) = self
            .load_bookmarks()
            .inspect_err(|error| log::warn!("{error:#}"))
        else {
            return false;
        };
        if !list
            .iter()
            .any(|b| b.destination == machine && self.bookmark_renames.name(b) == name)
        {
            return false;
        }
        let Some(sender) = &self.sender else {
            return false;
        };
        // Releases of the shortcut modifiers go to the next session.
        let deadline = Instant::now() + session_requests::COMMIT_REPLY_LIMIT;
        let clear = (!self.modifiers.is_empty()).then(|| ClientToServerMsg::ModifiersHeld {
            modifiers: Default::default(),
        });
        for message in clear
            .into_iter()
            .chain([ClientToServerMsg::HostTerminalParked])
        {
            if let Err(error) = session::send(&sender.0, message, Some(deadline)) {
                log::warn!("cannot keep {name} connected: {error:#}");
                return false;
            }
        }
        let Some(messages) = self.messages.take() else {
            return false;
        };
        let manager = session_requests::ParkedManager::new(self.bookmark_entries(&list));
        let pending = PendingSwitch {
            id: self.connection_id,
            destination: name,
            sender: self.sender.take(),
            messages,
            handshake: std::mem::take(&mut self.handshake),
            server_identity: std::mem::take(&mut self.server_identity),
            mouse_mode: self.mouse_mode,
            pixel_motion: self.pixel_motion,
            remote: self.park_forward(),
            deadline: now,
            opening: None,
            restart: None,
            attempt: None,
            prepare: None,
            bookmark: true,
            reload: false,
            attention: false,
        };
        let frame = Box::new(SwitchFrame {
            state,
            origin: FrameOrigin::Live {
                cell: self.cache.metrics(),
                geometry: std::mem::replace(
                    &mut self.connection_geometry,
                    ConnectionGeometry::new(Size::default(), now),
                ),
                prediction: self.prediction.take().map(Box::new),
                input_ack: None,
                inventory: self.requests.parked_inventory(),
                manager,
            },
        });
        self.parked.push(Parked { pending, frame });
        true
    }

    pub(super) fn take_parked(&mut self, machine: &Destination, name: &str) -> Option<Parked> {
        let index = self.parked.iter().position(|p| p.matches(machine, name))?;
        if self.parked[index].pending.remote.is_some() {
            self.bookmark_checks.revoke_ssh();
        }
        let mut parked = self.parked.swap_remove(index);
        if parked.pending.messages.ended(Duration::ZERO).is_some() {
            self.release_ended_parked(parked);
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
        let Parked { pending, frame } = &mut self.parked[index];
        let received = frame.receive_background(
            pending,
            &self.paints,
            &self.paths,
            &mut self.bookmark_renames,
            None,
        );
        let attention = std::mem::take(&mut pending.attention);
        match received {
            Ok(Some(list)) => self.retain_bookmarks(&list),
            Ok(None) => {},
            Err(error) => {
                log::debug!("releasing background session: {error:#}");
                let parked = self.parked.swap_remove(index);
                self.release_ended_parked(parked);
            },
        }
        if attention {
            self.request_attention();
        }
        true
    }
}
