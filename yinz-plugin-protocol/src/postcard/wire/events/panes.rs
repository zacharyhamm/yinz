use super::*;
use yinz_types::command::PaneTarget;

view!(Descriptor<'a> => tabs::PaneTabDescriptor {
    metadata: Annotations<'a>, label: &'a str, location: &'a str, configuration: Strings<'a>,
    initial_cwd: Option<GuestPath<'a>>
});
variants!(LoadState<'a> {
    Unloaded(()), Loading(()), PermissionPending(()), Ready(()), Failed(&'a str)
});
impl<'a> Project<'a, tabs::PaneTabLoadState> for LoadState<'a> {
    fn project(v: &'a tabs::PaneTabLoadState) -> Result<Self> {
        use tabs::PaneTabLoadState::*;
        Ok(match v {
            Unloaded => Self::Unloaded(()),
            Loading => Self::Loading(()),
            PermissionPending => Self::PermissionPending(()),
            Ready => Self::Ready(()),
            Failed(s) => Self::Failed(s),
        })
    }
    fn guest(self) -> Result<tabs::PaneTabLoadState> {
        use tabs::PaneTabLoadState::*;
        Ok(match self {
            Self::Unloaded(()) => Unloaded,
            Self::Loading(()) => Loading,
            Self::PermissionPending(()) => PermissionPending,
            Self::Ready(()) => Ready,
            Self::Failed(s) => Failed(s.into()),
        })
    }
}
view!(PaneTabV1<'a> => tabs::PaneTabInfo {
    descriptor: Descriptor<'a>, plugin_id: Option<u32>, terminal_id: Option<u32>, state: LoadState<'a>
});
impl Project<'_, tabs::PaneTabsId> for u64 {
    fn project(id: &tabs::PaneTabsId) -> Result<Self> {
        Ok(id.0)
    }
    fn guest(self) -> Result<tabs::PaneTabsId> {
        Ok(tabs::PaneTabsId(self))
    }
}
view!(PaneTabsV1<'a> => tabs::PaneTabsInfo {
    overlay_group: bool, id: u64, pane_id: Pane, tabs: Vec<PaneTabV1<'a>>, active: u64,
    bar_focused: Vec<u32>
});

choices!(Axis => multipane::MultipaneDirection { LeftRight, TopBottom });
view!(Split => multipane::MultipaneSplit { direction: Axis, ratio: u16 });
impl Project<'_, multipane::MultipaneId> for u64 {
    fn project(id: &multipane::MultipaneId) -> Result<Self> {
        Ok(id.0)
    }
    fn guest(self) -> Result<multipane::MultipaneId> {
        Ok(multipane::MultipaneId(self))
    }
}
impl Project<'_, [d::PaneId; 2]> for (Pane, Pane) {
    fn project(ids: &[d::PaneId; 2]) -> Result<Self> {
        Ok((Pane::project(&ids[0])?, Pane::project(&ids[1])?))
    }
    fn guest(self) -> Result<[d::PaneId; 2]> {
        Ok([self.0.guest()?, self.1.guest()?])
    }
}
view!(Multipane => multipane::MultipaneInfo {
    id: u64, children: (Pane, Pane), x: u64, y: u64, rows: u64, columns: u64, split: Split
});
variants!(Target<'a> { Local(()), Ssh(&'a str), Bubblewrap(GuestPath<'a>) });
impl<'a> Project<'a, PaneTarget> for Target<'a> {
    fn project(v: &'a PaneTarget) -> Result<Self> {
        Ok(match v {
            PaneTarget::Local => Self::Local(()),
            PaneTarget::Ssh { host } => Self::Ssh(host),
            PaneTarget::Bubblewrap { root } => Self::Bubblewrap(GuestPath::project(root)?),
        })
    }
    fn guest(self) -> Result<PaneTarget> {
        Ok(match self {
            Self::Local(()) => PaneTarget::Local,
            Self::Ssh(host) => PaneTarget::Ssh { host: host.into() },
            Self::Bubblewrap(root) => PaneTarget::Bubblewrap {
                root: root.guest()?,
            },
        })
    }
}
view!(Cell => pos::CellCoordinates { x: u64, y: u64 });
view!(Rect => d::PaneInfoRect { x: u64, y: u64, columns: u64, rows: u64 });
view!(Geometry => d::PaneInfoGeometry { outer: Rect, content: Rect, cursor: Option<Cell> });
view!(Focus => d::PaneInfoFocus {
    is_focused: bool, is_fullscreen: bool, is_floating: bool, is_suppressed: bool,
    is_stack_list_member: bool, is_selectable: bool
});
view!(Process<'a> => d::PaneInfoProcess {
    exited: bool, exit_status: Option<i32>, is_held: bool, restart_error: Option<&'a str>,
    terminal_command: Option<&'a str>, plugin_url: Option<&'a str>, cwd: Option<&'a str>,
    host: Option<&'a str>, target: Target<'a>, agent: Option<Agent<'a>>, agent_settings: Settings<'a>,
    program_status: Programs<'a>, last_agent_session_id: Option<&'a str>, process_serial: Option<u64>,
    last_hook_at_ms: Option<i64>
} private { session_usage });

// Only the top-level PaneUpdate changes between delivery revisions. Both
// keep pane tabs on V1 and the complete session manifest on V2.
view!(PaneV2<'a> => d::PaneInfo {
    id: Pane, title: &'a str, display_title: Option<&'a str>,
    metadata: Annotations<'a>, pane_tabs: Option<PaneTabsV1<'a>>, multipane: Option<Multipane>,
    geometry: Geometry, focus: Focus, process: Process<'a>, index_in_pane_group: Vec<(u32, u64)>,
    default_fg: Option<&'a str>, default_bg: Option<&'a str>
});
record!(PaneV1 {
    id: Pane, name: &'a str,
    metadata: Annotations<'a>, pane_tabs: Option<PaneTabsV1<'a>>, multipane: Option<Multipane>,
    geometry: Geometry, focus: Focus, process: Process<'a>, index_in_pane_group: Vec<(u32, u64)>,
    default_fg: Option<&'a str>, default_bg: Option<&'a str>
});
impl SequenceItem for PaneV1<'_> {
    const MIN_SIZE: usize = 11;
}
impl<'a> Project<'a, d::PaneInfo> for PaneV1<'a> {
    fn project(v: &'a d::PaneInfo) -> Result<Self> {
        ensure!(
            v.display_title.is_none(),
            "PaneV1 cannot represent display_title"
        );
        let PaneV2 {
            id,
            title,
            display_title: _,
            metadata,
            pane_tabs,
            multipane,
            geometry,
            focus,
            process,
            index_in_pane_group,
            default_fg,
            default_bg,
        } = PaneV2::project(v)?;
        Ok(Self {
            id,
            name: title,
            metadata,
            pane_tabs,
            multipane,
            geometry,
            focus,
            process,
            index_in_pane_group,
            default_fg,
            default_bg,
        })
    }
    fn guest(self) -> Result<d::PaneInfo> {
        let Self {
            id,
            name,
            metadata,
            pane_tabs,
            multipane,
            geometry,
            focus,
            process,
            index_in_pane_group,
            default_fg,
            default_bg,
        } = self;
        PaneV2 {
            id,
            title: name,
            display_title: None,
            metadata,
            pane_tabs,
            multipane,
            geometry,
            focus,
            process,
            index_in_pane_group,
            default_fg,
            default_bg,
        }
        .guest()
    }
}
view!(ManifestV1<'a> => d::PaneManifest { panes: Vec<(u64, Vec<PaneV1<'a>>)> });
view!(ManifestV2<'a> => d::PaneManifest { panes: Vec<(u64, Vec<PaneV2<'a>>)> });

view!(TabGroup<'a> => yinz_types::tab_bar::TabGroupInfo { id: u32, name: &'a str });
view!(TabTitle<'a> => yinz_types::tab_bar::TabTitle {
    before: &'a str, names: Vec<&'a str>, after: &'a str, after_short: &'a str
});
impl Project<'_, yinz_types::multiplayer::ColorSlot> for u32 {
    fn project(v: &yinz_types::multiplayer::ColorSlot) -> Result<Self> {
        Ok(v.get().into())
    }
    fn guest(self) -> Result<yinz_types::multiplayer::ColorSlot> {
        yinz_types::multiplayer::ColorSlot::new(self.guest()?).context("invalid color slot")
    }
}
view!(TabV1<'a> => d::TabInfo {
    group: Option<TabGroup<'a>>, position: u64, name: &'a str, title: Option<TabTitle<'a>>,
    active: bool,
    focus_history_rank: Option<u64>,
    panes_to_hide: u64, is_fullscreen_active: bool, is_sync_panes_active: bool,
    are_floating_panes_visible: bool,
    other_focused_clients: Vec<u32>, other_focused_client_slots: Vec<Option<u32>>,
    active_swap_layout_name: Option<&'a str>, is_swap_layout_dirty: bool,
    viewport_rows: u64, viewport_columns: u64, display_area_rows: u64, display_area_columns: u64,
    selectable_tiled_panes_count: u64, selectable_floating_panes_count: u64, tab_id: u64,
    incarnation: Option<&'a str>, has_bell_notification: bool, is_flashing_bell: bool
});

view!(LayoutPaneV1<'a> => d::PaneMetadata {
    name: Option<&'a str>, is_plugin: bool, is_builtin_plugin: bool
});
view!(LayoutTabV1<'a> => d::TabMetadata { panes: Vec<LayoutPaneV1<'a>>, name: Option<&'a str> });
view!(LayoutDetails<'a> => d::LayoutMetadata {
    tabs: Vec<LayoutTabV1<'a>>, creation_time: &'a str, update_time: &'a str
});
variants!(Layout<'a> { BuiltIn(&'a str), File((&'a str, LayoutDetails<'a>)), Stringified(&'a str) });
impl SequenceItem for Layout<'_> {
    const MIN_SIZE: usize = 2;
}
impl<'a> Project<'a, d::LayoutInfo> for Layout<'a> {
    fn project(v: &'a d::LayoutInfo) -> Result<Self> {
        Ok(match v {
            d::LayoutInfo::BuiltIn(s) => Self::BuiltIn(s),
            d::LayoutInfo::File(s, m) => Self::File((s, LayoutDetails::project(m)?)),
            d::LayoutInfo::Stringified(s) => Self::Stringified(s),
        })
    }
    fn guest(self) -> Result<d::LayoutInfo> {
        Ok(match self {
            Self::BuiltIn(s) => d::LayoutInfo::BuiltIn(s.into()),
            Self::File((s, m)) => d::LayoutInfo::File(s.into(), m.guest()?),
            Self::Stringified(s) => d::LayoutInfo::Stringified(s.into()),
        })
    }
}
view!(Diagnostic<'a> => d::LayoutDiagnostic {
    error_message: &'a str, offset: Option<u64>, len: Option<u64>, help_message: Option<&'a str>
});
record!(KdlError { kdl_error: Box<Diagnostic<'a>>, file_name: &'a str, source_code: &'a str });
variants!(LayoutError<'a> { Kdl(KdlError<'a>), Syntax(()) });
impl<'a> Project<'a, d::LayoutParsingError> for LayoutError<'a> {
    fn project(v: &'a d::LayoutParsingError) -> Result<Self> {
        Ok(match v {
            d::LayoutParsingError::SyntaxError => Self::Syntax(()),
            d::LayoutParsingError::KdlError {
                kdl_error,
                file_name,
                source_code,
            } => Self::Kdl(KdlError {
                kdl_error: Box::project(kdl_error)?,
                file_name,
                source_code,
            }),
        })
    }
    fn guest(self) -> Result<d::LayoutParsingError> {
        Ok(match self {
            Self::Syntax(()) => d::LayoutParsingError::SyntaxError,
            Self::Kdl(e) => d::LayoutParsingError::KdlError {
                kdl_error: e.kdl_error.guest()?,
                file_name: e.file_name.into(),
                source_code: e.source_code.into(),
            },
        })
    }
}
view!(BrokenLayout<'a> => d::LayoutWithError { layout_name: &'a str, error: LayoutError<'a> });
view!(PluginInfo<'a> => d::PluginInfo { location: &'a str, configuration: Strings<'a> });
view!(SessionV1<'a> => d::SessionInfo {
    name: &'a str, tabs: Vec<TabV1<'a>>, panes: ManifestV2<'a>, connected_clients: u64,
    is_current_session: bool,
    available_layouts: Vec<Layout<'a>>, plugins: Vec<(u32, PluginInfo<'a>)>,
    tab_history: Vec<(u32, Vec<u64>)>, pane_history: Vec<(u32, Vec<Pane>)>, creation_time: (u64, u32)
} private { web_peer_instance, agent_finished_at_us, host_id });
