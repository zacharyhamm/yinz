//! A desktop with a clipboard, as sway has one. It is part of the test, and does nothing until the
//! test says so.
use smithay::{
    delegate_data_device, delegate_primary_selection, delegate_seat,
    input::{pointer::CursorImageStatus, Seat, SeatHandler, SeatState},
    reexports::{
        rustix::io::ioctl_fionread,
        wayland_protocols::ext::data_control::v1::server as ext,
        wayland_protocols_wlr::data_control::v1::server as wlr,
        wayland_server::{
            self,
            backend::{ClientData, ClientId, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::wl_surface::WlSurface,
            Client, DataInit, Dispatch, DisplayHandle, Resource,
        },
    },
    wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState},
    wayland::selection::{
        data_device::{
            clear_data_device_selection, request_data_device_client_selection,
            set_data_device_selection, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
            ServerDndGrabHandler,
        },
        ext_data_control,
        primary_selection::{
            set_primary_selection, PrimarySelectionHandler, PrimarySelectionState,
        },
        wlr_data_control, SelectionHandler, SelectionSource, SelectionTarget,
    },
};
use std::{
    io::{PipeReader, Write},
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::Arc,
};

/// What a desktop offers for its clipboard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Protocol {
    Ext,
    Wlr,
    /// An app gets ext then.
    Both,
    Neither,
    /// It has both, and nobody can use it.
    NoSeat,
}

pub(super) struct Desktop {
    display: wayland_server::Display<Seen>,
    pub(super) seen: Seen,
    listener: UnixListener,
    /// The app's connection.
    stream: Option<UnixStream>,
    directory: tempfile::TempDir,
}

/// What another program of the desktop has to answer.
pub(super) struct Paste {
    /// The number of the copy.
    pub(super) copy: u32,
    pub(super) mime_type: String,
    pub(super) fd: OwnedFd,
}

pub(super) struct Seen {
    handle: DisplayHandle,
    seats: SeatState<Self>,
    seat: Seat<Self>,
    data_device: DataDeviceState,
    primary: PrimarySelectionState,
    /// The types of each copy of the app, and which protocol it used.
    pub(super) copies: Vec<(Protocol, Vec<String>)>,
    pub(super) pastes: Vec<Paste>,
    /// Another program copies this right after the app's next copy.
    pub(super) interrupt: Option<u32>,
    /// The app's copy, while it is in the clipboard.
    pub(super) current: Option<ObjectId>,
}

/// The types of another program's copy. The first one has its number.
pub(super) fn types(copy: u32) -> Vec<String> {
    vec![format!("text/x-copy-{copy}"), "text/plain".to_owned()]
}

struct NoData;
impl ClientData for NoData {}

impl Desktop {
    pub(super) fn new(protocol: Protocol) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(directory.path().join("desktop")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let display = wayland_server::Display::<Seen>::new().unwrap();
        let handle = display.handle();
        let mut seats = SeatState::new();
        let seat = match protocol {
            Protocol::NoSeat => seats.new_seat("seat0"),
            _ => seats.new_wl_seat(&handle, "seat0"),
        };
        let primary = PrimarySelectionState::new::<Seen>(&handle);
        let both = matches!(protocol, Protocol::Both | Protocol::NoSeat);
        let has = |wanted| protocol == wanted || both;
        if has(Protocol::Wlr) {
            wlr_data_control::DataControlState::new::<Seen, _>(&handle, Some(&primary), |_| true);
        }
        if has(Protocol::Ext) {
            ext_data_control::DataControlState::new::<Seen, _>(&handle, Some(&primary), |_| true);
        }
        let seen = Seen {
            data_device: DataDeviceState::new::<Seen>(&handle),
            handle,
            seats,
            seat,
            primary,
            copies: Vec::new(),
            pastes: Vec::new(),
            interrupt: None,
            current: None,
        };
        Self {
            display,
            seen,
            listener,
            stream: None,
            directory,
        }
    }

    pub(super) fn socket(&self) -> PathBuf {
        self.directory.path().join("desktop")
    }

    /// Do everything that the app's display asked for. Returns how much that was.
    pub(super) fn turn(&mut self) -> usize {
        if let Ok((stream, _)) = self.listener.accept() {
            self.stream = Some(stream.try_clone().unwrap());
            let client = Arc::new(NoData);
            self.display.handle().insert_client(stream, client).unwrap();
        }
        let requests = self.display.dispatch_clients(&mut self.seen).unwrap();
        self.display.flush_clients().unwrap();
        requests
    }

    /// Whether the app's display asked for something that this has not done.
    pub(super) fn is_asked(&self) -> bool {
        let stream = self.stream.as_ref().unwrap();
        ioctl_fionread(stream).unwrap() > 0
    }

    /// Another program copies something.
    pub(super) fn copy(&mut self, copy: u32) {
        self.seen.copy(copy);
        self.display.flush_clients().unwrap();
    }

    /// Another program copies something that has all of these types.
    pub(super) fn copy_as(&mut self, types: Vec<String>) {
        let Seen { handle, seat, .. } = &self.seen;
        set_data_device_selection(handle, seat, types, 0);
        self.seen.current = None;
        self.display.flush_clients().unwrap();
    }

    pub(super) fn copy_primary(&mut self, copy: u32) {
        let Seen { handle, seat, .. } = &self.seen;
        set_primary_selection(handle, seat, types(copy), copy);
        self.display.flush_clients().unwrap();
    }

    /// Nobody has a copy any more.
    pub(super) fn clear(&mut self) {
        clear_data_device_selection(&self.seen.handle, &self.seen.seat);
        self.seen.current = None;
        self.display.flush_clients().unwrap();
    }

    /// Another program reads the app's copy.
    pub(super) fn paste(&mut self, mime_type: &str) -> PipeReader {
        let (content, writer) = std::io::pipe().unwrap();
        let seat = &self.seen.seat;
        request_data_device_client_selection(seat, mime_type.to_owned(), writer.into()).unwrap();
        self.display.flush_clients().unwrap();
        content
    }

    /// Answer the app's only open paste of this copy.
    pub(super) fn answer(&mut self, copy: u32, content: &[u8]) {
        let paste = self.seen.pastes.pop().expect("the app pastes");
        assert_eq!((paste.copy, &paste.mime_type), (copy, &types(copy)[0]));
        let content = content.to_owned();
        // The app reads while its display runs in this thread.
        std::thread::spawn(move || std::fs::File::from(paste.fd).write_all(&content));
    }
}

impl Seen {
    fn copy(&mut self, copy: u32) {
        set_data_device_selection(&self.handle, &self.seat, types(copy), copy);
        self.current = None;
    }
}

impl SeatHandler for Seen {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn cursor_image(&mut self, _: &Seat<Self>, _: CursorImageStatus) {}
}

/// Smithay's seats need it for cursors. Nothing here has a surface.
impl CompositorHandler for Seen {
    fn compositor_state(&mut self) -> &mut CompositorState {
        unreachable!("this desktop has no surfaces")
    }

    fn client_compositor_state<'a>(&self, _: &'a Client) -> &'a CompositorClientState {
        unreachable!("this desktop has no surfaces")
    }

    fn commit(&mut self, _: &WlSurface) {}
}

impl SelectionHandler for Seen {
    /// The number of the copy.
    type SelectionUserData = u32;

    fn new_selection(
        &mut self,
        target: SelectionTarget,
        source: Option<SelectionSource>,
        _: Seat<Self>,
    ) {
        assert_eq!(target, SelectionTarget::Clipboard);
        let source = source.expect("the display never empties the clipboard of others");
        // The caller knows the protocol.
        self.copies.push((Protocol::Neither, source.mime_types()));
    }

    fn send_selection(
        &mut self,
        target: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _: Seat<Self>,
        copy: &u32,
    ) {
        assert_eq!(target, SelectionTarget::Clipboard);
        self.pastes.push(Paste {
            copy: *copy,
            mime_type,
            fd,
        });
    }
}

impl ClientDndGrabHandler for Seen {}
impl ServerDndGrabHandler for Seen {}

impl DataDeviceHandler for Seen {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

impl PrimarySelectionHandler for Seen {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary
    }
}

delegate_seat!(Seen);
delegate_data_device!(Seen);
delegate_primary_selection!(Seen);

/// Smithay serves the protocol, except for what it leaves out.
macro_rules! data_control {
    ($variant:ident, $protocol:ident, $module:ident,
     $manager_mod:ident::$Manager:ident, $global:ident, $manager:ident,
     $device_mod:ident::$Device:ident, $device:ident,
     $source_mod:ident::$Source:ident, $source:ident) => {
        impl $module::DataControlHandler for Seen {
            fn data_control_state(&self) -> &$module::DataControlState {
                unreachable!("Smithay never asks for it")
            }
        }

        delegate_global_dispatch!(Seen: [
            $protocol::$manager_mod::$Manager: $module::$global
        ] => $module::DataControlState);
        delegate_dispatch!(Seen: [
            $protocol::$manager_mod::$Manager: $module::$manager
        ] => $module::DataControlState);

        impl Dispatch<$protocol::$device_mod::$Device, $module::$device> for Seen {
            fn request(
                seen: &mut Self,
                client: &Client,
                device: &$protocol::$device_mod::$Device,
                request: $protocol::$device_mod::Request,
                data: &$module::$device,
                handle: &DisplayHandle,
                init: &mut DataInit<'_, Self>,
            ) {
                let copies = seen.copies.len();
                let source = match &request {
                    $protocol::$device_mod::Request::SetSelection { source } => source.clone(),
                    _ => None,
                };
                <$module::DataControlState as Dispatch<_, _, Self>>::request(
                    seen, client, device, request, data, handle, init,
                );
                if seen.copies.len() > copies {
                    seen.copies[copies].0 = Protocol::$variant;
                    seen.current = source.map(|source| source.id());
                    if let Some(copy) = seen.interrupt.take() {
                        seen.copy(copy);
                    }
                }
            }
        }

        impl Dispatch<$protocol::$source_mod::$Source, $module::$source> for Seen {
            fn request(
                seen: &mut Self,
                client: &Client,
                source: &$protocol::$source_mod::$Source,
                request: $protocol::$source_mod::Request,
                data: &$module::$source,
                handle: &DisplayHandle,
                init: &mut DataInit<'_, Self>,
            ) {
                <$module::DataControlState as Dispatch<_, _, Self>>::request(
                    seen, client, source, request, data, handle, init,
                );
            }

            fn destroyed(
                seen: &mut Self,
                client: ClientId,
                source: &$protocol::$source_mod::$Source,
                data: &$module::$source,
            ) {
                <$module::DataControlState as Dispatch<_, _, Self>>::destroyed(
                    seen, client, source, data,
                );
                // Smithay empties the clipboard only when it looks at it next. Others do it at once.
                if seen.current.take_if(|current| *current == source.id()).is_some() {
                    clear_data_device_selection(&seen.handle, &seen.seat);
                }
            }
        }
    };
}

data_control!(
    Ext,
    ext,
    ext_data_control,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ExtDataControlManagerGlobalData,
    ExtDataControlManagerUserData,
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ExtDataControlDeviceUserData,
    ext_data_control_source_v1::ExtDataControlSourceV1,
    ExtDataControlSourceUserData
);
data_control!(
    Wlr,
    wlr,
    wlr_data_control,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    DataControlManagerGlobalData,
    DataControlManagerUserData,
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    DataControlDeviceUserData,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
    DataControlSourceUserData
);
