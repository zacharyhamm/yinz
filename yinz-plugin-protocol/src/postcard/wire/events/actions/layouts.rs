use super::*;

macro_rules! alternatives {
    ($name:ident $(<$lt:lifetime>)? => $domain:path { $($variant:ident($ty:ty)),+ }) => {
        variants!($name $(<$lt>)? { $($variant($ty)),+ });
        impl<'a> Project<'a, $domain> for $name $(<$lt>)? {
            fn project(v: &'a $domain) -> Result<Self> {
                use $domain as D;
                Ok(match v { $(D::$variant(value) => Self::$variant(<$ty>::project(value)?)),+ })
            }
            fn guest(self) -> Result<$domain> {
                use $domain as D;
                Ok(match self { $(Self::$variant(value) => D::$variant(value.guest()?)),+ })
            }
        }
    };
}
alternatives!(Dimension => geometry::PercentOrFixed { Percent(u64), Fixed(u64) });
alternatives!(SplitSize => geometry::SplitSize { Percent(u64), Fixed(u64) });
choices!(SplitDirection => geometry::SplitDirection { Horizontal, Vertical });
view!(Coordinates => geometry::FloatingPaneCoordinates {
    x: Option<Dimension>, y: Option<Dimension>, width: Option<Dimension>, height: Option<Dimension>,
    pinned: Option<bool>, borderless: Option<bool>
});
choices!(OverlayKind => d::OverlayKind { Dismissible, Modal });
view!(Overlay => d::OverlayPlacement {
    kind: OverlayKind, coordinates: Option<Coordinates>, background_opacity: Option<u32>
});
variants!(Placement {
    NoPreference(Option<bool>), Tiled((Option<Side>, Option<bool>)), Floating(Option<Coordinates>),
    InPlace((Option<Pane>, (bool, Option<bool>))), Stacked((Option<Pane>, Option<bool>)), Overlay(Overlay)
});
impl Project<'_, d::NewPanePlacement> for Placement {
    fn project(v: &d::NewPanePlacement) -> Result<Self> {
        use d::NewPanePlacement::*;
        Ok(match v {
            NoPreference { borderless } => Self::NoPreference(*borderless),
            Tiled {
                direction,
                borderless,
            } => Self::Tiled((Option::project(direction)?, *borderless)),
            Floating(c) => Self::Floating(Option::project(c)?),
            InPlace {
                pane_id_to_replace,
                close_replaced_pane,
                borderless,
            } => Self::InPlace((
                Option::project(pane_id_to_replace)?,
                (*close_replaced_pane, *borderless),
            )),
            Stacked {
                pane_id_to_stack_under,
                borderless,
            } => Self::Stacked((Option::project(pane_id_to_stack_under)?, *borderless)),
            Overlay(o) => Self::Overlay(Project::project(o)?),
        })
    }
    fn guest(self) -> Result<d::NewPanePlacement> {
        use d::NewPanePlacement::*;
        Ok(match self {
            Self::NoPreference(borderless) => NoPreference { borderless },
            Self::Tiled((side, borderless)) => Tiled {
                direction: side.guest()?,
                borderless,
            },
            Self::Floating(c) => Floating(c.guest()?),
            Self::InPlace((id, (close_replaced_pane, borderless))) => InPlace {
                pane_id_to_replace: id.guest()?,
                close_replaced_pane,
                borderless,
            },
            Self::Stacked((id, borderless)) => Stacked {
                pane_id_to_stack_under: id.guest()?,
                borderless,
            },
            Self::Overlay(o) => Overlay(o.guest()?),
        })
    }
}

impl<'a> Project<'a, d::PluginTag> for &'a str {
    fn project(tag: &'a d::PluginTag) -> Result<Self> {
        Ok(tag.as_str())
    }
    fn guest(self) -> Result<d::PluginTag> {
        Ok(d::PluginTag::new(self))
    }
}
impl<'a> Project<'a, layout::PluginUserConfiguration> for Strings<'a> {
    fn project(config: &'a layout::PluginUserConfiguration) -> Result<Self> {
        Self::project(config.inner())
    }
    fn guest(self) -> Result<layout::PluginUserConfiguration> {
        let map: BTreeMap<String, String> = self.guest()?;
        // The constructor filters launch keys. Keep the original settings.
        let mut config = layout::PluginUserConfiguration::default();
        for (k, v) in map {
            config.insert(k, v);
        }
        Ok(config)
    }
}
alternatives!(GitRef<'a> => git_plugin::GitRevision { Branch(&'a str), Tag(&'a str), Commit(&'a str) });
view!(Git<'a> => git_plugin::GitPlugin { repo: &'a str, entrypoint: &'a str, revision: Option<GitRef<'a>> });
alternatives!(PluginSource<'a> => layout::RunPluginLocation { File(&'a str), Yinz(&'a str), Git(Git<'a>) });
view!(PluginLaunch<'a> => layout::RunPlugin {
    _allow_exec_host_cmd: bool, location: PluginSource<'a>, configuration: Strings<'a>,
    initial_cwd: Option<&'a str>, relative_path: Option<&'a str>, declared_path: Option<&'a str>
});
view!(Alias<'a> => layout::PluginAlias {
    name: &'a str, configuration: Option<Strings<'a>>, initial_cwd: Option<&'a str>,
    run_plugin: Option<PluginLaunch<'a>>
});
alternatives!(LaunchPlugin<'a> => layout::RunPluginOrAlias { RunPlugin(PluginLaunch<'a>), Alias(Alias<'a>) });
view!(File<'a> => d::FileToOpen { path: &'a str, line_number: Option<u64>, cwd: Option<&'a str> });
alternatives!(Initial<'a> => d::CommandOrPlugin { Command(Shell<'a>), Plugin(LaunchPlugin<'a>), File(File<'a>) });
impl SequenceItem for Initial<'_> {
    const MIN_SIZE: usize = 2;
}

guest_json!(Resume => command::ResumableAgent);
guest_json!(AgentTheme => agent::theme::AgentThemeLaunch);
view!(LayoutCommand<'a> => command::RunCommand {
    resume_agent: Option<Box<Resume<'a>>>, agent_theme: Option<AgentTheme<'a>>, command: &'a str,
    args: Vec<&'a str>, cwd: Option<&'a str>, hold_on_close: bool, hold_on_start: bool,
    originating_plugin: Option<Originator<'a>>, use_terminal_title: bool, target: ActionTarget<'a>,
    remote_default_shell: bool, require_cwd: bool
} private { project_directory });
variants!(Run<'a> {
    Plugin(LaunchPlugin<'a>), Command(LayoutCommand<'a>), EditFile(File<'a>), Cwd(&'a str)
});
impl<'a> Project<'a, layout::Run> for Run<'a> {
    fn project(v: &'a layout::Run) -> Result<Self> {
        use layout::Run::*;
        Ok(match v {
            Plugin(p) => Self::Plugin(LaunchPlugin::project(p)?),
            Command(c) => Self::Command(LayoutCommand::project(c)?),
            EditFile(path, n, cwd) => Self::EditFile(File {
                path: <&str>::project(path)?,
                line_number: Option::project(n)?,
                cwd: Option::project(cwd)?,
            }),
            Cwd(path) => Self::Cwd(<&str>::project(path)?),
        })
    }
    fn guest(self) -> Result<layout::Run> {
        use layout::Run::*;
        Ok(match self {
            Self::Plugin(p) => Plugin(p.guest()?),
            Self::Command(c) => Command(c.guest()?),
            Self::EditFile(f) => EditFile(f.path.guest()?, f.line_number.guest()?, f.cwd.guest()?),
            Self::Cwd(path) => Cwd(path.guest()?),
        })
    }
}
view!(TabDescriptor<'a> => tabs::PaneTabDescriptor {
    metadata: Annotations<'a>, label: &'a str, location: &'a str, configuration: Strings<'a>,
    initial_cwd: Option<&'a str>
});
view!(PaneTabs<'a> => tabs::PaneTabsLayout { tabs: Vec<TabDescriptor<'a>>, active: u64 });
view!(Floating<'a> => layout::FloatingPaneLayout {
    pane_tabs: Option<PaneTabs<'a>>, name: Option<&'a str>, height: Option<Dimension>,
    width: Option<Dimension>, x: Option<Dimension>, y: Option<Dimension>, pinned: Option<bool>,
    borderless: Option<bool>, exclude_from_sync: Option<bool>, run: Option<Run<'a>>, focus: Option<bool>,
    already_running: bool, pane_initial_contents: Option<&'a str>, logical_position: Option<u64>,
    metadata: Annotations<'a>, default_fg: Option<&'a str>, default_bg: Option<&'a str>
});
view!(Tiled<'a> => layout::TiledPaneLayout {
    pane_tabs: Option<PaneTabs<'a>>, children_split_direction: SplitDirection, name: Option<&'a str>,
    children: Vec<TileChild<'a>>, split_size: Option<SplitSize>, run: Option<Run<'a>>,
    borderless: Option<bool>, focus: Option<bool>, external_children_index: Option<u64>,
    children_are_stacked: bool, is_expanded_in_stack: bool, exclude_from_sync: Option<bool>,
    run_instructions_to_ignore: Vec<Option<Run<'a>>>, hide_floating_panes: bool, user_named: bool,
    tab_group: Option<TabGroup<'a>>, group_focused: bool, pane_initial_contents: Option<&'a str>,
    metadata: Annotations<'a>, default_fg: Option<&'a str>, default_bg: Option<&'a str>
});
recursive_child!(TileChild, Tiled, layout::TiledPaneLayout);

variants!(Constraint { MaxPanes(u64), MinPanes(u64), ExactPanes(u64), NoConstraint(()) });
impl Project<'_, layout::LayoutConstraint> for Constraint {
    fn project(v: &layout::LayoutConstraint) -> Result<Self> {
        use layout::LayoutConstraint::*;
        Ok(match v {
            MaxPanes(n) => Self::MaxPanes(u64::project(n)?),
            MinPanes(n) => Self::MinPanes(u64::project(n)?),
            ExactPanes(n) => Self::ExactPanes(u64::project(n)?),
            NoConstraint => Self::NoConstraint(()),
        })
    }
    fn guest(self) -> Result<layout::LayoutConstraint> {
        use layout::LayoutConstraint::*;
        Ok(match self {
            Self::MaxPanes(n) => MaxPanes(n.guest()?),
            Self::MinPanes(n) => MinPanes(n.guest()?),
            Self::ExactPanes(n) => ExactPanes(n.guest()?),
            Self::NoConstraint(()) => NoConstraint,
        })
    }
}
pub type TiledSwap<'a> = (Vec<(Constraint, Tiled<'a>)>, Option<&'a str>);
pub type FloatingSwap<'a> = (Vec<(Constraint, Vec<Floating<'a>>)>, Option<&'a str>);
view!(TabLayout<'a> => layout::TabLayoutInfo {
    tab_index: u64, tab_name: Option<&'a str>, tiled_layout: Tiled<'a>,
    floating_layouts: Vec<Floating<'a>>, swap_tiled_layouts: Option<Vec<TiledSwap<'a>>>,
    swap_floating_layouts: Option<Vec<FloatingSwap<'a>>>
});

variants!(ActionTarget<'a> { Local(()), Ssh(&'a str), Bubblewrap(&'a str) });
impl<'a> Project<'a, yinz_types::command::PaneTarget> for ActionTarget<'a> {
    fn project(v: &'a yinz_types::command::PaneTarget) -> Result<Self> {
        use yinz_types::command::PaneTarget::*;
        Ok(match v {
            Local => Self::Local(()),
            Ssh { host } => Self::Ssh(host),
            Bubblewrap { root } => Self::Bubblewrap(<&str>::project(root)?),
        })
    }
    fn guest(self) -> Result<yinz_types::command::PaneTarget> {
        use yinz_types::command::PaneTarget::*;
        Ok(match self {
            Self::Local(()) => Local,
            Self::Ssh(host) => Ssh { host: host.into() },
            Self::Bubblewrap(root) => Bubblewrap { root: root.into() },
        })
    }
}
