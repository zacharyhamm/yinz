//! Typed text drawn in a remote window before the server answers, see
//! [`crate::input::prediction`]. Tab previews also request input counts. Only windows with
//! `predictive_echo` enabled start a predictor.
use super::*;
use crate::emulation::pane_surface::PaneSurface;
use crate::input::composer::PaneRow;
use crate::input::prediction::{Prediction, Predictor};
use crate::render::scene::HeldOut;

/// The predictions of one connection.
pub(super) struct ConnectionPrediction {
    /// Ignored for any other connection, so a new one starts empty.
    connection: u64,
    predictor: Predictor,
    /// The pane surface that had the cursor in the last frame, or `None` for the window's grid.
    surface: Option<u64>,
}

/// A prediction and the pane surface it belongs to, or `None` for the window's grid.
pub(super) type Predicted = (Option<u64>, Prediction);

/// A message the predictor needs, and when its write began.
pub(super) type Written = (ClientToServerMsg, Instant);

impl App {
    /// At a connection's first frame: predict on it if the setting is on and the server agreed to
    /// report handled input. It is never started later, when some input would be missing from the
    /// count.
    pub(super) fn start_prediction(&mut self) -> Result<()> {
        let agreed = self
            .state
            .negotiated(yinz_types::render_negotiation::INPUT_ACKS);
        let started =
            (agreed && self.settings.predictive_echo_enabled()).then(|| ConnectionPrediction {
                connection: self.connection_id,
                predictor: Predictor::default(),
                surface: None,
            });
        let active = started.is_some();
        *self.prediction.borrow_mut() = started;
        // The session takes it as off until it hears otherwise.
        if active {
            self.report_prediction(true)?;
        }
        Ok(())
    }

    /// Tell the session whether this window predicts, for the connection's icon in the tab bar.
    fn report_prediction(&self, active: bool) -> Result<()> {
        if !self
            .state
            .negotiated(yinz_types::render_negotiation::ECHO_REPORTS)
        {
            return Ok(());
        }
        self.send(ClientToServerMsg::PredictiveEcho { active })
    }

    /// After a reload: turning the setting off ends predictions at once. Turning it on waits for
    /// the next connection.
    pub(super) fn sync_prediction_setting(&mut self) -> Result<()> {
        if !self.settings.predictive_echo_enabled() && self.prediction.take().is_some() {
            self.pacer.schedule();
            self.report_prediction(false)?;
        }
        Ok(())
    }

    /// Copy `message` for [`Self::input_written`], if predictions need it.
    pub(super) fn input_to_predict(&self, message: &ClientToServerMsg) -> Option<Written> {
        let needed = matches!(
            message,
            ClientToServerMsg::Key { .. }
                | ClientToServerMsg::Text(_)
                | ClientToServerMsg::Paste(_)
                | ClientToServerMsg::PaneMouse(_)
                | ClientToServerMsg::Mouse { .. }
                | ClientToServerMsg::Action { .. }
        ) && self
            .prediction
            .borrow()
            .as_ref()
            .is_some_and(|active| active.connection == self.connection_id);
        needed.then(|| (message.clone(), Instant::now()))
    }

    /// Count a message, once it was written.
    pub(super) fn input_written(&self, written: Option<Written>, navigation: bool) {
        if let Some((message, at)) = written
            && let Some(active) = self.prediction.borrow_mut().as_mut()
        {
            if navigation {
                active.predictor.navigation(message.is_counted_input());
            } else {
                active.predictor.sent(&message, at);
            }
        }
    }

    /// Compare the frame just applied with the typed text.
    pub(super) fn predict_frame(&self, handled: Option<u64>, received_at: Instant) {
        let mut active = self.prediction.borrow_mut();
        let Some(active) = active
            .as_mut()
            .filter(|active| active.connection == self.connection_id)
        else {
            return;
        };
        let surface = self.cursor_surface();
        active.surface = surface.map(PaneSurface::id);
        let (screen, pane_row) = match surface {
            Some(surface) => {
                let state = surface.state();
                // The surface holds nothing but the pane's content. Its number is the one the
                // pane has in the window's grid.
                let pane_row = PaneRow {
                    columns: 0..state.size().cols,
                    row_above: state.cursor_position().0 > 0,
                    pane: Some(surface.token()).filter(|token| *token != 0),
                };
                (state.screen(), pane_row)
            },
            None => (self.state.screen(), self.cursor_pane_row()),
        };
        active
            .predictor
            .frame(screen, &pane_row, handled, received_at);
    }

    /// The active connection's prediction, whether or not the window can draw it now.
    fn with_predictor<T>(&self, with: impl FnOnce(&mut Predictor) -> Option<T>) -> Option<T> {
        let mut active = self.prediction.borrow_mut();
        let active = active
            .as_mut()
            .filter(|active| active.connection == self.connection_id)?;
        with(&mut active.predictor)
    }

    /// When drawn text must be marked as unconfirmed. No frame announces that a link went silent.
    pub(super) fn prediction_overdue_at(&self) -> Option<Instant> {
        self.with_predictor(|predictor| predictor.overdue_at())
    }

    /// Mark drawn text that has had no answer for too long. Returns whether that needs a draw.
    pub(super) fn mark_overdue_prediction(&self, now: Instant) -> bool {
        let due = self.prediction_overdue_at().is_some_and(|at| at <= now);
        if due {
            self.with_predictor(|predictor| {
                predictor.check_overdue(now);
                Some(())
            });
        }
        due
    }

    /// Whether the window has drawn input that the session has not answered. A loss drops it.
    pub(super) fn has_prediction(&self) -> bool {
        self.with_predictor(|predictor| predictor.prediction())
            .is_some()
    }

    /// The content around the cursor that belongs to its pane. Its columns are empty if the cursor
    /// is on no pane's content.
    fn cursor_pane_row(&self) -> PaneRow {
        let (row, column) = self.state.cursor_position();
        let geometry = self.state.geometry();
        let unknown = |columns| PaneRow {
            columns,
            row_above: false,
            pane: None,
        };
        if geometry.panes.is_empty() {
            return unknown(0..self.state.size().cols);
        }
        let topmost = u16::try_from(column)
            .ok()
            .zip(u16::try_from(row).ok())
            .and_then(|(x, y)| geometry.panes.iter().rposition(|pane| pane.contains(x, y)));
        let Some((index, held)) =
            topmost.and_then(|index| Some((index, HeldOut::of(geometry, index)?)))
        else {
            return unknown(0..0);
        };
        if !held.holds(row, column) {
            return unknown(0..0);
        }
        let end = held.content.x + held.content.cols;
        let start = (held.content.x..column)
            .rev()
            .take_while(|column| held.holds(row, *column))
            .last()
            .unwrap_or(column);
        let end = (column..end)
            .find(|column| !held.holds(row, *column))
            .unwrap_or(end);
        // The record has one entry for each pane of the geometry. A popup has the number 0.
        let grids = self.state.pane_grids.as_ref();
        PaneRow {
            columns: start..end,
            row_above: row > 0 && (start..end).all(|column| held.holds(row - 1, column)),
            pane: grids
                .and_then(|grids| grids.panes.get(index))
                .map(|grid| grid.token)
                .filter(|token| *token != 0),
        }
    }

    /// The prediction to draw. There is none while the window refuses input, or unless the cursor
    /// is where the last frame had it.
    fn predicted(&self) -> Option<Predicted> {
        if !self.pane_ready() || self.sender.is_none() || self.lost.borrow().is_some() {
            return None;
        }
        let active = self.prediction.borrow();
        let active = active
            .as_ref()
            .filter(|active| active.connection == self.connection_id)?;
        let surface = self.cursor_surface();
        if surface.map(PaneSurface::id) != active.surface {
            return None;
        }
        let state = surface.map_or(&self.state, PaneSurface::state);
        let prediction = active.predictor.prediction()?;
        (state.cursor_is_visible()
            && state.cursor_position() == (prediction.row, prediction.column))
            .then_some((active.surface, prediction))
    }

    /// The text to draw at the cursor: the input method's, or else what the user typed and the
    /// program has not shown yet.
    pub(super) fn shown_preedit(&self) -> Option<Preedit> {
        self.composition.shown().or_else(|| {
            let (_, prediction) = self.predicted()?;
            Some(Preedit::predicted(&prediction))
        })
    }

    #[cfg(any(test, feature = "attachment-test-support"))]
    pub(super) fn prediction_status(&self) -> (usize, Option<&'static str>) {
        self.with_predictor(|predictor| Some(predictor.typing_status()))
            .unwrap_or((0, Some("inactive")))
    }

    /// The grid's text as the next draw shows it. A pane with its own text size is not in it.
    #[cfg(any(test, feature = "attachment-test-support"))]
    pub(super) fn drawn_rows(&self) -> Vec<String> {
        self.with_next_draw(|draw| draw.text_rows())
    }

    #[cfg(any(test, feature = "attachment-test-support"))]
    pub(super) fn with_next_draw<T>(&self, read: impl FnOnce(RowContext<'_>) -> T) -> T {
        let preedit = self
            .shown_preedit()
            .filter(|_| self.cursor_surface().is_none());
        read(self.drawn_context(&self.state, preedit.as_ref()))
    }

    #[cfg(any(test, feature = "attachment-test-support"))]
    pub(super) fn drawn_context<'a>(
        &'a self,
        state: &'a TerminalState,
        preedit: Option<&'a Preedit>,
    ) -> RowContext<'a> {
        let inputs = SceneInputs {
            state,
            phase: self.blink,
            paints: &self.paints,
            cursor: self.cursor_options(),
            hovered_link: None,
            preedit,
        };
        RowContext::new(inputs, &self.cache)
    }

    /// Repaint the rows of the last drawn prediction and of the current one if they differ. Input,
    /// frames, reloads, losses and an input method all change it, and only this looks for that.
    pub(super) fn mark_prediction(&mut self) {
        let shown = match self.composition.shown() {
            Some(_) => None,
            None => self.predicted(),
        };
        if shown == self.drawn_prediction {
            return;
        }
        let drawn = std::mem::replace(&mut self.drawn_prediction, shown);
        for (surface, prediction) in [&drawn, &self.drawn_prediction].into_iter().flatten() {
            match surface {
                Some(id) => self.scaled.mark_row(*id, prediction.row),
                None => self.retained.mark_row(prediction.row),
            }
        }
    }
}
