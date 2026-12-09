//! Wayland data-control serving for the clipboard publisher: ext-data-control-v1 when the
//! compositor offers it, else wlr-data-control. Each paste gets its own nonblocking
//! descriptor written from the publisher's poll loop, so a stalled client only holds its own
//! transfer slot until the transfer deadline while every other client keeps being served.
use super::{lease::ProcessIdentity, protocol::Outcome, Server, MAX_TRANSFERS, TRANSFER_DEADLINE};
use crate::input::{clipboard::ClipboardTarget, clipboard_helper::WaylandSeat};
use nix::poll::PollFlags;
use std::{
    cell::Cell,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    sync::Arc,
    time::Instant,
};
use wayland_client::{
    backend::{ObjectId, WaylandError},
    event_created_child,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_callback, wl_registry, wl_seat},
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client as ext;
use wayland_protocols_wlr::data_control::v1::client as wlr;
use yinz_runtime::errors::prelude::*;

/// Every offer is UTF-8 text.
const MIME_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const CHUNK: usize = 64 * 1024;

enum SourceEvent {
    Send(ObjectId, OwnedFd),
    Cancelled(ObjectId),
}

#[derive(Default)]
struct State {
    events: Vec<SourceEvent>,
    /// Offers announced by the device; at most the current one per selection is kept.
    unassigned: Vec<AnyOffer>,
    current_offers: [Option<AnyOffer>; 2],
    seat_name: Option<String>,
    finished: bool,
    /// The newest barrier whose wl_display.sync the compositor answered.
    synced: u64,
}

impl State {
    fn assign(&mut self, slot: usize, id: Option<ObjectId>) {
        let mut named = None;
        for offer in self.unassigned.drain(..) {
            if Some(offer.id()) == id && named.is_none() {
                named = Some(offer);
            } else {
                offer.destroy();
            }
        }
        if let Some(previous) = std::mem::replace(&mut self.current_offers[slot], named) {
            previous.destroy();
        }
    }
}

macro_rules! data_control {
    ($variant:ident, $ns:ident, $manager_mod:ident, $Manager:ident, $device_mod:ident,
     $Device:ident, $source_mod:ident, $Source:ident, $offer_mod:ident, $Offer:ident) => {
        impl Dispatch<$ns::$manager_mod::$Manager, ()> for State {
            fn event(
                _: &mut Self,
                _: &$ns::$manager_mod::$Manager,
                _: $ns::$manager_mod::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<$ns::$device_mod::$Device, ()> for State {
            fn event(
                state: &mut Self,
                _: &$ns::$device_mod::$Device,
                event: $ns::$device_mod::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                use $ns::$device_mod::Event;
                match event {
                    Event::DataOffer { id } => state.unassigned.push(AnyOffer::$variant(id)),
                    Event::Selection { id } => state.assign(0, id.map(|offer| offer.id())),
                    Event::PrimarySelection { id } => state.assign(1, id.map(|offer| offer.id())),
                    Event::Finished => state.finished = true,
                    _ => {},
                }
            }

            event_created_child!(State, $ns::$device_mod::$Device, [
                $ns::$device_mod::EVT_DATA_OFFER_OPCODE => ($ns::$offer_mod::$Offer, ()),
            ]);
        }

        impl Dispatch<$ns::$offer_mod::$Offer, ()> for State {
            fn event(
                _: &mut Self,
                _: &$ns::$offer_mod::$Offer,
                _: $ns::$offer_mod::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<$ns::$source_mod::$Source, ()> for State {
            fn event(
                state: &mut Self,
                source: &$ns::$source_mod::$Source,
                event: $ns::$source_mod::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                use $ns::$source_mod::Event;
                match event {
                    Event::Send { fd, .. } => state.events.push(SourceEvent::Send(source.id(), fd)),
                    Event::Cancelled => state.events.push(SourceEvent::Cancelled(source.id())),
                    _ => {},
                }
            }
        }
    };
}

data_control!(
    Ext,
    ext,
    ext_data_control_manager_v1,
    ExtDataControlManagerV1,
    ext_data_control_device_v1,
    ExtDataControlDeviceV1,
    ext_data_control_source_v1,
    ExtDataControlSourceV1,
    ext_data_control_offer_v1,
    ExtDataControlOfferV1
);
data_control!(
    Wlr,
    wlr,
    zwlr_data_control_manager_v1,
    ZwlrDataControlManagerV1,
    zwlr_data_control_device_v1,
    ZwlrDataControlDeviceV1,
    zwlr_data_control_source_v1,
    ZwlrDataControlSourceV1,
    zwlr_data_control_offer_v1,
    ZwlrDataControlOfferV1
);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_callback::WlCallback, u64> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        token: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = state.synced.max(*token);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Name { name } = event {
            state.seat_name = Some(name);
        }
    }
}

enum AnyOffer {
    Ext(ext::ext_data_control_offer_v1::ExtDataControlOfferV1),
    Wlr(wlr::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1),
}

impl AnyOffer {
    fn id(&self) -> ObjectId {
        match self {
            Self::Ext(offer) => offer.id(),
            Self::Wlr(offer) => offer.id(),
        }
    }

    fn destroy(self) {
        match self {
            Self::Ext(offer) => offer.destroy(),
            Self::Wlr(offer) => offer.destroy(),
        }
    }
}

enum AnySource {
    Ext(ext::ext_data_control_source_v1::ExtDataControlSourceV1),
    Wlr(wlr::zwlr_data_control_source_v1::ZwlrDataControlSourceV1),
}

impl AnySource {
    fn id(&self) -> ObjectId {
        match self {
            Self::Ext(source) => source.id(),
            Self::Wlr(source) => source.id(),
        }
    }

    fn offer(&self, mime: &str) {
        match self {
            Self::Ext(source) => source.offer(mime.into()),
            Self::Wlr(source) => source.offer(mime.into()),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(source) => source.destroy(),
            Self::Wlr(source) => source.destroy(),
        }
    }
}

enum Control {
    Ext {
        manager: ext::ext_data_control_manager_v1::ExtDataControlManagerV1,
        device: ext::ext_data_control_device_v1::ExtDataControlDeviceV1,
    },
    Wlr {
        manager: wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        device: wlr::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    },
}

impl Control {
    fn create_source(&self, queue: &QueueHandle<State>) -> AnySource {
        match self {
            Self::Ext { manager, .. } => AnySource::Ext(manager.create_data_source(queue, ())),
            Self::Wlr { manager, .. } => AnySource::Wlr(manager.create_data_source(queue, ())),
        }
    }

    fn select(&self, target: ClipboardTarget, source: &AnySource) {
        match (self, source, target) {
            (Self::Ext { device, .. }, AnySource::Ext(source), ClipboardTarget::Regular) => {
                device.set_selection(Some(source))
            },
            (Self::Ext { device, .. }, AnySource::Ext(source), ClipboardTarget::Primary) => {
                device.set_primary_selection(Some(source))
            },
            (Self::Wlr { device, .. }, AnySource::Wlr(source), ClipboardTarget::Regular) => {
                device.set_selection(Some(source))
            },
            (Self::Wlr { device, .. }, AnySource::Wlr(source), ClipboardTarget::Primary) => {
                device.set_primary_selection(Some(source))
            },
            _ => {},
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext { device, manager } => {
                device.destroy();
                manager.destroy();
            },
            Self::Wlr { device, manager } => {
                device.destroy();
                manager.destroy();
            },
        }
    }
}

/// A source the compositor still holds.
struct Live {
    source: AnySource,
    target: ClipboardTarget,
    data: Arc<[u8]>,
    /// Replaced or released locally: its cancellation is not a loss.
    replaced: bool,
}

/// One paste client's descriptor and its snapshot of the offer.
pub(crate) struct Transfer {
    fd: OwnedFd,
    data: Arc<[u8]>,
    offset: usize,
    deadline: Instant,
}

impl Transfer {
    pub(crate) fn new(fd: OwnedFd, data: Arc<[u8]>, now: Instant) -> Result<Self> {
        let flags = nix::fcntl::fcntl(&fd, nix::fcntl::FcntlArg::F_GETFL)
            .context("read paste descriptor flags")?;
        nix::fcntl::fcntl(
            &fd,
            nix::fcntl::FcntlArg::F_SETFL(
                nix::fcntl::OFlag::from_bits_truncate(flags) | nix::fcntl::OFlag::O_NONBLOCK,
            ),
        )
        .context("make the paste descriptor nonblocking")?;
        Ok(Self {
            fd,
            data,
            offset: 0,
            deadline: now + TRANSFER_DEADLINE,
        })
    }

    /// Write what the client accepts now; true once the transfer is over (complete,
    /// closed by the client or expired).
    pub(crate) fn pump(&mut self, now: Instant) -> bool {
        if now >= self.deadline {
            return true;
        }
        while self.offset < self.data.len() {
            let end = (self.offset + CHUNK).min(self.data.len());
            match nix::unistd::write(&self.fd, &self.data[self.offset..end]) {
                Ok(written) => self.offset += written,
                Err(nix::errno::Errno::EINTR) => {},
                Err(nix::errno::Errno::EAGAIN) => return false,
                // EPIPE and every other error end this transfer only.
                Err(_) => return true,
            }
        }
        true
    }

    pub(crate) fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
}

/// The bounded set of in-flight transfers.
#[derive(Default)]
pub(crate) struct Transfers(Vec<Transfer>);

impl Transfers {
    /// Start a transfer, or close `fd` at once when every slot is busy.
    pub(crate) fn start(&mut self, fd: OwnedFd, data: Arc<[u8]>, now: Instant) {
        if self.0.len() >= MAX_TRANSFERS {
            return;
        }
        match Transfer::new(fd, data, now) {
            Ok(mut transfer) => {
                if !transfer.pump(now) {
                    self.0.push(transfer);
                }
            },
            Err(error) => log::warn!("refusing a paste descriptor: {error:#}"),
        }
    }

    pub(crate) fn pump(&mut self, now: Instant) {
        self.0.retain_mut(|transfer| !transfer.pump(now));
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn descriptors(&self) -> impl Iterator<Item = (RawFd, PollFlags)> + '_ {
        self.0
            .iter()
            .map(|transfer| (transfer.raw_fd(), PollFlags::POLLOUT))
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.0.iter().map(Transfer::deadline).min()
    }
}

/// The display connection's output side. A flush that would block leaves requests in
/// libwayland's buffer; it is recorded, and the display descriptor is then polled for
/// POLLOUT until a later flush drains it. Barriers queued behind those requests therefore
/// complete against a healthy compositor even when the socket buffer was full.
pub(crate) struct DisplayOutput {
    connection: Connection,
    pending: Cell<bool>,
}

impl DisplayOutput {
    pub(crate) fn new(connection: Connection) -> Self {
        Self {
            connection,
            pending: Cell::new(false),
        }
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    pub(crate) fn flush(&self) -> Result<()> {
        match self.connection.flush() {
            Ok(()) => {
                self.pending.set(false);
                Ok(())
            },
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                self.pending.set(true);
                Ok(())
            },
            Err(error) => Err(error).context("flush Wayland clipboard requests"),
        }
    }

    /// Whether output is waiting for the socket to accept it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "observed by the backpressure test")
    )]
    pub(crate) fn pending(&self) -> bool {
        self.pending.get()
    }

    pub(crate) fn descriptor(&self) -> (RawFd, PollFlags) {
        let events = if self.pending.get() {
            PollFlags::POLLIN | PollFlags::POLLOUT
        } else {
            PollFlags::POLLIN
        };
        (self.connection.backend().poll_fd().as_raw_fd(), events)
    }
}

pub(crate) struct WaylandServer {
    output: DisplayOutput,
    queue: EventQueue<State>,
    state: State,
    control: Control,
    primary: bool,
    live: Vec<Live>,
    transfers: Transfers,
    barriers: u64,
    retired: bool,
}

impl WaylandServer {
    /// Connect to the pinned socket and verify the pinned seat and the compositor's
    /// data-control support, which the window's binding recorded.
    pub(crate) fn connect(seat: &WaylandSeat, primary_expected: bool) -> Result<Self> {
        let connection =
            Connection::connect_to_env().context("connect the clipboard publisher to Wayland")?;
        let (globals, mut queue) =
            registry_queue_init::<State>(&connection).context("query the Wayland registry")?;
        let handle = queue.handle();
        let list = globals.contents().clone_list();
        let seats: Vec<_> = list
            .iter()
            .filter(|global| global.interface == "wl_seat")
            .collect();
        anyhow::ensure!(
            seats.len() == 1 && seats[0].name == seat.global && seats[0].version >= 2,
            "the compositor's seat changed since the window bound its clipboard"
        );
        let bound_seat =
            globals
                .registry()
                .bind::<wl_seat::WlSeat, _, _>(seat.global, 2, &handle, ());
        let mut state = State::default();
        queue
            .roundtrip(&mut state)
            .context("read the Wayland seat name")?;
        anyhow::ensure!(
            state.seat_name.as_deref() == Some(seat.name.as_str()),
            "the compositor's seat name changed since the window bound its clipboard"
        );
        let version = |interface: &str| {
            list.iter()
                .filter(|global| global.interface == interface)
                .map(|global| (global.name, global.version))
                .next()
        };
        let (control, primary) =
            if let Some((name, _)) = version(crate::input::clipboard_context::EXT_DATA_CONTROL) {
                let manager = globals
                    .registry()
                    .bind::<ext::ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(
                    name,
                    1,
                    &handle,
                    (),
                );
                let device = manager.get_data_device(&bound_seat, &handle, ());
                (Control::Ext { manager, device }, true)
            } else if let Some((name, advertised)) =
                version(crate::input::clipboard_context::ZWLR_DATA_CONTROL)
            {
                let manager = globals
                    .registry()
                    .bind::<wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, _, _>(
                    name,
                    advertised.min(2),
                    &handle,
                    (),
                );
                let device = manager.get_data_device(&bound_seat, &handle, ());
                (Control::Wlr { manager, device }, advertised >= 2)
            } else {
                bail!("compositor offers no data-control protocol");
            };
        anyhow::ensure!(
            primary == primary_expected,
            "the compositor's PRIMARY support changed since the window bound its clipboard"
        );
        queue
            .roundtrip(&mut state)
            .context("open the Wayland data-control device")?;
        Ok(Self {
            output: DisplayOutput::new(connection),
            queue,
            state,
            control,
            primary,
            live: Vec::new(),
            transfers: Transfers::default(),
            barriers: 0,
            retired: false,
        })
    }

    fn flush(&self) -> Result<()> {
        self.output.flush()
    }

    fn current(&self, target: ClipboardTarget) -> Option<usize> {
        self.live
            .iter()
            .position(|live| live.target == target && !live.replaced)
    }
}

impl Server for WaylandServer {
    fn service(
        &mut self,
        ready: &[(RawFd, PollFlags)],
        now: Instant,
        lost: &mut Vec<ClipboardTarget>,
    ) -> Result<()> {
        let display = self.output.connection().backend().poll_fd().as_raw_fd();
        if ready.iter().any(|(fd, _)| *fd == display)
            && let Some(guard) = self.queue.prepare_read()
        {
            match guard.read() {
                Ok(_) => {},
                Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                },
                Err(error) => return Err(error).context("read Wayland clipboard events"),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .context("dispatch Wayland clipboard events")?;
        for event in std::mem::take(&mut self.state.events) {
            match event {
                SourceEvent::Send(id, fd) => {
                    match self.live.iter().find(|live| live.source.id() == id) {
                        Some(live) => self.transfers.start(fd, live.data.clone(), now),
                        None => drop(fd),
                    }
                },
                SourceEvent::Cancelled(id) => {
                    if let Some(position) = self.live.iter().position(|live| live.source.id() == id)
                    {
                        let live = self.live.remove(position);
                        live.source.destroy();
                        // A takeover; a local replacement or release is not a loss.
                        if !live.replaced {
                            lost.push(live.target);
                        }
                    }
                },
            }
        }
        anyhow::ensure!(
            !self.state.finished,
            "the Wayland seat's data-control device went away"
        );
        self.transfers.pump(now);
        self.flush()
    }

    fn descriptors(&self) -> Vec<(RawFd, PollFlags)> {
        std::iter::once(self.output.descriptor())
            .chain(self.transfers.descriptors())
            .collect()
    }

    fn offer(
        &mut self,
        target: ClipboardTarget,
        data: Arc<[u8]>,
        _lost: &mut Vec<ClipboardTarget>,
    ) -> Outcome {
        if target == ClipboardTarget::Primary && !self.primary {
            return Outcome::Unsupported;
        }
        if self.retired {
            return Outcome::Failed;
        }
        let source = self.control.create_source(&self.queue.handle());
        for mime in MIME_TYPES {
            source.offer(mime);
        }
        self.control.select(target, &source);
        if let Some(previous) = self.current(target) {
            self.live[previous].replaced = true;
        }
        self.live.push(Live {
            source,
            target,
            data,
            replaced: false,
        });
        match self.flush() {
            Ok(()) => Outcome::Owned,
            Err(error) => {
                log::warn!("could not publish the Wayland {target:?} selection: {error:#}");
                Outcome::Failed
            },
        }
    }

    fn release(&mut self, target: ClipboardTarget) {
        if let Some(position) = self.current(target) {
            // Destroying the source clears the selection only while it is still current.
            let live = self.live.remove(position);
            live.source.destroy();
            let _ = self.flush();
        }
    }

    fn owned(&self) -> u8 {
        super::protocol::mask(
            self.live
                .iter()
                .filter(|live| !live.replaced)
                .map(|live| live.target),
        )
    }

    fn transfers(&self) -> usize {
        self.transfers.len()
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.transfers.next_deadline()
    }

    fn sync(&mut self) -> Result<u64> {
        self.barriers += 1;
        self.output
            .connection()
            .display()
            .sync(&self.queue.handle(), self.barriers);
        self.flush()?;
        Ok(self.barriers)
    }

    fn synced(&self) -> u64 {
        self.state.synced
    }

    fn display_server(&self) -> Option<ProcessIdentity> {
        super::display_server_of(self.output.connection().backend().poll_fd())
    }

    fn retire_orphan(&mut self) {
        // Destroying a source clears only a selection it still holds; a competitor's stays.
        // Sends the compositor already delivered keep their transfers and deadlines.
        self.release_all();
    }

    fn release_all(&mut self) {
        if self.retired {
            return;
        }
        self.retired = true;
        for live in self.live.drain(..) {
            live.source.destroy();
        }
        for offer in self.state.unassigned.drain(..).chain(
            self.state
                .current_offers
                .iter_mut()
                .filter_map(Option::take),
        ) {
            offer.destroy();
        }
        self.control.destroy();
        let _ = self.output.flush();
    }
}
