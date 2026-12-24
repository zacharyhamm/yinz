//! The scales of Wayland outputs that no window is on.
//!
//! winit has only `wl_output`'s scale for a monitor, which the compositor rounds up to a whole
//! number: 2 for an output at 1.5. A window learns its own fractional scale, but only that of the
//! output it is on. `xdg-output` gives the size an output has in the desktop's logical pixels, and
//! its mode divided by that is the scale.
//!
//! This uses a connection of its own. An event queue on winit's display would have to be gone
//! before winit closes that, and the window's state outlives the event loop.

use std::collections::BTreeMap;
use wayland_client::{
    backend::WaylandError,
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use yinz_runtime::errors::prelude::*;

/// The first version of `wl_output` that tells an output's name.
const NAMED_OUTPUT: u32 = 4;

/// The outputs' scales, once [`Self::refresh`] was called.
#[derive(Default)]
pub(crate) enum OutputScales {
    #[default]
    Unused,
    Live(Live),
    /// The compositor could not be asked. This does not change while the window is open.
    Unavailable,
}

impl OutputScales {
    /// Take in what the compositor said since the last call. Only the first call waits for it.
    pub(crate) fn refresh(&mut self) {
        let refreshed = match self {
            Self::Unused => Connection::connect_to_env()
                .context("connect to the Wayland compositor")
                .and_then(Live::open)
                .map(|live| *self = Self::Live(live)),
            Self::Live(live) => live.refresh(),
            Self::Unavailable => return,
        };
        if let Err(error) = refreshed {
            log::warn!("the scales of the other Wayland outputs are unknown: {error:#}");
            *self = Self::Unavailable;
        }
    }

    /// The scale of the output with this name, if it is on and the compositor says how large it is.
    pub(crate) fn of(&self, name: &str) -> Option<f64> {
        let Self::Live(live) = self else { return None };
        let mut outputs = live.outputs.by_global.values();
        outputs
            .find(|output| output.name.as_deref() == Some(name))?
            .scale()
    }
}

pub(crate) struct Live {
    queue: EventQueue<Outputs>,
    outputs: Outputs,
}

impl Live {
    fn open(connection: Connection) -> Result<Self> {
        let mut queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut outputs = Outputs::default();
        // The first brings the globals, the second what they say about themselves.
        for _ in 0..2 {
            queue
                .roundtrip(&mut outputs)
                .context("ask the Wayland compositor for its outputs")?;
        }
        Ok(Self { queue, outputs })
    }

    fn refresh(&mut self) -> Result<()> {
        if let Some(events) = self.queue.prepare_read() {
            match events.read() {
                Ok(_) => {},
                Err(WaylandError::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {},
                Err(error) => return Err(error).context("read the Wayland compositor's events"),
            }
        }
        self.queue
            .dispatch_pending(&mut self.outputs)
            .context("follow the Wayland compositor's outputs")?;
        // A new output is asked about while its announcement is handled.
        match self.queue.flush() {
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                Ok(())
            },
            flushed => flushed.context("ask the Wayland compositor about its outputs"),
        }
    }
}

#[derive(Default)]
struct Outputs {
    manager: Option<ZxdgOutputManagerV1>,
    by_global: BTreeMap<u32, Output>,
}

struct Output {
    proxy: WlOutput,
    described: Option<ZxdgOutputV1>,
    name: Option<String>,
    mode: (i32, i32),
    /// The scale rounded up, which is 1 unless the compositor says otherwise.
    whole: i32,
    logical: Option<(i32, i32)>,
}

impl Outputs {
    /// Ask for the logical size of every output that was not asked about yet.
    fn describe(&mut self, queue: &QueueHandle<Self>) {
        let Some(manager) = &self.manager else { return };
        for (global, output) in &mut self.by_global {
            output
                .described
                .get_or_insert_with(|| manager.get_xdg_output(&output.proxy, queue, *global));
        }
    }
}

impl Output {
    fn scale(&self) -> Option<f64> {
        scale(self.mode, self.logical?, self.whole)
    }
}

/// The scale of an output with this mode and logical size, which `whole` is rounded up from.
fn scale(mode: (i32, i32), logical: (i32, i32), whole: i32) -> Option<f64> {
    // The mode is not turned with the output.
    let long = |(width, height): (i32, i32)| f64::from(width.max(height));
    let (mode, logical) = (long(mode), long(logical));
    if mode <= 0.0 || logical <= 0.0 {
        return None;
    }
    let exact = mode / logical;
    // The logical size is whole as well.
    let slack = exact / logical;
    let whole = f64::from(whole);
    // A compositor that lays its outputs out in physical pixels gives the mode as the logical size.
    let related = exact > whole - 1.0 + slack && exact < whole + slack;
    Some(if related { exact.min(whole) } else { whole })
}

impl Dispatch<WlRegistry, ()> for Outputs {
    fn event(
        outputs: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == WlOutput::interface().name && version >= NAMED_OUTPUT {
                    let output = Output {
                        proxy: registry.bind(name, NAMED_OUTPUT, queue, name),
                        described: None,
                        name: None,
                        mode: (0, 0),
                        whole: 1,
                        logical: None,
                    };
                    outputs.by_global.insert(name, output);
                } else if interface == ZxdgOutputManagerV1::interface().name {
                    outputs.manager = Some(registry.bind(name, version.min(3), queue, ()));
                }
                outputs.describe(queue);
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(output) = outputs.by_global.remove(&name) {
                    if let Some(described) = output.described {
                        described.destroy();
                    }
                    output.proxy.release();
                }
            },
            _ => {},
        }
    }
}

impl Dispatch<WlOutput, u32> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = outputs.by_global.get_mut(global) else {
            return;
        };
        match event {
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => output.mode = (width, height),
            wl_output::Event::Scale { factor } => output.whole = factor,
            wl_output::Event::Name { name } => output.name = Some(name),
            _ => {},
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event
            && let Some(output) = outputs.by_global.get_mut(global)
        {
            output.logical = Some((width, height));
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for Outputs {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: zxdg_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
#[path = "../unit/output_scale_tests.rs"]
mod tests;
