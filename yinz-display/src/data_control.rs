//! The clipboard of the desktop, such as sway's, over a connection of its own. The data-control
//! protocols work without a window and without the focus.
//!
//! Only lists of types and descriptors pass through here. Whoever pastes reads from whoever
//! copied, so nothing here sees or waits for the content. Nor does anything wait for the desktop.
use crate::wire;
use anyhow::{anyhow, ensure, Context};
use smithay::{
    reexports::{
        rustix::{
            io::Errno,
            net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType},
        },
        wayland_server::protocol::wl_data_source::WlDataSource,
    },
    wayland::selection::data_device::with_source_metadata,
};
use std::{
    io::ErrorKind,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    sync::{Mutex, PoisonError},
};
use wayland_client::{
    backend::WaylandError,
    event_created_child,
    protocol::{
        wl_callback::{self, WlCallback},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client as ext;
use wayland_protocols_wlr::data_control::v1::client as wlr;

/// How many bytes the types of one offer can take on a connection. A list that does not fit into
/// its buffer would end the connection. Real lists are much shorter.
const TYPES_LIMIT: usize = 32 * 1024;
/// What a type takes there besides its name.
const TYPE_OVERHEAD: usize = 16;

/// The types of an offer, in the order in which they came.
#[derive(Default)]
pub(crate) struct Types(Mutex<Vec<String>>);

impl Types {
    fn push(&self, name: String) {
        let Self(names) = self;
        let mut names = names.lock().unwrap_or_else(PoisonError::into_inner);
        names.push(name);
    }

    fn get(&self) -> Vec<String> {
        let Self(names) = self;
        fitting(&names.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// The first of these types, as many as one offer can have.
fn fitting(names: &[String]) -> Vec<String> {
    let mut space = TYPES_LIMIT;
    let fits = |name: &&String| {
        let left = space.checked_sub(name.len() + TYPE_OVERHEAD);
        space = left.unwrap_or(0);
        left.is_some()
    };
    names.iter().take_while(fits).cloned().collect()
}

/// Another program of the desktop wants to read what the app copied.
#[derive(Debug)]
pub(crate) struct Reader {
    pub(crate) source: WlDataSource,
    pub(crate) mime_type: String,
    pub(crate) fd: OwnedFd,
}

/// The desktop's clipboard for one app. If it is an app's copy, this side owns it there.
pub(crate) struct DataControl {
    /// Another descriptor of the connection, to see whether the desktop reads it.
    stream: UnixStream,
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    /// What the app did last, if the desktop has not been told: its copy, or none any more.
    next: Option<Option<WlDataSource>>,
}

/// What the desktop said.
#[derive(Default)]
struct State {
    globals: Globals,
    /// None until the desktop has listed its globals.
    device: Option<Device>,
    /// What the desktop's clipboard was when it last said so.
    offer: Option<Offer>,
    /// The app does not know `offer` yet.
    news: bool,
    /// The app's copy, while it is the desktop's clipboard.
    own: Option<Source>,
    /// How many syncs there were.
    syncs: u64,
    /// The sync after the last change of `own`, until it is answered. What the desktop says before
    /// that can be older than the change, or be the change itself.
    unsettled: Option<u64>,
    readers: Vec<Reader>,
    /// The device is of no use any more.
    finished: bool,
}

/// The names of the globals that matter here.
#[derive(Default)]
struct Globals {
    registry: Option<WlRegistry>,
    seat: Option<u32>,
    ext: Option<u32>,
    wlr: Option<u32>,
    complete: bool,
}

impl DataControl {
    /// Connect to the desktop that listens on `socket`. It answers later.
    pub(crate) fn connect(socket: &Path) -> anyhow::Result<Self> {
        let address = SocketAddrUnix::new(socket)
            .with_context(|| format!("use {} as a socket", socket.display()))?;
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let stream = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)
            .context("create a socket")?;
        loop {
            match connect(&stream, &address) {
                Err(Errno::INTR) => {},
                // Also if so many programs wait there that this one would have to.
                result => {
                    break result.with_context(|| format!("connect to {}", socket.display()))?
                },
            }
        }
        let stream = UnixStream::from(stream);
        let other = stream.try_clone().context("share the connection")?;
        let connection = Connection::from_socket(other).context("talk to the desktop")?;
        let queue = connection.new_event_queue();
        let display = connection.display();
        let mut state = State::default();
        state.globals.registry = Some(display.get_registry(&queue.handle(), ()));
        state.sync(&connection, &queue.handle());
        let control = Self {
            stream,
            connection,
            queue,
            state,
            next: None,
        };
        control.flush()?;
        Ok(control)
    }

    /// The connection. Call `hear` when it has something to read.
    pub(crate) fn stream(&self) -> &UnixStream {
        &self.stream
    }

    /// Take in what the desktop said. After an error, it says nothing more.
    pub(crate) fn hear(&mut self) -> anyhow::Result<()> {
        if let Some(events) = self.connection.prepare_read() {
            match events.read() {
                Ok(_) => {},
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {},
                Err(error) => return Err(error).context("the desktop is gone"),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .context("understand the desktop")?;
        ensure!(!self.state.finished, "the desktop ended its clipboard");
        if self.state.device.is_none() && self.state.globals.complete {
            let device = self.state.globals.bind(&self.queue.handle())?;
            self.state.device = Some(device);
        }
        self.flush()
    }

    /// The app copied something, or has no copy any more. Call `tell` next.
    pub(crate) fn set(&mut self, copy: Option<WlDataSource>) {
        self.next = Some(copy);
    }

    /// Tell the desktop what the app did last. Returns whether it has to wait until the desktop
    /// reads its connection.
    pub(crate) fn tell(&mut self) -> bool {
        let Some(device) = &self.state.device else {
            // The desktop's answer comes first.
            return false;
        };
        if matches!(self.next, Some(None)) && self.state.own.is_none() {
            self.next = None;
        }
        if self.next.is_none() {
            return false;
        }
        if !self.keeps_up() {
            return true;
        }
        let queue = self.queue.handle();
        match self.next.take().flatten() {
            // The desktop cancels the one before.
            Some(copy) => self.state.own = Some(device.offer(copy, &queue)),
            // That empties the clipboard only if nobody else has copied anything.
            None => {
                if let Some(own) = self.state.own.take() {
                    own.destroy();
                }
            },
        }
        self.state.sync(&self.connection, &queue);
        self.state.unsettled = Some(self.state.syncs);
        self.flush_or_log();
        false
    }

    /// What is in the desktop's clipboard now, if somebody else has changed it since the last call
    /// and after the app's last copy.
    pub(crate) fn news(&mut self) -> Option<Option<Offer>> {
        let settled = self.next.is_none() && self.state.unsettled.is_none();
        (settled && std::mem::take(&mut self.state.news)).then(|| self.state.offer.clone())
    }

    /// Who wants to read what the app copied.
    pub(crate) fn readers(&mut self) -> Vec<Reader> {
        std::mem::take(&mut self.state.readers)
    }

    /// Let the owner of an offer write to `fd`. An offer that is no longer the desktop's clipboard
    /// has no owner, and a desktop that does not read its connection finds none. The caller then
    /// closes the last descriptor, so the reader gets nothing.
    pub(crate) fn read(&self, offer: &Offer, mime_type: String, fd: &OwnedFd) {
        if self.keeps_up() {
            offer.receive(mime_type, fd);
            // This also closes the connection's own copy of the descriptor.
            self.flush_or_log();
        }
    }

    fn keeps_up(&self) -> bool {
        wire::keeps_up(&self.stream)
    }

    fn flush(&self) -> anyhow::Result<()> {
        match self.connection.flush() {
            // The rest goes with the next request.
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => Ok(()),
            result => result.context("write to the desktop"),
        }
    }

    /// For a caller that does not end the connection. Reading from it then fails as well.
    fn flush_or_log(&self) {
        if let Err(error) = self.flush() {
            log::warn!("could not share the clipboard: {error:#}");
        }
    }
}

impl State {
    fn sync(&mut self, connection: &Connection, queue: &QueueHandle<Self>) {
        self.syncs += 1;
        connection.display().sync(queue, self.syncs);
    }

    /// Everything that the desktop said before this sync is known.
    fn answered(&mut self, sync: u64) {
        self.globals.complete = true;
        if self.unsettled != Some(sync) {
            return;
        }
        self.unsettled = None;
        // The app's own copy came after all of it. Without one, the last word counts.
        if self.own.is_some() {
            self.news = false;
        }
    }

    fn selected(&mut self, offer: Option<Offer>) {
        if let Some(old) = std::mem::replace(&mut self.offer, offer) {
            old.destroy();
        }
        self.news = true;
    }

    /// Somebody else has copied something, and the desktop says next what that is. It has said
    /// everything about the time before.
    fn cancelled(&mut self, source: &Source) {
        if self.own.as_ref() == Some(source) {
            self.own = None;
            if self.unsettled.take().is_some() {
                self.news = false;
            }
        }
        source.destroy();
    }
}

impl Globals {
    /// Ask for the clipboard of the first seat.
    fn bind(&self, queue: &QueueHandle<State>) -> anyhow::Result<Device> {
        let registry = self.registry.as_ref().context("list the globals")?;
        let seat = self.seat.context("the desktop has no seat")?;
        // Newer versions add nothing that matters here. The first one of wlr has no primary
        // selection, which this side would only throw away.
        let seat: WlSeat = registry.bind(seat, 1, queue, ());
        if let Some(name) = self.ext {
            let manager: ext::ext_data_control_manager_v1::ExtDataControlManagerV1 =
                registry.bind(name, 1, queue, ());
            let device = manager.get_data_device(&seat, queue, ());
            return Ok(Device::Ext(manager, device));
        }
        if let Some(name) = self.wlr {
            let manager: wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 =
                registry.bind(name, 1, queue, ());
            let device = manager.get_data_device(&seat, queue, ());
            return Ok(Device::Wlr(manager, device));
        }
        Err(anyhow!(
            "the desktop has neither ext-data-control-v1 nor wlr-data-control-unstable-v1"
        ))
    }
}

/// Both protocols are the same except for their names.
macro_rules! data_control {
    ($($variant:ident: $protocol:ident {
        $manager_mod:ident::$Manager:ident,
        $device_mod:ident::$Device:ident,
        $source_mod:ident::$Source:ident,
        $offer_mod:ident::$Offer:ident,
    })*) => {
        /// The desktop's clipboard.
        enum Device {
            $($variant(
                $protocol::$manager_mod::$Manager,
                $protocol::$device_mod::$Device,
            ),)*
        }

        /// What another program copied.
        #[derive(Clone, Debug)]
        pub(crate) enum Offer {
            $($variant($protocol::$offer_mod::$Offer),)*
        }

        /// What the app copied, for other programs.
        #[derive(PartialEq)]
        enum Source {
            $($variant($protocol::$source_mod::$Source),)*
        }

        impl Device {
            /// Make this copy of the app the desktop's clipboard.
            fn offer(&self, copy: WlDataSource, queue: &QueueHandle<State>) -> Source {
                let names = with_source_metadata(&copy, |source| fitting(&source.mime_types));
                let names = names.unwrap_or_default();
                match self {
                    $(Self::$variant(manager, device) => {
                        let source = manager.create_data_source(queue, copy);
                        for name in names {
                            source.offer(name);
                        }
                        device.set_selection(Some(&source));
                        Source::$variant(source)
                    },)*
                }
            }
        }

        impl Offer {
            pub(crate) fn types(&self) -> Vec<String> {
                let types = match self {
                    $(Self::$variant(offer) => offer.data::<Types>(),)*
                };
                types.map(Types::get).unwrap_or_default()
            }

            fn receive(&self, mime_type: String, fd: &OwnedFd) {
                match self {
                    $(Self::$variant(offer) => offer.receive(mime_type, fd.as_fd()),)*
                }
            }

            fn destroy(&self) {
                match self {
                    $(Self::$variant(offer) => offer.destroy(),)*
                }
            }
        }

        impl Source {
            fn destroy(&self) {
                match self {
                    $(Self::$variant(source) => source.destroy(),)*
                }
            }
        }

        $(
            impl Dispatch<$protocol::$manager_mod::$Manager, ()> for State {
                fn event(
                    _: &mut Self,
                    _: &$protocol::$manager_mod::$Manager,
                    _: $protocol::$manager_mod::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }

            impl Dispatch<$protocol::$device_mod::$Device, ()> for State {
                fn event(
                    state: &mut Self,
                    _: &$protocol::$device_mod::$Device,
                    event: $protocol::$device_mod::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                    use $protocol::$device_mod::Event;
                    match event {
                        Event::Selection { id } => state.selected(id.map(Offer::$variant)),
                        Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                        Event::Finished => state.finished = true,
                        // A new offer says its types first, and then what it is for.
                        _ => {},
                    }
                }

                event_created_child!(State, $protocol::$device_mod::$Device, [
                    $protocol::$device_mod::EVT_DATA_OFFER_OPCODE =>
                        ($protocol::$offer_mod::$Offer, Types::default()),
                ]);
            }

            impl Dispatch<$protocol::$offer_mod::$Offer, Types> for State {
                fn event(
                    _: &mut Self,
                    _: &$protocol::$offer_mod::$Offer,
                    event: $protocol::$offer_mod::Event,
                    types: &Types,
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                    if let $protocol::$offer_mod::Event::Offer { mime_type } = event {
                        types.push(mime_type);
                    }
                }
            }

            impl Dispatch<$protocol::$source_mod::$Source, WlDataSource> for State {
                fn event(
                    state: &mut Self,
                    source: &$protocol::$source_mod::$Source,
                    event: $protocol::$source_mod::Event,
                    copy: &WlDataSource,
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                    use $protocol::$source_mod::Event;
                    match event {
                        Event::Send { mime_type, fd } => state.readers.push(Reader {
                            source: copy.clone(),
                            mime_type,
                            fd,
                        }),
                        Event::Cancelled => state.cancelled(&Source::$variant(source.clone())),
                        _ => {},
                    }
                }
            }
        )*
    };
}

data_control! {
    Ext: ext {
        ext_data_control_manager_v1::ExtDataControlManagerV1,
        ext_data_control_device_v1::ExtDataControlDeviceV1,
        ext_data_control_source_v1::ExtDataControlSourceV1,
        ext_data_control_offer_v1::ExtDataControlOfferV1,
    }
    Wlr: wlr {
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name, interface, ..
        } = event
        else {
            return;
        };
        let globals = &mut state.globals;
        let global = match interface.as_str() {
            "wl_seat" => &mut globals.seat,
            "ext_data_control_manager_v1" => &mut globals.ext,
            "zwlr_data_control_manager_v1" => &mut globals.wlr,
            _ => return,
        };
        global.get_or_insert(name);
    }
}

impl Dispatch<WlCallback, u64> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        sync: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.answered(*sync);
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
