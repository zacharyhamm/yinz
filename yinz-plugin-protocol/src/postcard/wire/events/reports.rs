use super::*;

choices!(Clipboard => d::CopyDestination { Command, Primary, System });
choices!(Theme => d::HostTerminalThemeMode { Dark, Light });
choices!(PermissionStatus => d::PermissionStatus { Granted, Denied });
choices!(Style => d::StatusStyle { Plain, Emphasis, Warning });
view!(Segment<'a> => d::StatusSegmentView { text: &'a str, style: Style, handle: Option<&'a str> });
view!(Pixels => yinz_types::pane_size::SizeInPixels { height: u64, width: u64 });
view!(FileInfo => d::FileMetadata { is_dir: bool, is_file: bool, is_symlink: bool, len: u64 });
type Files<'a> = Vec<(GuestPath<'a>, Option<FileInfo>)>;
view!(Client<'a> => d::ClientInfo {
    client_id: u32, pane_id: Pane, running_command: &'a str, is_current_client: bool,
    timezone: Option<&'a str>
});
view!(Location => pos::Position { line: i64, column: u64 });
view!(SelectionRange => d::SelectedText { start: Location, end: Location });
view!(Contents<'a> => d::PaneContents {
    lines_above_viewport: Vec<&'a str>, lines_below_viewport: Vec<&'a str>, viewport: Vec<&'a str>,
    selected_text: Option<SelectionRange>, cursor: Option<Cell>, last_output_ms_ago: Option<u64>,
    is_scrolled: bool
});
view!(Hint<'a> => d::StyledText { text: &'a str, indices: Vec<Vec<u64>> });
choices!(Modifier => keys::KeyModifier { Ctrl, Alt, Shift, Super });
impl SequenceItem for Modifier {
    const MIN_SIZE: usize = 1;
}

macro_rules! keys {
    ($($key:ident),+) => {
        variants!(Bare { $($key(()),)+ F(u32), Char(u32) });
        impl Project<'_, keys::BareKey> for Bare {
            fn project(v: &keys::BareKey) -> Result<Self> {
                use keys::BareKey::*;
                Ok(match v {
                    $($key => Self::$key(()),)+
                    F(n) => Self::F((*n).into()),
                    Char(c) => Self::Char((*c).into()),
                })
            }
            fn guest(self) -> Result<keys::BareKey> {
                use keys::BareKey::*;
                Ok(match self {
                    $(Self::$key(()) => $key,)+
                    Self::F(n) => F(n.guest()?),
                    Self::Char(c) => Char(char::from_u32(c).context("invalid key")?),
                })
            }
        }
    };
}
keys!(
    PageDown,
    PageUp,
    Left,
    Down,
    Up,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    Insert,
    Tab,
    Esc,
    Enter,
    CapsLock,
    ScrollLock,
    NumLock,
    PrintScreen,
    Pause,
    Menu
);
view!(Key => keys::KeyWithModifier { bare_key: Bare, key_modifiers: Vec<Modifier> });
macro_rules! mouse {
    ($($scroll:ident),+; $($click:ident),+) => {
        variants!(Mouse { $($scroll(u64),)+ $($click((i64, u64))),+ });
        impl Project<'_, d::Mouse> for Mouse {
            fn project(v: &d::Mouse) -> Result<Self> {
                use d::Mouse::*;
                Ok(match v {
                    $($scroll(n) => Self::$scroll(u64::project(n)?),)+
                    $($click(y, x) => Self::$click((i64::project(y)?,u64::project(x)?))),+
                })
            }
            fn guest(self) -> Result<d::Mouse> {
                use d::Mouse::*;
                Ok(match self {
                    $(Self::$scroll(n)=>$scroll(n.guest()?),)+
                    $(Self::$click((y, x))=>$click(y.guest()?,x.guest()?)),+
                })
            }
        }
    };
}
mouse!(ScrollUp, ScrollDown, ScrollLeft, ScrollRight; LeftClick, RightClick, Hold, Release, Hover);

choices!(NoticeSource => notify::NotificationSource { Toast, Osc9, Osc99, Osc777 });
choices!(Destination => notify::NotificationDelivery { Toast, Desktop, Both });
view!(Notice<'a> => notify::NotificationData {
    id: u64, received_at_unix_ms: u64, source: NoticeSource, pane_id: Option<Pane>,
    plugin_id: Option<u32>,
    title: &'a str, body: &'a str, delivery: Destination
});
view!(Resolution<'a> => notify::NotificationResolution {
    original: Notice<'a>, title: &'a str, body: &'a str, delivery: Destination, suppressed: bool,
    fallback_reason: Option<&'a str>
});
view!(MenuItem<'a> => d::ContextMenuItem {
    id: Option<u64>, label: &'a str, shortcut: Option<&'a str>, context: Strings<'a>, disabled: bool,
    separator: bool, published: Option<&'a str>
} private { actions });
view!(Link<'a> => d::ContextMenuLink {
    plugin_id: u32, pattern: &'a str, matched: &'a str, context: Strings<'a>
});
view!(Menu<'a> => d::ContextMenuContext {
    pane_ref: Option<&'a str>, request_id: u64, client_id: u32, pane_id: Pane, tab_position: u64,
    click: (u64, u64), click_in_pane: (u64, u64), on_frame: bool, pane_title: &'a str,
    pane_command: Option<&'a str>, pane_exited: bool, pane_exit_status: Option<i32>, pane_is_held: bool,
    pane_is_floating: bool, selected_text: Option<&'a str>, word_under_cursor: Option<&'a str>,
    line_under_cursor: Option<&'a str>, link: Option<Link<'a>>, url: Option<&'a str>,
    items: Vec<MenuItem<'a>>
});
variants!(PickOutcome<'a> { Ok(Option<&'a str>), Err(&'a str) });
impl<'a> Project<'a, Result<Option<String>, String>> for PickOutcome<'a> {
    fn project(v: &'a Result<Option<String>, String>) -> Result<Self> {
        Ok(match v {
            Ok(s) => Self::Ok(s.as_deref()),
            Err(e) => Self::Err(e),
        })
    }
    fn guest(self) -> Result<Result<Option<String>, String>> {
        Ok(match self {
            Self::Ok(s) => Ok(s.guest()?),
            Self::Err(e) => Err(e.into()),
        })
    }
}
view!(Pick<'a> => yinz_types::pick::PickResult { request_id: &'a str, result: PickOutcome<'a> });

view!(AgentEvent<'a> => agent::AgentEvent {
    pane_id: u32, kind: &'a str, hook: &'a str, session_id: Option<&'a str>, state: Option<AgentState>,
    detail: Option<&'a str>, prompt: Option<&'a str>, last_message: Option<&'a str>,
    tool_name: Option<&'a str>,
    cwd: Option<&'a str>, raw: &'a str
});
choices!(Point => yinz_types::input::hooks::HookPoint {
    AgentExit, AgentStart, AgentWaiting, AgentIdle, PaneExit, SessionStart, ContextMenu, Notification
});
record!(AgentHook {
    pane_id: u32, agent: Agent<'a>, previous_state: Option<AgentState>, command: Option<&'a str>
});
record!(Exit {
    pane_id: u32, exit_code: Option<i32>, cwd: Option<GuestPath<'a>>, command: Option<&'a str>,
    held: bool
});
record!(Start { session_name: &'a str, client_id: u32 });
variants!(Payload<'a> {
    Agent(AgentHook<'a>), PaneExit(Exit<'a>), SessionStart(Start<'a>), AgentExit(Strings<'a>)
});
impl<'a> Project<'a, d::HookPayload> for Payload<'a> {
    fn project(v: &'a d::HookPayload) -> Result<Self> {
        Ok(match v {
            d::HookPayload::Agent {
                pane_id,
                agent,
                previous_state,
                command,
            } => Self::Agent(AgentHook {
                pane_id: pane_id.get(),
                agent: Agent::project(agent)?,
                previous_state: Option::project(previous_state)?,
                command: command.as_deref(),
            }),
            d::HookPayload::PaneExit {
                pane_id,
                exit_code,
                cwd,
                command,
                held,
            } => Self::PaneExit(Exit {
                pane_id: pane_id.get(),
                exit_code: *exit_code,
                cwd: Option::project(cwd)?,
                command: command.as_deref(),
                held: *held,
            }),
            d::HookPayload::SessionStart {
                session_name,
                client_id,
            } => Self::SessionStart(Start {
                session_name: session_name.as_str(),
                client_id: client_id.get(),
            }),
            d::HookPayload::AgentExit(map) => Self::AgentExit(Strings::project(map)?),
        })
    }
    fn guest(self) -> Result<d::HookPayload> {
        Ok(match self {
            Self::Agent(a) => d::HookPayload::Agent {
                pane_id: a.pane_id.guest()?,
                agent: a.agent.guest()?,
                previous_state: a.previous_state.guest()?,
                command: a.command.guest()?,
            },
            Self::PaneExit(e) => d::HookPayload::PaneExit {
                pane_id: e.pane_id.guest()?,
                exit_code: e.exit_code,
                cwd: e.cwd.guest()?,
                command: e.command.guest()?,
                held: e.held,
            },
            Self::SessionStart(s) => d::HookPayload::SessionStart {
                session_name: s.session_name.into(),
                client_id: s.client_id.guest()?,
            },
            Self::AgentExit(map) => d::HookPayload::AgentExit(map.guest()?),
        })
    }
}
view!(ProjectProvider<'a> => yinz_types::project_provider::ProjectProvider {
    id: &'a str, priority: i32, plugin_id: u32, generation: u64
});
record!(Launch {
    args: Vec<&'a str>, model_args: Vec<&'a str>, prompt_args: Vec<&'a str>, resume_args: Vec<&'a str>,
    resume_last_args: Vec<&'a str>, resume_before_args: bool, permissions: Vec<(&'a str, Vec<&'a str>)>,
    permission_descriptions: Strings<'a>, efforts: Vec<(&'a str, Vec<&'a str>)>
});
impl<'a> Project<'a, provider::AgentLaunch> for Launch<'a> {
    /// This record has no environment templates, so it also leaves out the descriptions of
    /// permission modes that only they declare. Its reader rejects undeclared modes.
    fn project(v: &'a provider::AgentLaunch) -> Result<Self> {
        let mut permission_descriptions = Strings::project(&v.permission_descriptions)?;
        permission_descriptions.retain(|(mode, _)| !v.is_environment_permission(mode));
        Ok(Self {
            args: Vec::project(&v.args)?,
            model_args: Vec::project(&v.model_args)?,
            prompt_args: Vec::project(&v.prompt_args)?,
            resume_args: Vec::project(&v.resume_args)?,
            resume_last_args: Vec::project(&v.resume_last_args)?,
            resume_before_args: v.resume_before_args,
            permissions: Vec::project(&v.permissions)?,
            permission_descriptions,
            efforts: Vec::project(&v.efforts)?,
        })
    }
    fn guest(self) -> Result<provider::AgentLaunch> {
        Ok(provider::AgentLaunch {
            args: self.args.guest()?,
            model_args: self.model_args.guest()?,
            prompt_args: self.prompt_args.guest()?,
            resume_args: self.resume_args.guest()?,
            resume_last_args: self.resume_last_args.guest()?,
            resume_before_args: self.resume_before_args,
            permissions: self.permissions.guest()?,
            permission_descriptions: self.permission_descriptions.guest()?,
            efforts: self.efforts.guest()?,
            model_env: Default::default(),
            effort_env: Default::default(),
            permission_env: Default::default(),
        })
    }
}
view!(Restart<'a> => provider::AgentRestart {
    values: Vec<&'a str>, switches: Vec<&'a str>, inline_values: Vec<&'a str>,
    forbidden_commands: Vec<&'a str>,
    remove_values: Vec<&'a str>, remove_switches: Vec<&'a str>, remove_optional_values: Vec<&'a str>,
    keep_positionals: bool, max_positionals: u64
});
view!(Input<'a> => provider::AgentInput {
    clear_key: &'a str, submit_key: &'a str, submit_delay_ms: u64, paste_prefix: &'a str,
    command_prefixes: Vec<&'a str>, newline: &'a str
} private { slash_commands, reset_command, mid_turn, clear_key_mid_turn });
choices!(HookBase => provider::AgentHookBase { Config, Home });
view!(Artifact<'a> => provider::AgentHookArtifact {
    base: HookBase, path: &'a str, content: &'a str, marker: &'a str, executable: bool
});
view!(AgentProvider<'a> => provider::AgentProvider {
    kind: &'a str, executable: &'a str, aliases: Vec<&'a str>, launch: Launch<'a>,
    restart: Option<Restart<'a>>,
    input: Option<Input<'a>>, hooks: Vec<Artifact<'a>>
} private { skills });

// Group variants by their Rust shape. Every multi-field payload has a
// named, frozen record even when the public API uses a tuple.
macro_rules! reports {
    (units { $($unit:ident),+ }
     single { $($one:ident($ty:ty)),+ }
     tuples { $($tuple:ident $(<$tl:lifetime>)? { $($arg:ident: $at:ty),+ }),+ }
     named { $($named:ident $(<$nl:lifetime>)? { $($field:ident: $ft:ty),+ }),+ }) => {
        $(record!(@impl $tuple $(<$tl>)? { $($arg: $at),+ });)+
        $(record!(@impl $named $(<$nl>)? { $($field: $ft),+ });)+
        variants!(Report<'a> {
            $($unit(()),)+ $($one($ty),)+
            $($tuple($tuple $(<$tl>)?),)+ $($named($named $(<$nl>)?)),+
        });
        impl<'a> Report<'a> {
            pub(in crate::postcard) fn project(event: &'a Event) -> Result<Self> {
                Ok(match event {
                    $(Event::$unit => Self::$unit(()),)+
                    $(Event::$one(v) => Self::$one(<$ty>::project(v)?),)+
                    $(Event::$tuple($($arg),+) => Self::$tuple($tuple { $($arg: <$at>::project($arg)?),+ }),)+
                    $(Event::$named { $($field),+ } => Self::$named($named { $($field: <$ft>::project($field)?),+ }),)+
                    _ => anyhow::bail!("event has no typed report"),
                })
            }
            pub(in crate::postcard) fn guest(self) -> Result<Event> {
                Ok(match self {
                    $(Self::$unit(()) => Event::$unit,)+
                    $(Self::$one(v) => Event::$one(v.guest()?),)+
                    $(Self::$tuple(v) => Event::$tuple($(v.$arg.guest()?),+),)+
                    $(Self::$named(v) => Event::$named { $($field: v.$field.guest()?),+ },)+
                })
            }
        }
    };
}
reports! {
    units { InputReceived, SystemClipboardFailure, ConfigWasWrittenToDisk, BeforeClose }
    single {
        NotificationReceived(Notice<'a>), NotificationRequested(Notice<'a>),
        NotificationResolved(Resolution<'a>),
        TabUpdate(Vec<TabV1<'a>>), PaneTabsUpdate(Vec<PaneTabsV1<'a>>),
        Key(Key), Mouse(Mouse), Timer(u64), CopyToClipboard(Clipboard), Visible(bool),
        FileSystemCreate(Files<'a>), FileSystemRead(Files<'a>), FileSystemUpdate(Files<'a>),
        FileSystemDelete(Files<'a>),
        PermissionRequestResult(PermissionStatus), PaneClosed(Pane), ListClients(Vec<Client<'a>>),
        HostFolderChanged(GuestPath<'a>), FailedToChangeHostFolder(Option<&'a str>),
        PastedText(&'a str),
        CellPixelSizeChanged(Option<Pixels>), InterceptedKeyPress(Key),
        PaneRenderReport(Vec<(Pane, Contents<'a>)>), PluginConfigurationChanged(Strings<'a>),
        ContextMenuRequested(Box<Menu<'a>>), HostTerminalThemeChanged(Theme),
        HintText(Vec<(u64, Hint<'a>)>), ActivePaneScroll(Option<(u64, u64)>),
        AgentEvent(AgentEvent<'a>), PickResult(Pick<'a>), AgentProvidersChanged(Vec<AgentProvider<'a>>),
        ProjectProvidersChanged(Vec<ProjectProvider<'a>>), StatusSegments(Vec<Segment<'a>>),
        StatusSegmentActivated(&'a str), ContextMenuEntryActivated(&'a str)
    }
    tuples {
        CustomMessage<'a> { name: &'a str, payload: &'a str },
        SessionUpdate<'a> { sessions: Vec<SessionV1<'a>>, resurrectable: Vec<(&'a str, (u64, u32))> },
        RunCommandResult<'a> {
            exit_code: Option<i32>, stdout: EventBytes<'a>,
            stderr: EventBytes<'a>, context: Strings<'a>
        },
        WebRequestResult<'a> {
            status: u16, headers: Strings<'a>, body: EventBytes<'a>,
            context: Strings<'a>
        },
        CommandPaneOpened<'a> { pane_id: u32, context: Strings<'a> },
        CommandPaneExited<'a> { pane_id: u32, exit_code: Option<i32>, context: Strings<'a> },
        EditPaneOpened<'a> { pane_id: u32, context: Strings<'a> },
        EditPaneExited<'a> { pane_id: u32, exit_code: Option<i32>, context: Strings<'a> },
        CommandPaneReRun<'a> { pane_id: u32, context: Strings<'a> },
        CwdChanged<'a> { pane_id: Pane, cwd: GuestPath<'a>, clients: Vec<u32> },
        CommandChanged<'a> {
            pane_id: Pane, command: Vec<&'a str>, foreground: bool,
            clients: Vec<u32>
        },
        AvailableLayoutInfo<'a> { layouts: Vec<Layout<'a>>, errors: Vec<BrokenLayout<'a>> }
    }
    named {
        PaneOutput<'a> { pane_id: u32, data: EventBytes<'a>, context: Strings<'a> },
        RunCommandOutput<'a> { data: EventBytes<'a>, stderr: bool, context: Strings<'a> },
        WebRequestStreamChunk<'a> {
            stream_id: &'a str, chunk: EventBytes<'a>, done: bool,
            error: Option<&'a str>
        },
        FailedToWriteConfigToDisk<'a> { file_path: Option<&'a str>, reason: Option<&'a str> },
        ClientTimezoneChanged<'a> { client_id: u32, timezone: Option<&'a str> },
        HighlightClicked<'a> {
            pane_id: Pane, pattern: &'a str, matched_string: &'a str,
            context: Strings<'a>
        },
        ContextMenuItemSelected<'a> {
            label: &'a str, item_context: Strings<'a>,
            context: Box<Menu<'a>>
        },
        Hook<'a> { point: Point, payload: Payload<'a> },
        ModifiersHeld { modifiers: Vec<Modifier>, is_live: bool }
    }
}
