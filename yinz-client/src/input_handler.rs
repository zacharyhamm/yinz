//! Main input logic.
use crate::{
    nested_reannounce::NestedReannounce, os_input_output::ClientOsApi,
    stdin_ansi_parser::AnsiStdinInstruction, ClientId, ClientInstruction, CommandIsExecuting,
    InputInstruction,
};
use yinz_key_codec::keys::cast_termwiz_key;
use yinz_key_codec::vendored::termwiz::input::InputEvent;
use yinz_key_codec::vendored::termwiz::input::Modifiers;
use yinz_key_codec::vendored::termwiz::input::MouseButtons;
use yinz_key_codec::vendored::termwiz::input::MouseEvent as TermwizMouseEvent;
use yinz_key_codec::vendored::termwiz::input::PixelMouseEvent;
use yinz_runtime::channels::SenderWithContext;
use yinz_runtime::channels::OPENCALLS;
use yinz_runtime::channels::{self, Receiver, RecvError, Select, TryRecvError};
use yinz_runtime::errors::prelude::*;
use yinz_types::diagnostics::ContextType;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::keys::KeyWithModifier;
use yinz_types::mouse::{MouseEvent, MouseEventType};
use yinz_types::pane_size::Size;
use yinz_types::pointer::{PixelMotion, PointerOffset, WantedMotion};
use yinz_types::position::Position;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ExitReason, yinz_ipc::nested_session,
    yinz_ipc::nested_session::NestedSessionMessage, yinz_types::input::actions::Action,
    yinz_types::input::options::Options,
};

fn is_cancel_key(instruction: &InputInstruction) -> bool {
    match instruction {
        InputInstruction::KeyEvent(InputEvent::Key(key), raw) => {
            raw == &[3]
                || cast_termwiz_key(key.clone(), raw, |_| false).is_some_and(|key| {
                    key.is_key_with_ctrl_modifier(yinz_types::keys::BareKey::Char('c'))
                })
        },
        InputInstruction::KeyWithModifierEvent(key, raw, _) => {
            raw == &[3] || key.is_key_with_ctrl_modifier(yinz_types::keys::BareKey::Char('c'))
        },
        _ => false,
    }
}

/// How the client loop, and the forward-timeout runtime it arms, reach the input thread.
///
/// The input thread waits for room in the client loop's bounded queue (screensaver wakes,
/// synchronized-output answers, nested-session pongs), so nothing travelling the other way may
/// wait for room in the input thread's queue: with both queues full each thread would wait on the
/// other forever. A forward deadline firing on the single-threaded timeout runtime must not wait
/// either, or one full queue would hold up every other forward's deadline. This channel is
/// therefore unbounded. What travels on it is limited by the server: a mouse-mode change per
/// configuration update and one completion per forwarded host query, which the server dispatches
/// one at a time.
#[derive(Clone)]
pub(crate) struct InputControlSender(SenderWithContext<InputInstruction>);

impl InputControlSender {
    /// Queue `instruction` for the input thread without waiting.
    pub(crate) fn send(&self, instruction: InputInstruction) -> Result<()> {
        self.0
            .send(instruction)
            .to_anyhow()
            .context("the input thread has stopped")
    }
}

/// The channel behind [`InputControlSender`]; its receiver goes to [`input_loop`].
pub(crate) fn input_control_channel() -> (
    InputControlSender,
    Receiver<(InputInstruction, ErrorContext)>,
) {
    let (sender, receiver) = channels::unbounded();
    (InputControlSender(SenderWithContext::new(sender)), receiver)
}

/// Waits for the next instruction, taking queued control instructions before queued input.
///
/// The client loop queues a stale forward's completion before it writes the query that opens the
/// next forward, so preferring control keeps completions in the order the server dispatched them
/// even though the next one may come back through the stdin thread's queue. Once the control
/// channel disconnects only `input` is read.
fn recv_prioritized<T>(
    control: &mut Option<Receiver<T>>,
    input: &Receiver<T>,
) -> Result<T, RecvError> {
    loop {
        let Some(control_receiver) = control.as_ref() else {
            return input.recv();
        };
        match control_receiver.try_recv() {
            Ok(message) => return Ok(message),
            Err(TryRecvError::Disconnected) => {
                *control = None;
                continue;
            },
            Err(TryRecvError::Empty) => {},
        }
        match input.try_recv() {
            Ok(message) => return Ok(message),
            Err(TryRecvError::Disconnected) => return Err(RecvError),
            Err(TryRecvError::Empty) => {},
        }
        // Only wait here; the next pass takes from control first if both became ready.
        let mut select = Select::new();
        select.recv(control_receiver);
        select.recv(input);
        select.ready();
    }
}

/// Forwards terminal input to the server, which owns the current mode and keybindings.
struct InputHandler {
    os_input: Box<dyn ClientOsApi>,
    options: Options,
    command_is_executing: CommandIsExecuting,
    send_client_instructions: SenderWithContext<ClientInstruction>,
    activity: Option<crate::screensaver::SharedActivity>,
    should_exit: bool,
    receive_input_instructions: Receiver<(InputInstruction, ErrorContext)>,
    /// Instructions from the client loop; see [`InputControlSender`].
    receive_input_control: Option<Receiver<(InputInstruction, ErrorContext)>>,
    mouse_mode_active: bool,
    held_buttons: Vec<MouseButtons>,
    pixel_mouse: PixelMouse,
    /// The transport generation that `pixel_mouse.motion_wanted` belongs to.
    server_generation: Option<u64>,
    nested_reannounce: NestedReannounce,
}

/// What decides whether the host reports the mouse in pixels, and which of its motion is sent.
#[derive(Default)]
struct PixelMouse {
    supported: bool,
    cell_known: bool,
    /// Pixel reports were asked for since the mouse was last enabled.
    enabled: bool,
    /// The mode was found on before this client asked for it, and was turned off once.
    cleared: bool,
    motion_wanted: WantedMotion,
    /// The motion that would repeat what was last sent.
    last: Option<MouseEvent>,
}

/// The cell of a pixel report, and the place in it. Positions past the grid go to its nearest
/// cell and have no place in it. `None` if the pointer is outside the window and holds nothing.
fn locate_pixels(
    report: PixelMouseEvent,
    size: Size,
) -> Option<(TermwizMouseEvent, Option<PointerOffset>)> {
    let axis = |pixel: i32, cell: u16, cells: usize| {
        let last = u16::try_from(cells.saturating_sub(1)).unwrap_or(u16::MAX - 1);
        // Pixels count from 1, but some hosts count from 0.
        let Ok(pixel) = u32::try_from(pixel) else {
            return (0, None);
        };
        let pixel = pixel.saturating_sub(1);
        match u16::try_from(pixel / u32::from(cell)) {
            Ok(index) if index <= last => (index, Some((pixel % u32::from(cell)) as u16)),
            _ => (last, None),
        }
    };
    let outside = report.x_pixels < 0 || report.y_pixels < 0;
    if outside
        && (report.event_type == MouseEventType::Press
            || report.event_type == MouseEventType::Motion && report.mouse_buttons.is_empty())
    {
        return None;
    }
    let (x, dx) = axis(report.x_pixels, report.cell.0, size.cols);
    let (y, dy) = axis(report.y_pixels, report.cell.1, size.rows);
    Some((
        TermwizMouseEvent {
            event_type: report.event_type,
            x: x + 1,
            y: y + 1,
            mouse_buttons: report.mouse_buttons,
            modifiers: report.modifiers,
        },
        dx.zip(dy)
            .and_then(|at| PointerOffset::new(at, report.cell)),
    ))
}

pub(crate) fn from_termwiz(
    mut event: TermwizMouseEvent,
    held: &mut Vec<MouseButtons>,
) -> Option<MouseEvent> {
    let mut buttons = event.mouse_buttons;
    // The decoder consumes SGR wheel releases as buttonless reports. A
    // generic release has its own flag and must still end a drag.
    if event.event_type == MouseEventType::Release && buttons.is_empty() {
        return None;
    }
    if event.event_type == MouseEventType::Motion && buttons.is_empty() && !held.is_empty() {
        // A hover means no buttons remain down, even if we missed a release.
        event.event_type = MouseEventType::Release;
        buttons.extend(held.drain(..));
    } else if buttons == MouseButtons::GENERIC_RELEASE {
        buttons = held.pop().unwrap_or_default();
    } else if buttons.intersects(MouseButtons::LEFT | MouseButtons::MIDDLE | MouseButtons::RIGHT) {
        // SGR names one button per report. Remember the most recently pressed or
        // dragged button, so a chord can end without losing the original drag.
        held.retain(|button| *button != buttons);
        if event.event_type != MouseEventType::Release {
            held.push(buttons.clone());
        }
    }
    let positive = buttons.contains(MouseButtons::WHEEL_POSITIVE);
    Some(MouseEvent {
        event_type: event.event_type,
        position: Position::new(
            i32::from(event.y.saturating_sub(1)),
            event.x.saturating_sub(1),
        ),
        left: buttons.contains(MouseButtons::LEFT),
        right: buttons.contains(MouseButtons::RIGHT),
        middle: buttons.contains(MouseButtons::MIDDLE),
        wheel_up: buttons.contains(MouseButtons::VERT_WHEEL) && positive,
        wheel_down: buttons.contains(MouseButtons::VERT_WHEEL) && !positive,
        wheel_right: buttons.contains(MouseButtons::HORZ_WHEEL) && positive,
        wheel_lines: 0,
        wheel_left: buttons.contains(MouseButtons::HORZ_WHEEL) && !positive,
        shift: event.modifiers.contains(Modifiers::SHIFT),
        alt: event.modifiers.contains(Modifiers::ALT),
        ctrl: event.modifiers.contains(Modifiers::CTRL),
    })
}

impl InputHandler {
    /// Returns a new [`InputHandler`] with the attributes specified as arguments.
    fn new(
        os_input: Box<dyn ClientOsApi>,
        command_is_executing: CommandIsExecuting,
        options: Options,
        send_client_instructions: SenderWithContext<ClientInstruction>,
        receive_input_instructions: Receiver<(InputInstruction, ErrorContext)>,
        receive_input_control: Receiver<(InputInstruction, ErrorContext)>,
        nested_reannounce: NestedReannounce,
    ) -> Self {
        InputHandler {
            os_input,
            options,
            command_is_executing,
            send_client_instructions,
            activity: None,
            should_exit: false,
            receive_input_instructions,
            receive_input_control: Some(receive_input_control),
            mouse_mode_active: false,
            held_buttons: Vec::new(),
            pixel_mouse: PixelMouse::default(),
            server_generation: None,
            nested_reannounce,
        }
    }

    /// Main input event loop. Forwards terminal events and dispatches client actions.
    fn handle_input(&mut self) {
        let mut err_ctx = OPENCALLS.with(|ctx| *ctx.borrow());
        yinz_runtime::errors::add_call(&mut err_ctx, ContextType::StdinHandler);
        if self.options.mouse_mode.unwrap_or(true) {
            self.os_input.enable_mouse().non_fatal();
            self.mouse_mode_active = true;
            self.update_pixel_mouse();
        }
        loop {
            if self.should_exit {
                break;
            }
            let received = recv_prioritized(
                &mut self.receive_input_control,
                &self.receive_input_instructions,
            )
            .map(|(instruction, context)| {
                let (stamp, instruction) = match instruction {
                    InputInstruction::FromGeneration(stamp, instruction) => {
                        (Some(stamp), *instruction)
                    },
                    instruction => (None, instruction),
                };
                (stamp, instruction, context)
            });
            let received = match received {
                Ok((stamp, instruction, context)) => {
                    if let Some(control) = self.os_input.remote_recovery() {
                        // Terminal state remains current across transport generations.
                        // Let focus changes reach the recovery cache even while offline.
                        let terminal_state = matches!(
                            instruction,
                            InputInstruction::AnsiStdinInstructions(_)
                                | InputInstruction::HostTerminalFocusChanged(_)
                                | InputInstruction::KeyEvent(
                                    InputEvent::FocusGained | InputEvent::FocusLost,
                                    _
                                )
                        );
                        let current = control.stamp();
                        self.os_input.pin_input_generation(current.0);
                        if self.server_generation.replace(current.0) != Some(current.0) {
                            // Another attachment asks again for what it wants.
                            self.pixel_mouse.motion_wanted = WantedMotion::PerCell;
                            self.pixel_mouse.last = None;
                        }
                        let offline = !current.1 || stamp.is_some_and(|stamp| !stamp.1);
                        if offline && is_cancel_key(&instruction) {
                            control.cancel();
                        }
                        if !terminal_state
                            && !matches!(instruction, InputInstruction::Exit)
                            && (offline || stamp.is_some_and(|stamp| stamp.0 != current.0))
                        {
                            continue;
                        }
                    }
                    Ok((instruction, context))
                },
                Err(error) => Err(error),
            };
            if let Ok((instruction, _)) = &received
                && let Some(activity) = &self.activity
            {
                match crate::screensaver::record_input(
                    activity,
                    instruction,
                    std::time::Instant::now(),
                ) {
                    Ok(true) => {
                        self.send_client_instructions
                            .send(ClientInstruction::UserActivity)
                            .context("wake screensaver")
                            .non_fatal();
                        continue;
                    },
                    Ok(false) => {},
                    Err(error) => {
                        Err::<(), _>(error).non_fatal();
                    },
                }
            }
            match received {
                Ok((InputInstruction::KeyEvent(input_event, raw_bytes), _error_context)) => {
                    match input_event {
                        InputEvent::Key(key_event) => {
                            // The server disambiguates legacy Ctrl-J using its current bindings.
                            let key = cast_termwiz_key(key_event, &raw_bytes, |_| false);
                            // A key yinz has no name for (a media key, a bare modifier)
                            // is neither bound nor forwarded.
                            if let Some(key) = key {
                                self.handle_key(&key, raw_bytes, false);
                            }
                        },
                        InputEvent::PixelMouse(report) => {
                            let size = self.os_input.get_terminal_size();
                            if let Some((report, offset)) = locate_pixels(report, size)
                                && let Some(event) = from_termwiz(report, &mut self.held_buttons)
                            {
                                self.handle_pixel_mouse_event(event, offset);
                            }
                        },
                        InputEvent::Mouse(mouse_event) => {
                            self.pixel_mouse.last = None;
                            if let Some(event) = from_termwiz(mouse_event, &mut self.held_buttons) {
                                self.handle_mouse_event(&event);
                            }
                        },
                        InputEvent::FocusGained => {
                            self.os_input.send_to_server(
                                ClientToServerMsg::HostTerminalFocusChanged { focused: true },
                            );
                        },
                        InputEvent::FocusLost => {
                            self.os_input.send_to_server(
                                ClientToServerMsg::HostTerminalFocusChanged { focused: false },
                            );
                        },
                        InputEvent::Paste(pasted_text) => {
                            self.os_input
                                .send_to_server(ClientToServerMsg::Paste(pasted_text));
                        },
                        _ => {},
                    }
                },
                Ok((
                    InputInstruction::KeyWithModifierEvent(key_with_modifier, raw_bytes, is_kitty),
                    _error_context,
                )) => {
                    self.handle_key(&key_with_modifier, raw_bytes, is_kitty);
                },
                Ok((
                    InputInstruction::AnsiStdinInstructions(ansi_stdin_instructions),
                    _error_context,
                )) => {
                    for ansi_instruction in ansi_stdin_instructions {
                        self.handle_stdin_ansi_instruction(ansi_instruction);
                    }
                },
                Ok((InputInstruction::DesktopNotificationResponse(raw_bytes), _error_context)) => {
                    self.os_input
                        .send_to_server(ClientToServerMsg::DesktopNotificationResponse {
                            raw_bytes,
                        });
                },
                Ok((
                    InputInstruction::ForwardedReplyFromHostComplete { token, reply_bytes },
                    _error_context,
                )) => {
                    self.os_input
                        .send_to_server(ClientToServerMsg::ForwardedReplyFromHost {
                            token,
                            reply_bytes,
                        });
                },
                Ok((
                    InputInstruction::NestedSessionFrameFromHost(payload_bytes),
                    _error_context,
                )) => {
                    self.handle_nested_session_frame_from_host(payload_bytes);
                },
                Ok((InputInstruction::HostTerminalFocusChanged(focused), _error_context)) => {
                    self.os_input
                        .send_to_server(ClientToServerMsg::HostTerminalFocusChanged { focused });
                },
                Ok((InputInstruction::ModifiersHeldChanged(modifiers), _error_context)) => {
                    self.os_input
                        .send_to_server(ClientToServerMsg::ModifiersHeld { modifiers });
                },
                Ok((InputInstruction::SetPixelMotion(wanted), _error_context)) => {
                    self.pixel_mouse.motion_wanted = wanted;
                },
                Ok((InputInstruction::SetMouseMode(enabled), _error_context)) => {
                    self.set_configured_mouse_mode(enabled);
                },
                Ok((InputInstruction::Exit, _error_context)) => {
                    self.should_exit = true;
                },
                Ok((InputInstruction::FromGeneration(..), _)) => {
                    unreachable!("input generation already checked")
                },
                Err(err) => panic!("Encountered read error: {:?}", err),
            }
        }
    }
    fn set_configured_mouse_mode(&mut self, enabled: bool) {
        if enabled != self.options.mouse_mode.unwrap_or(true) {
            let result = self.switch_mouse_mode(enabled);
            result.context("updating configured mouse mode").non_fatal();
        }
        self.options.mouse_mode = Some(enabled);
    }

    fn switch_mouse_mode(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            self.os_input.enable_mouse()?;
            // That ends with mode 1006, which can take the place of pixel reports.
            self.pixel_mouse.enabled = false;
        } else {
            // First, so that its answer marks the end of pixel reports.
            if std::mem::take(&mut self.pixel_mouse.enabled) {
                self.os_input.set_pixel_mouse(false).non_fatal();
            }
            self.os_input.disable_mouse()?;
            self.held_buttons.clear();
        }
        self.pixel_mouse.last = None;
        self.mouse_mode_active = enabled;
        self.update_pixel_mouse();
        Ok(())
    }

    /// Ask for pixel reports once the host is known to have them and its cell size is known.
    fn update_pixel_mouse(&mut self) {
        let pixels = &mut self.pixel_mouse;
        if self.mouse_mode_active && pixels.supported && pixels.cell_known && !pixels.enabled {
            let result = self.os_input.set_pixel_mouse(true);
            pixels.enabled = result.is_ok();
            result.context("enable pixel mouse reports").non_fatal();
        }
    }

    fn handle_key(
        &mut self,
        key: &KeyWithModifier,
        raw_bytes: Vec<u8>,
        is_kitty_keyboard_protocol: bool,
    ) {
        // we interpret the keys into actions on the server side so that we can change the
        // keybinds at runtime
        self.os_input.send_to_server(ClientToServerMsg::Key {
            key: key.clone(),
            raw_bytes,
            is_kitty_keyboard_protocol,
        });
    }
    fn handle_stdin_ansi_instruction(&mut self, ansi_stdin_instructions: AnsiStdinInstruction) {
        match ansi_stdin_instructions {
            AnsiStdinInstruction::PixelMouse { supported, active } => {
                self.pixel_mouse.supported = supported;
                self.update_pixel_mouse();
                // An earlier program left it on, and without a cell size it is of no use.
                if active
                    && !self.pixel_mouse.enabled
                    && self.mouse_mode_active
                    && !std::mem::replace(&mut self.pixel_mouse.cleared, true)
                {
                    self.os_input.set_pixel_mouse(false).non_fatal();
                }
            },
            AnsiStdinInstruction::PixelDimensions(mut pixel_dimensions) => {
                if pixel_dimensions
                    .character_cell_size
                    .is_some_and(|cell| cell.width != 0 && cell.height != 0)
                {
                    self.pixel_mouse.cell_known = true;
                    self.update_pixel_mouse();
                }
                if pixel_dimensions.text_area_size.is_some() {
                    pixel_dimensions.text_area_grid_size = Some(self.os_input.get_terminal_size());
                }
                self.os_input
                    .send_to_server(ClientToServerMsg::TerminalPixelDimensions {
                        pixel_dimensions,
                    });
            },
            AnsiStdinInstruction::BackgroundColor(background_color_instruction) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::BackgroundColor {
                        color: background_color_instruction,
                    });
            },
            AnsiStdinInstruction::ForegroundColor(foreground_color_instruction) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::ForegroundColor {
                        color: foreground_color_instruction,
                    });
            },
            AnsiStdinInstruction::ColorRegisters(color_registers) => {
                let color_registers: Vec<_> = color_registers
                    .into_iter()
                    .map(|(index, color)| yinz_ipc::ipc::ColorRegister { index, color })
                    .collect();
                self.os_input
                    .send_to_server(ClientToServerMsg::ColorRegisters { color_registers });
            },
            AnsiStdinInstruction::SynchronizedOutput(enabled) => {
                // The server is told about this by the client loop rather than from here: it is
                // the one that owns the flavour, and two threads telling the server about the
                // same decision can leave it holding the opposite of what the client does.
                self.send_client_instructions
                    .send(ClientInstruction::SetSynchronizedOutput(enabled))
                    .to_anyhow()
                    .context("failed to forward the synchronized-output answer")
                    .non_fatal();
            },
            // The client loop turns the reports on and owns what they say: it knows whether the
            // server of each connection can be told.
            AnsiStdinInstruction::VisibilityReportsSupport(supported) => {
                self.send_client_instructions
                    .send(ClientInstruction::SetVisibilityReports(supported))
                    .to_anyhow()
                    .context("failed to forward the visibility-report answer")
                    .non_fatal();
            },
            AnsiStdinInstruction::WindowVisibility(visible) => {
                self.send_client_instructions
                    .send(ClientInstruction::SetWindowVisibility(visible))
                    .to_anyhow()
                    .context("failed to forward the window's visibility")
                    .non_fatal();
            },
            AnsiStdinInstruction::HostTerminalThemeChanged(mode) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::HostTerminalThemeChanged { mode });
            },
            AnsiStdinInstruction::KittyGraphicsSupport(supported) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::KittyGraphicsSupport { supported });
            },
            AnsiStdinInstruction::KittyKeyboardSupport(supported) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::KittyKeyboardSupport { supported });
            },
            AnsiStdinInstruction::SixelSupport(supported) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::SixelSupport { supported });
            },
        }
    }
    fn handle_nested_session_frame_from_host(&mut self, payload_bytes: Vec<u8>) {
        self.nested_reannounce.note_host_contact();
        match nested_session::decode_payload(&payload_bytes) {
            Some(NestedSessionMessage::Ping) => {
                self.send_client_instructions
                    .send(ClientInstruction::EmitNestedSessionFrame(
                        nested_session::encode_payload(&NestedSessionMessage::Pong),
                    ))
                    .to_anyhow()
                    .context("failed to answer the host's nested-session ping")
                    .non_fatal();
            },
            Some(_) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::NestedSessionFrameFromHost {
                        payload_bytes,
                    });
            },
            None => {
                log::debug!("dropping undecodable nested session frame from host");
            },
        }
    }
    /// Hosts report motion per cell or per pixel. Send the motion that a cell host would report,
    /// and the rest only while the server wants it and never as a mouse event.
    fn handle_pixel_mouse_event(&mut self, event: MouseEvent, offset: Option<PointerOffset>) {
        if event.event_type == MouseEventType::Motion {
            if self.pixel_mouse.last == Some(event) {
                let held = event.left || event.middle || event.right;
                match (self.pixel_mouse.motion_wanted, offset) {
                    (WantedMotion::Pixels, Some(offset)) => self.os_input.send_to_server(
                        ClientToServerMsg::PixelMotion(PixelMotion::Cell { event, offset }),
                    ),
                    // The server scrolls a selection one step per motion past the grid.
                    (WantedMotion::PastGrid | WantedMotion::Pixels, None) if held => {
                        self.handle_mouse_event(&event)
                    },
                    _ => {},
                }
                return;
            }
            self.pixel_mouse.last = Some(event);
        } else {
            // As in a cell host, a press holds its cell, so a click that slips by a pixel is no
            // drag. Only a program that asked for pixels learns of it, as of other motion inside
            // a cell. A wheel step has no button.
            let held = event.left || event.middle || event.right;
            let holds = event.event_type == MouseEventType::Press && held;
            self.pixel_mouse.last = holds.then_some(MouseEvent {
                event_type: MouseEventType::Motion,
                ..event
            });
        }
        match offset {
            Some(offset) => self
                .os_input
                .send_to_server(ClientToServerMsg::Mouse { event, offset }),
            None => self.handle_mouse_event(&event),
        }
    }
    fn handle_mouse_event(&mut self, mouse_event: &MouseEvent) {
        self.dispatch_action(
            Action::MouseEvent {
                event: *mouse_event,
            },
            None,
        );
    }
    /// Dispatches an [`Action`].
    ///
    /// This function's body dictates what each [`Action`] actually does when
    /// dispatched.
    ///
    /// # Return value
    /// Currently, this function returns a boolean that indicates whether
    /// [`Self::handle_input()`] should break after this action is dispatched.
    /// This is a temporary measure that is only necessary due to the way that the
    /// framework works, and shouldn't be necessary anymore once the test framework
    /// is revised. See [issue#183](https://github.com/zellij-org/zellij/issues/183).
    fn dispatch_action(&mut self, action: Action, client_id: Option<ClientId>) -> bool {
        let mut should_break = false;

        match action {
            Action::NoOp => {},
            Action::Quit => {
                self.os_input.send_to_server(ClientToServerMsg::Action {
                    action,
                    terminal_id: None,
                    client_id,
                    is_cli_client: false,
                });
                self.exit(ExitReason::Normal);
                should_break = true;
            },
            Action::Detach => {
                self.os_input.send_to_server(ClientToServerMsg::Action {
                    action,
                    terminal_id: None,
                    client_id,
                    is_cli_client: false,
                });
                self.exit(ExitReason::NormalDetached);
                should_break = true;
            },
            Action::SwitchSession { .. } => {
                self.os_input.send_to_server(ClientToServerMsg::Action {
                    action,
                    terminal_id: None,
                    client_id,
                    is_cli_client: false,
                });
                self.exit(ExitReason::NormalDetached);
                should_break = true;
            },
            Action::CloseFocus
            | Action::SwitchToMode { .. }
            | Action::ClearScreen
            | Action::NewPane { .. }
            | Action::Run { .. }
            | Action::NewTiledPane { .. }
            | Action::NewFloatingPane { .. }
            | Action::ToggleFloatingPanes
            | Action::TogglePaneEmbedOrFloating
            | Action::NewTab { .. }
            | Action::GoToNextTab
            | Action::GoToPreviousTab
            | Action::CloseTab
            | Action::GoToTab { .. }
            | Action::MoveTab { .. }
            | Action::GoToTabName { .. }
            | Action::ToggleTab
            | Action::MoveFocusOrTab { .. } => {
                self.command_is_executing.blocking_input_thread();
                self.os_input.send_to_server(ClientToServerMsg::Action {
                    action,
                    terminal_id: None,
                    client_id,
                    is_cli_client: false,
                });
                if self.send_client_instructions.is_shutting_down()
                    || self
                        .os_input
                        .remote_recovery()
                        .is_some_and(|control| !control.stamp().1)
                {
                    self.command_is_executing.unblock_input_thread();
                }
                self.command_is_executing
                    .wait_until_input_thread_is_unblocked();
            },
            Action::ToggleMouseMode => {
                self.switch_mouse_mode(!self.mouse_mode_active).non_fatal();
            },
            _ => self.os_input.send_to_server(ClientToServerMsg::Action {
                action,
                terminal_id: None,
                client_id,
                is_cli_client: false,
            }),
        }

        should_break
    }

    /// Routine to be called when the input handler exits (at the moment this is the
    /// same as quitting Yinz).
    fn exit(&mut self, reason: ExitReason) {
        self.send_client_instructions
            .send(ClientInstruction::Exit(reason))
            .to_anyhow()
            .context("failed to tell the client loop to exit")
            .non_fatal();
    }
}

/// Entry point to the module. Instantiates an [`InputHandler`] and starts
/// its [`InputHandler::handle_input()`] loop.
pub(crate) fn input_loop(
    os_input: Box<dyn ClientOsApi>,
    options: Options,
    command_is_executing: CommandIsExecuting,
    send_client_instructions: SenderWithContext<ClientInstruction>,
    receive_input_instructions: Receiver<(InputInstruction, ErrorContext)>,
    receive_input_control: Receiver<(InputInstruction, ErrorContext)>,
    nested_reannounce: NestedReannounce,
    activity: Option<crate::screensaver::SharedActivity>,
) {
    let mut handler = InputHandler::new(
        os_input,
        command_is_executing,
        options,
        send_client_instructions,
        receive_input_instructions,
        receive_input_control,
        nested_reannounce,
    );
    handler.activity = activity;
    handler.handle_input();
}

#[cfg(test)]
#[path = "unit/input_handler_tests.rs"]
mod tests;
