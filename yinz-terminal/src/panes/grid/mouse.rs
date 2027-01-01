//! Terminal mouse encoding and button reports.

use super::{Grid, MouseMode, MouseTracking};
use yinz_types::mouse::MouseEvent;
use yinz_types::mouse::MouseEventType;
use yinz_types::pointer::PointerOffset;
use yinz_types::position::Position;

fn utf8_mouse_coordinates(column: usize, line: isize) -> Vec<u8> {
    let mut coordinates = vec![];
    let mouse_pos_encode = |pos: usize| -> Vec<u8> {
        let pos = 32 + pos;
        let first = 0xC0 + pos / 64;
        let second = 0x80 + (pos & 63);
        vec![first as u8, second as u8]
    };

    if column > 95 {
        coordinates.append(&mut mouse_pos_encode(column));
    } else {
        coordinates.push(32 + column as u8);
    }
    if line > 95 {
        coordinates.append(&mut mouse_pos_encode(line as usize));
    } else {
        coordinates.push(32 + line as u8);
    }
    coordinates
}

impl Grid {
    fn mouse_buttons_value_x10(&self, event: &MouseEvent) -> u8 {
        let mut value = 35; // Default to no buttons down.
        if event.event_type == MouseEventType::Release {
            return value;
        }
        if event.left {
            value = 32;
        } else if event.middle {
            value = 33;
        } else if event.right {
            value = 34;
        } else if event.wheel_up {
            value = 96;
        } else if event.wheel_down {
            value = 97;
        }
        if event.event_type == MouseEventType::Motion {
            value += 32;
        }
        if event.shift {
            value |= 0x04;
        }
        if event.alt {
            value |= 0x08;
        }
        if event.ctrl {
            value |= 0x10;
        }
        value
    }
    fn mouse_buttons_value_sgr(&self, event: &MouseEvent) -> u8 {
        let mut value = 3; // Default to no buttons down.
        if event.left {
            value = 0;
        } else if event.middle {
            value = 1;
        } else if event.right {
            value = 2;
        } else if event.wheel_up {
            value = 64;
        } else if event.wheel_down {
            value = 65;
        }
        if event.event_type == MouseEventType::Motion {
            value += 32;
        }
        if event.shift {
            value |= 0x04;
        }
        if event.alt {
            value |= 0x08;
        }
        if event.ctrl {
            value |= 0x10;
        }
        value
    }
    /// The pointer's pixels from the top-left corner of the grid, as in xterm: they count from 1,
    /// while kitty's count from 0. An offset in a cell of another size is scaled to this grid's.
    ///
    /// Without an offset the pointer is in the middle of its cell. While no cell size is known a
    /// cell counts as one pixel, so the report is the one of mode 1006. Positions beside the grid
    /// go to its nearest pixel.
    fn mouse_pixels(&self, position: &Position, offset: Option<PointerOffset>) -> (usize, usize) {
        let cell = (*self.character_cell_size.borrow())
            .filter(|cell| cell.width != 0 && cell.height != 0)
            .map_or((1, 1), |cell| (cell.width, cell.height));
        let axis = |index: usize, cells: usize, cell: usize, offset: Option<(u16, u16)>| {
            let inside = offset.map_or(cell / 2, |(at, of)| {
                usize::from(at) * cell / usize::from(of)
            });
            (index * cell + inside).min((cells * cell).saturating_sub(1)) + 1
        };
        let x = axis(
            position.column(),
            self.width,
            cell.0,
            offset.map(|offset| (offset.dx, offset.cell_width)),
        );
        let y = usize::try_from(position.line()).map_or(1, |line| {
            axis(
                line,
                self.height,
                cell.1,
                offset.map(|offset| (offset.dy, offset.cell_height)),
            )
        });
        (x, y)
    }
    /// The report of `event`. `offset` is the pointer's place in its cell, which only mode 1016
    /// reports.
    pub fn mouse_event_signal(
        &self,
        event: &MouseEvent,
        offset: Option<PointerOffset>,
    ) -> Option<String> {
        let emit = match (&self.mouse_tracking, event.event_type) {
            (MouseTracking::Off, _) => false,
            (MouseTracking::AnyEventTracking, _) => true,
            (_, MouseEventType::Press | MouseEventType::Release) => true,
            (MouseTracking::ButtonEventTracking, MouseEventType::Motion) => {
                event.left | event.right | event.middle | event.wheel_up | event.wheel_down
            },
            (_, _) => false,
        };

        match (emit, &self.mouse_mode) {
            (true, MouseMode::NoEncoding | MouseMode::Utf8) => {
                let mut msg: Vec<u8> = vec![27, b'[', b'M', self.mouse_buttons_value_x10(event)];
                msg.append(&mut utf8_mouse_coordinates(
                    event.position.column() + 1,
                    event.position.line() + 1,
                ));
                Some(String::from_utf8_lossy(&msg).into())
            },
            (true, mode @ (MouseMode::Sgr | MouseMode::SgrPixels)) => {
                let (x, y) = if matches!(mode, MouseMode::SgrPixels) {
                    let (x, y) = self.mouse_pixels(&event.position, offset);
                    (x, y as isize)
                } else {
                    (event.position.column() + 1, event.position.line() + 1)
                };
                Some(format!(
                    "\u{1b}[<{};{x};{y}{}",
                    self.mouse_buttons_value_sgr(event),
                    match event.event_type {
                        MouseEventType::Press | MouseEventType::Motion => 'M',
                        _ => 'm',
                    }
                ))
            },
            (_, _) => None,
        }
    }
    /// A web terminal's validated reports as this grid's program expects them. The browser always
    /// reports cells, because its pixels are those of its own font. In mode 1016 each becomes the
    /// pixel in the middle of its cell.
    pub fn web_mouse_reports(&self, reports: Vec<u8>) -> Vec<u8> {
        if !matches!(self.mouse_mode, MouseMode::SgrPixels) {
            return reports;
        }
        yinz_types::web::map_sgr_mouse_positions(&reports, |column, line| {
            let mut position = Position::default();
            position.change_column(column.saturating_sub(1) as usize);
            position.change_line(line.saturating_sub(1) as isize);
            self.mouse_pixels(&position, None)
        })
    }
    pub fn mouse_left_click_signal(&self, position: &Position, is_held: bool) -> Option<String> {
        let event = if is_held {
            MouseEvent::new_left_motion_event(*position)
        } else {
            MouseEvent::new_left_press_event(*position)
        };
        self.mouse_event_signal(&event, None)
    }
    pub fn mouse_left_click_release_signal(&self, position: &Position) -> Option<String> {
        self.mouse_event_signal(&MouseEvent::new_left_release_event(*position), None)
    }
    pub fn mouse_right_click_signal(&self, position: &Position, is_held: bool) -> Option<String> {
        let event = if is_held {
            MouseEvent::new_right_motion_event(*position)
        } else {
            MouseEvent::new_right_press_event(*position)
        };
        self.mouse_event_signal(&event, None)
    }
    pub fn mouse_right_click_release_signal(&self, position: &Position) -> Option<String> {
        self.mouse_event_signal(&MouseEvent::new_right_release_event(*position), None)
    }
    pub fn mouse_middle_click_signal(&self, position: &Position, is_held: bool) -> Option<String> {
        let event = if is_held {
            MouseEvent::new_middle_motion_event(*position)
        } else {
            MouseEvent::new_middle_press_event(*position)
        };
        self.mouse_event_signal(&event, None)
    }
    pub fn mouse_middle_click_release_signal(&self, position: &Position) -> Option<String> {
        self.mouse_event_signal(&MouseEvent::new_middle_release_event(*position), None)
    }
    pub fn mouse_scroll_up_signal(&self, position: &Position) -> Option<String> {
        self.mouse_event_signal(&MouseEvent::new_scroll_up_event(*position), None)
    }
    pub fn mouse_scroll_down_signal(&self, position: &Position) -> Option<String> {
        self.mouse_event_signal(&MouseEvent::new_scroll_down_event(*position), None)
    }
}
