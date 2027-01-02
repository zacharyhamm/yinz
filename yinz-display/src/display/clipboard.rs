//! The clipboard that the app shares with the desktop. What other programs copy there is the
//! display's own selection for the app, and what the app copies is offered to them. Without a
//! desktop, the app has a clipboard of its own.
//!
//! Smithay has the app's side. It does not say which source the app copies from, nor when that is
//! gone, so the requests pass through here first.
use super::Display;
use crate::data_control::{DataControl, Offer, Reader};
use anyhow::{anyhow, Context};
use smithay::{
    input::Seat,
    reexports::{
        calloop::{generic::Generic, Interest, Mode, PostAction},
        wayland_server::{
            backend::ClientId,
            delegate_dispatch, delegate_global_dispatch,
            protocol::{
                wl_data_device::{self, WlDataDevice},
                wl_data_device_manager::WlDataDeviceManager,
                wl_data_source::{self, WlDataSource},
                wl_surface::WlSurface,
            },
            Client, DataInit, Dispatch, DisplayHandle, Resource,
        },
    },
    wayland::selection::{
        data_device::{
            clear_data_device_selection, current_data_device_selection_userdata,
            set_data_device_focus, set_data_device_selection, DataDeviceState, DataDeviceUserData,
            DataSourceUserData,
        },
        SelectionHandler, SelectionSource, SelectionTarget,
    },
};
use std::{
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

#[derive(Default)]
pub(super) struct Clipboard {
    /// None if the app shares its clipboard with nobody.
    desktop: Option<DataControl>,
    /// The desktop's connection is watched for space.
    waits: bool,
    /// The app's last copy, unless it has cleared that.
    copy: Option<WlDataSource>,
    /// Smithay took the selection from the request that it handles now.
    accepted: bool,
}

impl Display {
    /// Share the clipboard with the desktop that listens on this socket. The app runs without that
    /// too.
    pub(crate) fn share_clipboard(&mut self, socket: Option<&Path>) {
        let Some(socket) = socket else {
            log::info!(
                "{} has a clipboard of its own, as WAYLAND_DISPLAY names no desktop",
                self.app.name()
            );
            return;
        };
        if let Err(error) = self.connect_clipboard(socket) {
            log::warn!("{} has a clipboard of its own: {error:#}", self.app.name());
        }
    }

    fn connect_clipboard(&mut self, socket: &Path) -> anyhow::Result<()> {
        let desktop = DataControl::connect(socket)?;
        let stream = desktop.stream().try_clone();
        let stream = stream.context("share the desktop's connection")?;
        self.timers
            .insert_source(
                Generic::new(stream, Interest::READ, Mode::Level),
                |_, _, display| Ok(display.hear_desktop()),
            )
            // The error holds the source, which cannot be shared with `anyhow`.
            .map_err(|error| anyhow!("watch the desktop: {}", error.error))?;
        self.clipboard.desktop = Some(desktop);
        Ok(())
    }

    fn hear_desktop(&mut self) -> PostAction {
        let Some(desktop) = &mut self.clipboard.desktop else {
            return PostAction::Remove;
        };
        if let Err(error) = desktop.hear() {
            log::warn!("{} has a clipboard of its own: {error:#}", self.app.name());
            self.clipboard.desktop = None;
            // Nobody has the desktop's last copy any more. The app's own one stays.
            let shared = current_data_device_selection_userdata(&self.seat).is_some();
            if shared || self.delivery.has_clipboard() {
                self.delivery.push_clipboard(None);
                self.deliver();
            }
            return PostAction::Remove;
        }
        self.sync_clipboard();
        PostAction::Continue
    }

    /// Tell each side what the other one did.
    pub(super) fn sync_clipboard(&mut self) {
        let Some(desktop) = &mut self.clipboard.desktop else {
            return;
        };
        let waits = desktop.tell();
        let (readers, news) = (desktop.readers(), desktop.news());
        if waits {
            self.tell_desktop_later();
        }
        if readers.is_empty() && news.is_none() {
            return;
        }
        for reader in readers {
            self.delivery.push_reader(reader);
        }
        if let Some(offer) = news {
            self.delivery.push_clipboard(offer);
        }
        self.deliver();
    }

    fn tell_desktop_later(&mut self) {
        let Some(desktop) = &self.clipboard.desktop else {
            return;
        };
        if self.clipboard.waits {
            return;
        }
        let watched = self.when_read(desktop.stream(), |display| {
            display.clipboard.waits = false;
            display.sync_clipboard();
        });
        match watched {
            Ok(()) => self.clipboard.waits = true,
            // The next event tries again.
            Err(error) => log::warn!("could not wait for the desktop: {error}"),
        }
    }

    /// Give the app what is in the desktop's clipboard. It hears of that once it has the focus.
    pub(super) fn offer_to_app(&self, offer: Option<Offer>) {
        match offer {
            Some(offer) => {
                set_data_device_selection(&self.handle, &self.seat, offer.types(), offer)
            },
            None => clear_data_device_selection(&self.handle, &self.seat),
        }
    }

    /// Let the app write to another program. This closes the display's own descriptor, so a reader
    /// of a copy that is gone gets nothing.
    pub(super) fn serve(
        &self,
        Reader {
            source,
            mime_type,
            fd,
        }: Reader,
    ) {
        if source.is_alive() {
            source.send(mime_type, fd.as_fd());
        }
    }

    /// The app has the clipboard only together with the keyboard.
    pub(super) fn focus_clipboard(&self, surface: Option<&WlSurface>) {
        let client = surface.and_then(Resource::client);
        set_data_device_focus(&self.handle, &self.seat, client);
    }

    /// The app has copied something. The desktop hears of it after this event.
    fn copied(&mut self, copy: Option<WlDataSource>) {
        if copy.is_some() {
            // What the app has not been sent yet is older.
            self.delivery.forget_clipboard();
        }
        self.clipboard.copy.clone_from(&copy);
        if let Some(desktop) = &mut self.clipboard.desktop {
            desktop.set(copy);
        }
    }
}

impl SelectionHandler for Display {
    /// What the desktop's clipboard was when the app was offered it.
    type SelectionUserData = Offer;

    fn new_selection(
        &mut self,
        _target: SelectionTarget,
        _source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        self.clipboard.accepted = true;
    }

    fn send_selection(
        &mut self,
        _target: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        offer: &Offer,
    ) {
        if let Some(desktop) = &self.clipboard.desktop {
            desktop.read(offer, mime_type, &fd);
        }
    }
}

delegate_global_dispatch!(Display: [WlDataDeviceManager: ()] => DataDeviceState);
delegate_dispatch!(Display: [WlDataDeviceManager: ()] => DataDeviceState);

impl Dispatch<WlDataDevice, DataDeviceUserData> for Display {
    fn request(
        display: &mut Self,
        client: &Client,
        device: &WlDataDevice,
        request: wl_data_device::Request,
        data: &DataDeviceUserData,
        handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let copy = match &request {
            wl_data_device::Request::SetSelection { source, .. } => source.clone(),
            _ => None,
        };
        <DataDeviceState as Dispatch<_, _, Self>>::request(
            display, client, device, request, data, handle, init,
        );
        if std::mem::take(&mut display.clipboard.accepted) {
            display.copied(copy);
        }
    }
}

impl Dispatch<WlDataSource, DataSourceUserData> for Display {
    fn request(
        display: &mut Self,
        client: &Client,
        source: &WlDataSource,
        request: wl_data_source::Request,
        data: &DataSourceUserData,
        handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        <DataDeviceState as Dispatch<_, _, Self>>::request(
            display, client, source, request, data, handle, init,
        );
    }

    fn destroyed(
        display: &mut Self,
        client: ClientId,
        source: &WlDataSource,
        data: &DataSourceUserData,
    ) {
        <DataDeviceState as Dispatch<_, _, Self>>::destroyed(display, client, source, data);
        if display.clipboard.copy.as_ref() == Some(source) {
            display.copied(None);
        }
    }
}
