//! X11 selection ownership for the clipboard publisher. A new offer replaces the current one
//! only after the server confirms ownership, so a failed acquisition or a canceled write
//! leaves the earlier offer served. Offers above the connection's core request size use INCR;
//! BIG-REQUESTS is never enabled, so that size is also the negotiated single-request size.
use super::{lease::ProcessIdentity, protocol::Outcome, Server, MAX_TRANSFERS, TRANSFER_DEADLINE};
use crate::input::clipboard::ClipboardTarget;
use nix::poll::PollFlags;
use std::{
    collections::VecDeque,
    os::fd::{AsRawFd, RawFd},
    sync::Arc,
    time::Instant,
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux, EventMask,
            PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window,
            WindowClass, SELECTION_NOTIFY_EVENT,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};
use yinz_runtime::errors::prelude::*;

/// Room kept for a ChangeProperty request's own header.
pub(crate) const REQUEST_MARGIN: usize = 32;

/// How one offer is written to a requestor's property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    Single,
    Incr { chunk: usize, count: usize },
}

/// `limit` is the connection's core maximum request length in bytes.
pub(crate) fn plan(len: usize, limit: usize) -> Plan {
    let chunk = limit.saturating_sub(REQUEST_MARGIN).max(1);
    if len <= chunk {
        Plan::Single
    } else {
        Plan::Incr {
            chunk,
            count: len.div_ceil(chunk),
        }
    }
}

struct Offer {
    data: Arc<[u8]>,
    acquired: Timestamp,
}

/// One INCR transfer to a requestor, from its own snapshot of the offer.
struct Incr {
    requestor: Window,
    property: Atom,
    kind: Atom,
    data: Arc<[u8]>,
    offset: usize,
    deadline: Instant,
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    utf8: Atom,
    text_plain_utf8: Atom,
    text: Atom,
    incr: Atom,
    stamp: Atom,
}

pub(crate) struct X11Server {
    connection: RustConnection,
    window: Window,
    atoms: Atoms,
    /// Core maximum request length in bytes.
    limit: usize,
    offers: [Option<Offer>; 2],
    transfers: Vec<Incr>,
    /// Events read while waiting for a timestamp, handled on the next service.
    backlog: VecDeque<Event>,
    /// Barrier tokens: every offer is confirmed in its own turn, so a barrier completes when
    /// it starts.
    barriers: u64,
    /// The window was destroyed to retire the orphan.
    retired: bool,
}

impl X11Server {
    pub(crate) fn connect() -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).context("connect the clipboard publisher to X11")?;
        let root = connection.setup().roots[screen].root;
        let limit = usize::from(connection.setup().maximum_request_length) * 4;
        let window = connection
            .generate_id()
            .context("allocate the clipboard publisher window")?;
        connection
            .create_window(
                0,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .context("create the clipboard publisher window")?
            .check()
            .context("initialize the clipboard publisher window")?;
        let atom = |name: &[u8]| -> Result<Atom> {
            Ok(connection
                .intern_atom(false, name)
                .context("request a clipboard atom")?
                .reply()
                .context("read a clipboard atom")?
                .atom)
        };
        let atoms = Atoms {
            clipboard: atom(b"CLIPBOARD")?,
            targets: atom(b"TARGETS")?,
            timestamp: atom(b"TIMESTAMP")?,
            utf8: atom(b"UTF8_STRING")?,
            text_plain_utf8: atom(b"text/plain;charset=utf-8")?,
            text: atom(b"TEXT")?,
            incr: atom(b"INCR")?,
            stamp: atom(b"YINZ_CLIPBOARD_PUBLISHER_TIME")?,
        };
        Ok(Self {
            connection,
            window,
            atoms,
            limit,
            offers: [None, None],
            transfers: Vec::new(),
            backlog: VecDeque::new(),
            barriers: 0,
            retired: false,
        })
    }

    fn selection(&self, target: ClipboardTarget) -> Atom {
        match target {
            ClipboardTarget::Regular => self.atoms.clipboard,
            ClipboardTarget::Primary => AtomEnum::PRIMARY.into(),
        }
    }

    fn target_of(&self, selection: Atom) -> Option<ClipboardTarget> {
        if selection == self.atoms.clipboard {
            Some(ClipboardTarget::Regular)
        } else if selection == u32::from(AtomEnum::PRIMARY) {
            Some(ClipboardTarget::Primary)
        } else {
            None
        }
    }

    /// A server timestamp from a zero-length append to the publisher window's property.
    fn server_time(&mut self) -> Result<Timestamp> {
        self.connection
            .change_property8(
                PropMode::APPEND,
                self.window,
                self.atoms.stamp,
                AtomEnum::STRING,
                &[],
            )
            .context("request an X11 timestamp")?;
        self.connection
            .flush()
            .context("flush the X11 timestamp request")?;
        let deadline = Instant::now() + super::protocol::FRAME_DEADLINE;
        loop {
            while let Some(event) = self
                .connection
                .poll_for_event()
                .context("read X11 events")?
            {
                match event {
                    Event::PropertyNotify(event)
                        if event.window == self.window && event.atom == self.atoms.stamp =>
                    {
                        return Ok(event.time)
                    },
                    other => self.backlog.push_back(other),
                }
            }
            anyhow::ensure!(Instant::now() < deadline, "no X11 timestamp arrived");
            super::protocol::wait(self.connection.stream(), PollFlags::POLLIN, deadline)?;
        }
    }

    fn acquire(&mut self, target: ClipboardTarget) -> Result<Timestamp> {
        let time = self.server_time()?;
        let selection = self.selection(target);
        self.connection
            .set_selection_owner(self.window, selection, time)
            .context("take the X11 selection")?;
        let owner = self
            .connection
            .get_selection_owner(selection)
            .context("query the X11 selection owner")?
            .reply()
            .context("read the X11 selection owner")?
            .owner;
        anyhow::ensure!(
            owner == self.window,
            "another client kept the X11 selection"
        );
        Ok(time)
    }

    fn handle(
        &mut self,
        event: Event,
        now: Instant,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Result<()> {
        match event {
            Event::SelectionClear(event) if event.owner == self.window => {
                if let Some(target) = self.target_of(event.selection) {
                    let slot = super::index(target);
                    if self.offers[slot].as_ref().is_some_and(|offer| {
                        event.time >= offer.acquired || event.time == CURRENT_TIME
                    }) {
                        // In-flight transfers keep their own snapshots.
                        self.offers[slot] = None;
                        lost.push(target);
                    }
                }
            },
            Event::SelectionRequest(event) if event.owner == self.window => {
                self.answer(event, now)?;
            },
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                if let Some(position) = self.transfers.iter().position(|transfer| {
                    transfer.requestor == event.window && transfer.property == event.atom
                }) {
                    self.advance(position)?;
                }
            },
            Event::DestroyNotify(event) => {
                self.transfers
                    .retain(|transfer| transfer.requestor != event.window);
            },
            // Errors from requestors that disappeared mid-transfer, and everything else.
            _ => {},
        }
        Ok(())
    }

    fn notify(&self, request: &SelectionRequestEvent, property: Atom) -> Result<()> {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)
            .context("answer an X11 selection request")?;
        Ok(())
    }

    fn answer(&mut self, request: SelectionRequestEvent, now: Instant) -> Result<()> {
        let offer = self.target_of(request.selection).and_then(|target| {
            self.offers[super::index(target)]
                .as_ref()
                .filter(|offer| request.time == CURRENT_TIME || request.time >= offer.acquired)
                .map(|offer| (offer.data.clone(), offer.acquired))
        });
        let Some((data, acquired)) = offer else {
            return self.notify(&request, NONE);
        };
        // Obsolete clients name no property; ICCCM says to use the target.
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let atoms = &self.atoms;
        if request.target == atoms.targets {
            let targets = [
                atoms.targets,
                atoms.timestamp,
                atoms.utf8,
                atoms.text_plain_utf8,
                atoms.text,
            ];
            self.connection
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &targets,
                )
                .context("write X11 selection targets")?;
            return self.notify(&request, property);
        }
        if request.target == atoms.timestamp {
            self.connection
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::INTEGER,
                    &[acquired],
                )
                .context("write the X11 selection timestamp")?;
            return self.notify(&request, property);
        }
        let kind = if request.target == atoms.utf8 || request.target == atoms.text {
            atoms.utf8
        } else if request.target == atoms.text_plain_utf8 {
            atoms.text_plain_utf8
        } else {
            // MULTIPLE and every other conversion are refused.
            return self.notify(&request, NONE);
        };
        match plan(data.len(), self.limit) {
            Plan::Single => {
                self.connection
                    .change_property8(PropMode::REPLACE, request.requestor, property, kind, &data)
                    .context("write X11 selection text")?;
                self.notify(&request, property)
            },
            Plan::Incr { .. } => {
                if self.transfers.len() >= MAX_TRANSFERS
                    || self.transfers.iter().any(|transfer| {
                        transfer.requestor == request.requestor && transfer.property == property
                    })
                {
                    return self.notify(&request, NONE);
                }
                self.connection
                    .change_window_attributes(
                        request.requestor,
                        &ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                    )
                    .context("watch an X11 INCR requestor")?;
                self.connection
                    .change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        atoms.incr,
                        &[data.len() as u32],
                    )
                    .context("start an X11 INCR transfer")?;
                self.transfers.push(Incr {
                    requestor: request.requestor,
                    property,
                    kind,
                    data,
                    offset: 0,
                    deadline: now + TRANSFER_DEADLINE,
                });
                self.notify(&request, property)
            },
        }
    }

    /// The requestor deleted the property: write the next chunk, or the zero-length
    /// terminator that completes the transfer.
    fn advance(&mut self, position: usize) -> Result<()> {
        let chunk = self.limit.saturating_sub(REQUEST_MARGIN).max(1);
        let transfer = &mut self.transfers[position];
        let end = (transfer.offset + chunk).min(transfer.data.len());
        let bytes = &transfer.data[transfer.offset..end];
        self.connection
            .change_property8(
                PropMode::REPLACE,
                transfer.requestor,
                transfer.property,
                transfer.kind,
                bytes,
            )
            .context("write an X11 INCR chunk")?;
        transfer.offset = end;
        if bytes.is_empty() {
            let transfer = self.transfers.remove(position);
            return self.unwatch(transfer.requestor);
        }
        Ok(())
    }

    fn unwatch(&self, requestor: Window) -> Result<()> {
        if self
            .transfers
            .iter()
            .any(|transfer| transfer.requestor == requestor)
        {
            return Ok(());
        }
        self.connection
            .change_window_attributes(
                requestor,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            )
            .context("stop watching an X11 INCR requestor")?;
        Ok(())
    }
}

impl Server for X11Server {
    fn service(
        &mut self,
        _ready: &[(RawFd, PollFlags)],
        now: Instant,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Result<()> {
        while let Some(event) = self.backlog.pop_front() {
            self.handle(event, now, lost)?;
        }
        while let Some(event) = self
            .connection
            .poll_for_event()
            .context("read X11 clipboard events")?
        {
            self.handle(event, now, lost)?;
        }
        let expired: Vec<Window> = self
            .transfers
            .iter()
            .filter(|transfer| now >= transfer.deadline)
            .map(|transfer| transfer.requestor)
            .collect();
        if !expired.is_empty() {
            self.transfers.retain(|transfer| now < transfer.deadline);
            for requestor in expired {
                // The requestor may already be gone; its error is ignored as an event.
                self.unwatch(requestor)?;
            }
        }
        self.connection
            .flush()
            .context("flush X11 clipboard replies")?;
        Ok(())
    }

    fn descriptors(&self) -> Vec<(RawFd, PollFlags)> {
        vec![(self.connection.stream().as_raw_fd(), PollFlags::POLLIN)]
    }

    fn offer(
        &mut self,
        target: ClipboardTarget,
        data: Arc<[u8]>,
        _lost: &mut Vec<ClipboardTarget>,
    ) -> Outcome {
        match self.acquire(target) {
            Ok(acquired) => {
                self.offers[super::index(target)] = Some(Offer { data, acquired });
                Outcome::Owned
            },
            Err(error) => {
                log::warn!("could not take the X11 {target:?} selection: {error:#}");
                Outcome::Failed
            },
        }
    }

    fn release(&mut self, target: ClipboardTarget) {
        if let Some(offer) = self.offers[super::index(target)].take() {
            let _ =
                self.connection
                    .set_selection_owner(NONE, self.selection(target), offer.acquired);
            let _ = self.connection.flush();
        }
    }

    fn owned(&self) -> u8 {
        super::protocol::mask(
            [ClipboardTarget::Regular, ClipboardTarget::Primary]
                .into_iter()
                .filter(|target| self.offers[super::index(*target)].is_some()),
        )
    }

    fn transfers(&self) -> usize {
        self.transfers.len()
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.transfers
            .iter()
            .map(|transfer| transfer.deadline)
            .min()
    }

    fn sync(&mut self) -> Result<u64> {
        // offer() confirms ownership with a checked GetSelectionOwner in the same turn, so
        // the processed writes are already the barrier.
        self.barriers += 1;
        Ok(self.barriers)
    }

    fn synced(&self) -> u64 {
        self.barriers
    }

    fn display_server(&self) -> Option<ProcessIdentity> {
        use std::os::fd::BorrowedFd;
        // SAFETY: the connection owns the descriptor for as long as `self`.
        super::display_server_of(unsafe {
            BorrowedFd::borrow_raw(self.connection.stream().as_raw_fd())
        })
    }

    fn release_all(&mut self) {
        if self.retired {
            return;
        }
        for target in [ClipboardTarget::Regular, ClipboardTarget::Primary] {
            self.release(target);
        }
        // Destroying the window releases anything the server still records for it.
        let _ = self.connection.destroy_window(self.window);
        let _ = self.connection.flush();
    }

    fn retire_orphan(&mut self) {
        if self.retired {
            return;
        }
        self.retired = true;
        // Only the window goes: the server clears a selection only while this window still
        // owns it. No SetSelectionOwner(None) with the cached timestamp, which would also
        // clear a competitor that took the selection at that same timestamp. Accepted INCR
        // transfers write to their requestors' windows and keep their deadlines.
        self.offers = [None, None];
        let _ = self.connection.destroy_window(self.window);
        let _ = self.connection.flush();
    }
}
