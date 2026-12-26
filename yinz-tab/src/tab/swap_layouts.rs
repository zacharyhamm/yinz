use crate::panes::FloatingPanes;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use yinz_types::pane_size::{PaneGeom, Size};
use {
    yinz_types::input::layout::FloatingPaneLayout, yinz_types::input::layout::LayoutConstraint,
    yinz_types::input::layout::SwapFloatingLayout, yinz_types::input::layout::SwapTiledLayout,
    yinz_types::input::layout::TiledPaneLayout,
};

pub(super) use yinz_types::session_migration::TiledLayoutSelection;

#[derive(Clone, Debug, Default)]
pub struct SwapLayouts {
    swap_tiled_layouts: Vec<SwapTiledLayout>,
    swap_floating_layouts: Vec<SwapFloatingLayout>,
    current_floating_layout_position: usize,
    current_tiled_layout_position: usize,
    applied_tiled_layout: Option<TiledLayoutSelection>,
    is_floating_damaged: bool,
    is_tiled_damaged: bool,
    display_area: Rc<Cell<Size>>, // includes all panes (including eg. the status bar and tab bar in the default layout)
}

impl SwapLayouts {
    pub(super) fn migration_state(&self) -> yinz_types::session_migration::SwapState {
        yinz_types::session_migration::SwapState {
            tiled: self
                .swap_tiled_layouts
                .iter()
                .map(|(layouts, name)| {
                    (
                        layouts
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                        name.clone(),
                    )
                })
                .collect(),
            floating: self
                .swap_floating_layouts
                .iter()
                .map(|(layouts, name)| {
                    (
                        layouts
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                        name.clone(),
                    )
                })
                .collect(),
            current_tiled: self.current_tiled_layout_position,
            applied_tiled: self.applied_tiled_layout,
            current_floating: self.current_floating_layout_position,
            tiled_damaged: self.is_tiled_damaged,
            floating_damaged: self.is_floating_damaged,
        }
    }
    pub(super) fn restore_migration(&mut self, state: yinz_types::session_migration::SwapState) {
        self.swap_tiled_layouts = state
            .tiled
            .into_iter()
            .map(|(layouts, name)| (layouts.into_iter().collect(), name))
            .collect();
        self.swap_floating_layouts = state
            .floating
            .into_iter()
            .map(|(layouts, name)| (layouts.into_iter().collect(), name))
            .collect();
        self.applied_tiled_layout = state.applied_tiled;
        self.current_tiled_layout_position = state.current_tiled;
        self.current_floating_layout_position = state.current_floating;
        self.is_tiled_damaged = state.tiled_damaged;
        self.is_floating_damaged = state.floating_damaged;
    }
    pub fn new(
        swap_layouts: (Vec<SwapTiledLayout>, Vec<SwapFloatingLayout>),
        display_area: Rc<Cell<Size>>,
    ) -> Self {
        let display_area = display_area.clone();
        SwapLayouts {
            swap_tiled_layouts: swap_layouts.0,
            swap_floating_layouts: swap_layouts.1,
            is_floating_damaged: false,
            is_tiled_damaged: false,
            display_area,
            ..Default::default()
        }
    }
    pub fn set_base_layout(&mut self, mut layout: (TiledPaneLayout, Vec<FloatingPaneLayout>)) {
        layout.0.remove_free_area_mark();
        let mut base_swap_tiled_layout = BTreeMap::new();
        let mut base_swap_floating_layout = BTreeMap::new();
        let tiled_panes_count = layout.0.pane_count();
        let floating_panes_count = layout.1.len();
        // we set ExactPanes to the current panes in the layout, because the base layout is not
        // intended to be progressive - i.e. to have additional panes added to it
        // we also don't want it to be applied for less than the expected amount of panes, because
        // then unintended things can happen
        // we still want to keep it around in case we'd like to swap layouts without adding panes
        base_swap_tiled_layout.insert(LayoutConstraint::ExactPanes(tiled_panes_count), layout.0);
        base_swap_floating_layout
            .insert(LayoutConstraint::ExactPanes(floating_panes_count), layout.1);
        self.swap_tiled_layouts
            .insert(0, (base_swap_tiled_layout, Some("BASE".into())));
        self.swap_floating_layouts
            .insert(0, (base_swap_floating_layout, Some("BASE".into())));
        self.record_base_tiled_layout(tiled_panes_count);
        self.current_floating_layout_position = 0;
    }
    /// The tiled layout the tab was created with, as [`Self::set_base_layout`] recorded it.
    pub fn base_tiled_layout(&self) -> Option<TiledPaneLayout> {
        self.swap_tiled_layouts
            .first()
            .filter(|(_, name)| name.as_deref() == Some("BASE"))
            .and_then(|(layouts, _)| layouts.values().next().cloned())
    }
    /// Makes the base layout current and clean, after it was applied outside of
    /// the swap-layout search.
    pub fn select_base_tiled_layout(&mut self, pane_count: usize) {
        self.record_base_tiled_layout(pane_count);
        self.is_tiled_damaged = false;
    }
    fn record_base_tiled_layout(&mut self, pane_count: usize) {
        self.current_tiled_layout_position = 0;
        self.applied_tiled_layout = Some(TiledLayoutSelection {
            position: 0,
            variant: 0,
            pane_count,
        });
    }
    pub fn set_swap_tiled_layouts(&mut self, new_swap_tiled_layouts: Vec<SwapTiledLayout>) {
        self.applied_tiled_layout = None;
        self.swap_tiled_layouts = new_swap_tiled_layouts;
        self.current_tiled_layout_position = 0;
    }
    pub fn set_swap_floating_layouts(
        &mut self,
        new_swap_floating_layouts: Vec<SwapFloatingLayout>,
    ) {
        self.swap_floating_layouts = new_swap_floating_layouts;
        self.current_floating_layout_position = 0;
    }
    pub fn set_is_floating_damaged(&mut self) {
        self.is_floating_damaged = true;
    }
    pub fn set_is_tiled_damaged(&mut self) {
        self.is_tiled_damaged = true;
    }
    pub fn reset_floating_damage(&mut self) {
        self.is_floating_damaged = false;
    }
    pub fn reset_tiled_damage(&mut self) {
        self.is_tiled_damaged = false;
    }
    pub fn is_floating_damaged(&self) -> bool {
        self.is_floating_damaged
    }
    pub fn is_tiled_damaged(&self) -> bool {
        self.is_tiled_damaged
    }
    pub fn tiled_layout_info(&self) -> (Option<String>, bool) {
        // (swap_layout_name, is_swap_layout_dirty)
        match self
            .swap_tiled_layouts
            .get(self.current_tiled_layout_position)
        {
            Some(current_tiled_layout) => (
                current_tiled_layout.1.clone().or_else(|| {
                    Some(format!(
                        "Layout #{}",
                        self.current_tiled_layout_position + 1
                    ))
                }),
                self.is_tiled_damaged,
            ),
            None => (None, self.is_tiled_damaged),
        }
    }
    pub fn floating_layout_info(&self) -> (Option<String>, bool) {
        // (swap_layout_name, is_swap_layout_dirty)
        match self
            .swap_floating_layouts
            .get(self.current_floating_layout_position)
        {
            Some(current_floating_layout) => (
                current_floating_layout.1.clone().or_else(|| {
                    Some(format!(
                        "Layout #{}",
                        self.current_floating_layout_position + 1
                    ))
                }),
                self.is_floating_damaged,
            ),
            None => (None, self.is_floating_damaged),
        }
    }
    pub fn swap_floating_panes(
        &mut self,
        floating_panes: &FloatingPanes,
        search_backwards: bool,
    ) -> Option<Vec<FloatingPaneLayout>> {
        if self.swap_floating_layouts.is_empty() {
            return None;
        }
        let initial_position = self.current_floating_layout_position;

        macro_rules! progress_layout {
            () => {{
                if search_backwards {
                    if self.current_floating_layout_position == 0 {
                        self.current_floating_layout_position =
                            self.swap_floating_layouts.len().saturating_sub(1);
                    } else {
                        self.current_floating_layout_position -= 1;
                    }
                } else {
                    self.current_floating_layout_position += 1;
                }
            }};
        }

        if !self.is_floating_damaged
            && self
                .swap_floating_layouts
                .get(self.current_floating_layout_position)
                .is_some()
        {
            progress_layout!();
        }
        self.is_floating_damaged = false;
        loop {
            match self
                .swap_floating_layouts
                .get(self.current_floating_layout_position)
            {
                Some(swap_layout) => {
                    for (constraint, layout) in swap_layout.0.iter() {
                        if self.state_fits_floating_panes_constraint(constraint, floating_panes) {
                            return Some(layout.clone());
                        };
                    }
                    progress_layout!();
                },
                None => {
                    self.current_floating_layout_position = 0;
                },
            };
            if self.current_floating_layout_position == initial_position {
                break;
            }
        }
        None
    }
    fn tiled_pane_count_fits_constraint(constraint: &LayoutConstraint, pane_count: usize) -> bool {
        match constraint {
            LayoutConstraint::MaxPanes(max_panes) => pane_count <= *max_panes,
            LayoutConstraint::MinPanes(min_panes) => pane_count >= *min_panes,
            LayoutConstraint::ExactPanes(exact) => pane_count == *exact,
            LayoutConstraint::NoConstraint => true,
        }
    }
    fn state_fits_floating_panes_constraint(
        &self,
        constraint: &LayoutConstraint,
        floating_panes: &FloatingPanes,
    ) -> bool {
        match constraint {
            LayoutConstraint::MaxPanes(max_panes) => {
                floating_panes.visible_panes_count() <= *max_panes
            },
            LayoutConstraint::MinPanes(min_panes) => {
                floating_panes.visible_panes_count() >= *min_panes
            },
            LayoutConstraint::ExactPanes(pane_count) => {
                floating_panes.visible_panes_count() == *pane_count
            },
            LayoutConstraint::NoConstraint => true,
        }
    }
    /// Search without changing the selection. An addition or close tries the current layout
    /// first, while explicit cycling checks it last.
    pub(super) fn find_tiled_layout<T>(
        &self,
        pane_count: usize,
        search_backwards: bool,
        current_first: bool,
        mut prepare: impl FnMut(&TiledPaneLayout) -> Option<T>,
    ) -> Option<(TiledLayoutSelection, T)> {
        let count = self.swap_tiled_layouts.len();
        let first_step = usize::from(!current_first);
        for step in first_step..count + first_step {
            let offset = if search_backwards { count - step } else { step };
            let position = (self.current_tiled_layout_position + offset) % count;
            for (variant, (constraint, layout)) in
                self.swap_tiled_layouts[position].0.iter().enumerate()
            {
                if Self::tiled_pane_count_fits_constraint(constraint, pane_count)
                    && self.tiled_layout_fits_display(layout, pane_count)
                    && let Some(prepared) = prepare(layout)
                {
                    return Some((
                        TiledLayoutSelection {
                            position,
                            variant,
                            pane_count,
                        },
                        prepared,
                    ));
                }
            }
        }
        None
    }

    pub(super) fn is_current_clean_tiled_layout(&self, selection: TiledLayoutSelection) -> bool {
        self.applied_tiled_layout == Some(selection) && !self.is_tiled_damaged
    }

    pub(super) fn select_tiled_layout(&mut self, selection: TiledLayoutSelection) {
        self.applied_tiled_layout = Some(selection);
        self.current_tiled_layout_position = selection.position;
        self.is_tiled_damaged = false;
    }
    fn tiled_layout_fits_display(&self, layout: &TiledPaneLayout, pane_count: usize) -> bool {
        let focus_layout_if_not_focused = true;
        let display_area = PaneGeom::from(&self.display_area.get());
        layout
            .position_panes_in_space(
                &display_area,
                Some(pane_count),
                false,
                focus_layout_if_not_focused,
            )
            .is_ok()
    }
}
