//! Fixed Postcard discriminants. Changing declaration order in a projection
//! or domain enum must never renumber its wire variants.
macro_rules! tags {
    ($(#[$attr:meta])* $name:ident { $($case:ident = $number:literal),+ }) => {
        $(#[$attr])*
        #[repr(u32)]
        pub(in crate::postcard) enum $name { $($case = $number),+ }
    };
}

tags!(ActionTarget { Local = 0, Ssh = 1, Bubblewrap = 2 });
tags!(AgentSource { Spawned = 0, Registered = 1, Reported = 2, Detected = 3 });
tags!(AgentState { Busy = 0, Waiting = 1, Idle = 2, Exited = 3 });
tags!(Answer { Ok = 0, Err = 1 });
tags!(AnswerV3 { Other = 0, Configuration = 1 });
tags!(AnswerV4 { Previous = 0, Service = 1 });
tags!(AnswerV5 { Previous = 0, RegisterAgentProvider = 1, GetAgentProviders = 2 });
tags!(Audience { Actor = 0, All = 1 });
tags!(Axis { LeftRight = 0, TopBottom = 1 });
tags!(Bare {
    PageDown = 0,
    PageUp = 1,
    Left = 2,
    Down = 3,
    Up = 4,
    Right = 5,
    Home = 6,
    End = 7,
    Backspace = 8,
    Delete = 9,
    Insert = 10,
    Tab = 11,
    Esc = 12,
    Enter = 13,
    CapsLock = 14,
    ScrollLock = 15,
    NumLock = 16,
    PrintScreen = 17,
    Pause = 18,
    Menu = 19,
    F = 20,
    Char = 21
});
tags!(Blocked { Permission = 0, Question = 1, Auth = 2 });
tags!(CallResult { Ok = 0, Err = 1 });
tags!(Change { Increase = 0, Decrease = 1 });
tags!(Check { Syntax = 0, Semantic = 1, Format = 2, Prepare = 3 });
tags!(Checkout { Current = 0, NewBranch = 1, NewWorktree = 2 });
tags!(Clipboard { Command = 0, Primary = 1, System = 2 });
tags!(Completion {
    Unit = 0,
    Frame = 1,
    Unchanged = 2,
    Status = 3,
    Pane = 4,
    Names = 5,
    Error = 6
});
tags!(ConfigCommand {
    GenerateRandomName = 0,
    GetLayoutDir = 1,
    GetConfigurationRevision = 2,
    InspectConfiguration = 3,
    EditConfiguration = 4,
    NewTabsWithLayout = 5,
    NewTabsWithLayoutInfo = 6,
    Reconfigure = 7,
    RegisterDefaultKeybindings = 8,
    RunAction = 9,
    OverrideLayout = 10,
    DumpLayout = 11,
    ParseLayout = 12,
    DumpSessionLayout = 13,
    RebindKeys = 14,
    RebindKeysGuarded = 15,
    SetInputLayer = 16,
    SaveLayout = 17,
    DeleteLayout = 18,
    RenameLayout = 19,
    EditLayout = 20,
    SetContextMenu = 21
});
tags!(ConfigSuccess {
    Unit = 0,
    Boolean = 1,
    String = 2,
    TabIds = 3,
    LayoutMetadata = 4,
    DumpSessionLayout = 5,
    Configuration = 6,
    Rebind = 7
});
tags!(
    #[expect(clippy::enum_variant_names, reason = "tags must match the frozen Constraint variants")]
    Constraint { MaxPanes = 0, MinPanes = 1, ExactPanes = 2, NoConstraint = 3 });
tags!(Control {
    HideSelf = 0,
    NewPane = 1,
    GoToNextTab = 2,
    GoToPreviousTab = 3,
    FocusNextPane = 4,
    FocusPreviousPane = 5,
    FocusLastPane = 6,
    EditScrollback = 7,
    ToggleTab = 8,
    MovePane = 9,
    ClearScreen = 10,
    ScrollUp = 11,
    ScrollDown = 12,
    ScrollToTop = 13,
    ScrollToBottom = 14,
    PageScrollUp = 15,
    PageScrollDown = 16,
    ToggleFocusFullscreen = 17,
    ToggleFocusNoUiFullscreen = 18,
    TogglePaneFrames = 19,
    TogglePaneEmbedOrEject = 20,
    UndoRenamePane = 21,
    CloseFocus = 22,
    ToggleActiveTabSync = 23,
    CloseFocusedTab = 24,
    UndoRenameTab = 25,
    QuitYinz = 26,
    PreviousSwapLayout = 27,
    NextSwapLayout = 28,
    CloseSelf = 29,
    InterceptKeyPresses = 30,
    ClearKeyPressesIntercepts = 31,
    GetFocusedPaneInfo = 32,
    Detach = 33,
    DeleteAllDeadSessions = 34,
    DisconnectOtherClients = 35,
    ListClients = 36,
    SaveSession = 37,
    CurrentSessionLastSavedTime = 38,
    GetSessionEnvironmentVariables = 39,
    GetSessionList = 40,
    UpdateYinz = 41,
    UpdateYinzPrerelease = 42,
    UpdateYinzFromSource = 43,
    YinzUpdateStatus = 44,
    GetDisconnectTargets = 45,
    DeleteAllDeadSessionsAndReply = 46,
    FocusHostSession = 47,
    ListOrphanedPanes = 48,
    SetSelectable = 49,
    ShowCursor = 50,
    SwitchTabTo = 51,
    ShowSelf = 52,
    SwitchToMode = 53,
    Resize = 54,
    ResizeWithDirection = 55,
    MoveFocus = 56,
    MoveFocusOrTab = 57,
    Write = 58,
    WriteChars = 59,
    MovePaneWithDirection = 60,
    SetPaneFrameStyle = 61,
    GoToTabName = 62,
    FocusOrCreateTab = 63,
    GoToTab = 64,
    CloseTerminalPane = 65,
    ClosePluginPane = 66,
    SetSelfMouseSelectionSupport = 67,
    CopyToClipboard = 68,
    OpenUrl = 69,
    PaneTabs = 70,
    CreateMultipane = 71,
    UpdateMultipane = 72,
    ReplaceMultipaneChild = 73,
    HidePaneWithId = 74,
    EditScrollbackForPaneWithId = 75,
    SendSigintToPaneId = 76,
    SendSigkillToPaneId = 77,
    MovePaneWithPaneId = 78,
    ClearScreenForPaneId = 79,
    ScrollUpInPaneId = 80,
    ScrollDownInPaneId = 81,
    ScrollToTopInPaneId = 82,
    ScrollToBottomInPaneId = 83,
    PageScrollUpInPaneId = 84,
    PageScrollDownInPaneId = 85,
    TogglePaneIdFullscreen = 86,
    TogglePaneEmbedOrEjectForPaneId = 87,
    CloseTabWithIndex = 88,
    SwitchTabToId = 89,
    GoToTabWithId = 90,
    CloseTabWithId = 91,
    StackPanes = 92,
    ArrangePanes = 93,
    ChangeFloatingPanesCoordinates = 94,
    TogglePaneBorderless = 95,
    CloseMultiplePanes = 96,
    FloatMultiplePanes = 97,
    EmbedMultiplePanes = 98,
    GetPaneInfo = 99,
    GetTabInfo = 100,
    ClearPaneHighlights = 101,
    OpenTerminal = 102,
    OpenTerminalInPlace = 103,
    OpenTerminalNearPlugin = 104,
    RerunCommandPane = 105,
    SwitchSession = 106,
    DeleteDeadSession = 107,
    RenameSession = 108,
    KillSessions = 109,
    GetSessionInventory = 110,
    SwitchSessionDestination = 111,
    GetSessionRun = 112,
    GetSavedGeneration = 113,
    KillConfirmedSessions = 114,
    DisconnectConfirmedClients = 115,
    KillSessionsAndReply = 116,
    DeleteDeadSessionAndReply = 117,
    ShowPaneWithId = 118,
    ResizePaneIdWithDirection = 119,
    WriteToPaneId = 120,
    WriteCharsToPaneId = 121,
    MovePaneWithPaneIdInDirection = 122,
    BreakPanesToNewTab = 123,
    BreakPanesToTabWithIndex = 124,
    RenameTabWithId = 125,
    BreakPanesToTabWithId = 126,
    SetFloatingPanePinned = 127,
    SetPaneBorderless = 128,
    GroupAndUngroupPanes = 129,
    HighlightAndUnhighlightPanes = 130,
    RevealPaneWithId = 131,
    ReplacePaneWithExistingPane = 132,
    SetPaneMetadata = 133,
    RemovePaneMetadata = 134,
    SetPaneColor = 135,
    SetPaneRegexHighlights = 136,
    FocusTerminalPane = 137,
    FocusPluginPane = 138,
    RenameTerminalPane = 139,
    RenamePluginPane = 140,
    RenameTab = 141,
    OpenFile = 142,
    OpenFileFloating = 143,
    OpenTerminalFloating = 144,
    OpenCommandPane = 145,
    OpenCommandPaneFloating = 146,
    OpenCommandPaneOverlay = 147,
    OpenFileInPlace = 148,
    OpenCommandPaneInPlace = 149,
    OpenCommandPaneBackground = 150,
    OpenCommandPaneNearPlugin = 151,
    OpenCommandPaneInGitCheckoutNearPlugin = 152,
    OpenTerminalFloatingNearPlugin = 153,
    OpenTerminalInPlaceOfPlugin = 154,
    OpenCommandPaneFloatingNearPlugin = 155,
    OpenCommandPaneInPlaceOfPlugin = 156,
    OpenFileNearPlugin = 157,
    OpenFileFloatingNearPlugin = 158,
    OpenFileInPlaceOfPlugin = 159,
    OpenCommandPaneInNewTab = 160,
    OpenEditorPaneInNewTab = 161,
    OpenCommandPaneInPlaceOfPaneId = 162,
    OpenTerminalPaneInPlaceOfPaneId = 163,
    OpenEditPaneInPlaceOfPaneId = 164,
    DeleteConfirmedSession = 165,
    GetPaneScrollback = 166,
    GetPanePid = 167,
    GetPaneRunningCommand = 168,
    GetPaneCwd = 169,
    ChangeOverlayCoordinates = 170,
    SetPaneSubtitle = 171,
    SetPaneTitlePrefix = 172,
    SetPaneCloseGuard = 173,
    NewTab = 174,
    NewTabUnfocused = 175,
    ToggleFloatingPanes = 176,
    HideFloatingPanes = 177,
    ShowFloatingPanes = 178,
    NewTiledPaneInTab = 179,
    RunCommandInPane = 180,
    OpenPluginPaneInPlaceOfPaneId = 181,
    OpenPluginPaneInNewTab = 182,
    OpenPluginPaneFloating = 183,
    WarpPaneToSession = 184,
    WarpPaneFromSession = 185,
    WarpTabToSession = 186,
    WarpTabFromSession = 187,
    AdoptOrphanedPane = 188
});
tags!(ControlModel {
    Unit = 0,
    Boolean = 1,
    String = 2,
    Strings = 3,
    StringMap = 4,
    Signed = 5,
    NullableUnsigned = 6,
    Clients = 7,
    NullableTabId = 8,
    NewTabPane = 9,
    NullableNewTabPane = 10,
    FocusedPaneInfo = 11,
    PaneInfo = 12,
    TabInfo = 13,
    Scrollback = 14,
    PaneTabs = 15,
    Multipane = 16,
    NullableMultipane = 17,
    SessionList = 18,
    Inventory = 19,
    SessionSwitch = 20,
    OrphanedPanes = 21,
    NullableTerminal = 22,
    Terminal = 23,
    NullablePlugin = 24,
    Plugin = 25
});
tags!(ControlValue {
    Unit = 0,
    Boolean = 1,
    String = 2,
    Strings = 3,
    StringMap = 4,
    Signed = 5,
    NullableUnsigned = 6,
    Clients = 7,
    NullableTabId = 8,
    NewTabPane = 9,
    NullableNewTabPane = 10,
    FocusedPaneInfo = 11,
    PaneInfo = 12,
    TabInfo = 13,
    Scrollback = 14,
    PaneTabs = 15,
    Multipane = 16,
    NullableMultipane = 17,
    SessionList = 18,
    Inventory = 19,
    SessionSwitch = 20,
    OrphanedPanes = 21,
    NullableTerminal = 22,
    Terminal = 23,
    NullablePlugin = 24,
    Plugin = 25
});
tags!(Data { Json = 0, Bytes = 1, Array = 2, Object = 3 });
tags!(Decision { Pass = 0, Suppress = 1, Replace = 2 });
tags!(Destination { Toast = 0, Desktop = 1, Both = 2 });
tags!(Dimension { Percent = 0, Fixed = 1 });
tags!(Direct {
    GetPluginIds = 0,
    GetYinzVersion = 1,
    GetCellPixelSize = 2,
    GetUserPluginDir = 3,
    ListNotifications = 4,
    CommandPalette = 5,
    Subscribe = 6,
    Unsubscribe = 7,
    PostMessageTo = 8,
    PostMessageToPlugin = 9,
    StartOrReloadPlugin = 10,
    ReportPanic = 11,
    RequestPluginPermissions = 12,
    SubscribePaneOutput = 13,
    UnblockCliPipeInput = 14,
    BlockCliPipeInput = 15,
    MessageToPlugin = 16,
    ReloadPlugin = 17,
    SetCommands = 18,
    GetPluginAliasConfiguration = 19,
    GetPluginIdsForUrl = 20,
    GetPluginInfo = 21,
    CancelPluginTest = 22,
    ReloadPluginByUrl = 23,
    PutContextMenuEntry = 24,
    RemoveContextMenuEntry = 25,
    PutStatusSegment = 26,
    RemoveStatusSegment = 27,
    ActivateStatusSegment = 28,
    Notify = 29,
    CliPipeOutput = 30,
    GetClientTimezone = 31,
    GrantPluginPermissions = 32,
    LoadNewPlugin = 33,
    ReplyToCall = 34,
    CallCommand = 35,
    GetPluginIdsForUrlWithConfiguration = 36,
    ResolveNotification = 37,
    TestPlugin = 38,
    CheckPlugin = 39,
    SetQuitNotice = 40,
    ReadPluginLog = 41,
    GetLocalUtcOffset = 42,
    GetLocalTime = 43
});
tags!(DirectValue {
    Unit = 0,
    String = 1,
    NullableString = 2,
    StringMap = 3,
    NullableSigned = 4,
    Plugins = 5,
    PluginIds = 6,
    PluginInfo = 7,
    PluginCheck = 8,
    CellPixelSize = 9,
    Notifications = 10
});
tags!(ErrorDetail { Entry = 0, EvalLimit = 1, Setup = 2, InitErrorLimit = 3 });
tags!(EventBody { Unit = 0, Tagged = 1, Opaque = 2 });
tags!(EventV3 { PaneUpdate = 0, Report = 1, Legacy = 2 });
tags!(EventV4 { PaneUpdate = 0, Report = 1, Legacy = 2 });
tags!(EventV5 {
    PaneUpdate = 0,
    Report = 1,
    PluginDataChanged = 2,
    ModeUpdate = 3,
    InitialKeybinds = 4,
    UserAction = 5,
    ActionComplete = 6
});
tags!(EventV6 { Previous = 0, PluginDataChanged = 1 });
tags!(EventV7 { Previous = 0, AgentProvidersChanged = 1 });
tags!(FormField { Input = 0, Text = 1, Directory = 2, Choice = 3 });
tags!(FrameStyle { Full = 0, Titles = 1, None = 2 });
tags!(GitRef { Branch = 0, Tag = 1, Commit = 2 });
tags!(Grant {
    ReadApplicationState = 0,
    ChangeApplicationState = 1,
    OpenFiles = 2,
    RunCommands = 3,
    OpenTerminalsOrPlugins = 4,
    WriteToStdin = 5,
    WebAccess = 6,
    ReadCliPipes = 7,
    MessageAndLaunchOtherPlugins = 8,
    Reconfigure = 9,
    FullHdAccess = 10,
    InterceptInput = 11,
    ReadPaneContents = 12,
    RunActionsAsUser = 13,
    WriteToClipboard = 14,
    ReadSessionEnvironmentVariables = 15,
    PluginData = 16,
    SharedPluginData = 17,
    ReadFiles = 18,
    WriteFiles = 19,
    AuthorPlugins = 20,
    PublishStatusSegments = 21,
    ViewStatusSegments = 22,
    ActivateStatusSegments = 23,
    PublishContextMenuEntries = 24
});
tags!(HighlightStyle {
    None = 0,
    Emphasis0 = 1,
    Emphasis1 = 2,
    Emphasis2 = 3,
    Emphasis3 = 4,
    BackgroundEmphasis0 = 5,
    BackgroundEmphasis1 = 6,
    BackgroundEmphasis2 = 7,
    BackgroundEmphasis3 = 8,
    CustomRgb = 9,
    CustomIndex = 10
});
tags!(HookBase { Config = 0, Home = 1 });
tags!(Initial { Command = 0, Plugin = 1, File = 2 });
tags!(Kind { Text = 0, Int = 1, Real = 2, Bool = 3, Blob = 4, Json = 5 });
tags!(LaunchPlugin { RunPlugin = 0, Alias = 1 });
tags!(LaunchTarget { Local = 0, Ssh = 1, Bubblewrap = 2 });
tags!(Layer { Hint = 0, Tool = 1, ActionFeedback = 2 });
tags!(Layout { BuiltIn = 0, File = 1, Stringified = 2 });
tags!(LayoutError { Kdl = 0, Syntax = 1 });
tags!(LoadState { Unloaded = 0, Loading = 1, PermissionPending = 2, Ready = 3, Failed = 4 });
tags!(Machine { CurrentServer = 0, Local = 1, Remote = 2 });
tags!(MenuPane { Terminal = 0, Plugin = 1 });
tags!(MidTurn { Joins = 0, Queued = 1 });
tags!(Mode {
    Normal = 0,
    Locked = 1,
    Resize = 2,
    Pane = 3,
    Tab = 4,
    Scroll = 5,
    EnterSearch = 6,
    Search = 7,
    RenameTab = 8,
    RenamePane = 9,
    Session = 10,
    Move = 11,
    Prompt = 12,
    Tmux = 13,
    Agent = 14,
    Select = 15,
    Notifications = 16
});
tags!(Model {
    Legacy = 0,
    Unit = 1,
    String = 2,
    NullableString = 3,
    StringMap = 4,
    NullableSigned = 5,
    Plugins = 6,
    PluginIds = 7,
    PluginInfo = 8,
    PluginCheck = 9,
    CellPixelSize = 10,
    Notifications = 11
});
tags!(Modifier { Ctrl = 0, Alt = 1, Shift = 2, Super = 3 });
tags!(Motion { Left = 0, Right = 1, Up = 2, Down = 3 });
tags!(Mouse {
    ScrollUp = 0,
    ScrollDown = 1,
    ScrollLeft = 2,
    ScrollRight = 3,
    LeftClick = 4,
    RightClick = 5,
    Hold = 6,
    Release = 7,
    Hover = 8
});
tags!(Mutation { Put = 0, Update = 1, Delete = 2, AssertRows = 3 });
tags!(NoticeSource { Toast = 0, Osc9 = 1, Osc99 = 2, Osc777 = 3 });
tags!(Origin { Setup = 0, Eval = 1, Bind = 2 });
tags!(Outcome { Unit = 0, Frame = 1, Unchanged = 2, Status = 3, Pane = 4, Names = 5, Error = 6 });
tags!(OutlineKind { Require = 0, Permission = 1, Function = 2, Handler = 3, Define = 4 });
tags!(OverlayKind { Dismissible = 0, Modal = 1 });
tags!(OverlayType { Dismissible = 0, Modal = 1 });
tags!(PaletteCommand { Suspend = 0, Register = 1, Unregister = 2, Reply = 3, Close = 4 });
tags!(PaletteReply { Close = 0, Fields = 1, Actions = 2, View = 3, Complete = 4, Return = 5 });
tags!(PaletteResult { Ok = 0, Err = 1 });
tags!(PaletteView { Actions = 0, Form = 1, Text = 2 });
tags!(Pane { Terminal = 0, Plugin = 1 });
tags!(Payload { Agent = 0, PaneExit = 1, SessionStart = 2, AgentExit = 3 });
tags!(Permission { Granted = 0, Denied = 1, Error = 2 });
tags!(PermissionStatus { Granted = 0, Denied = 1 });
tags!(PickKind { Directory = 0, File = 1 });
tags!(PickOutcome { Ok = 0, Err = 1 });
tags!(Picker { Start = 0, Cancel = 1, Request = 2, Attach = 3, Complete = 4 });
tags!(Placement {
    NoPreference = 0,
    Tiled = 1,
    Floating = 2,
    InPlace = 3,
    Stacked = 4,
    Overlay = 5
});
tags!(PluginSource { File = 0, Yinz = 1, Git = 2 });
tags!(Point {
    AgentExit = 0,
    AgentStart = 1,
    AgentWaiting = 2,
    AgentIdle = 3,
    PaneExit = 4,
    SessionStart = 5,
    ContextMenu = 6,
    Notification = 7
});
tags!(Predicate {
    Eq = 0,
    Ne = 1,
    Gt = 2,
    Gte = 3,
    Lt = 4,
    Lte = 5,
    In = 6,
    IsNull = 7,
    NotNull = 8,
    Prefix = 9,
    Contains = 10,
    And = 11,
    Or = 12,
    Not = 13
});
tags!(ProgramState { Idle = 0, Working = 1, Done = 2, Blocked = 3, Error = 4 });
tags!(Rebind { Conflict = 0, Applied = 1, Saved = 2, AppliedNotSaved = 3 });
tags!(Reply { Ok = 0, Err = 1 });
tags!(
    #[expect(clippy::enum_variant_names, reason = "tags must match the frozen Report variants")]
    Report {
    InputReceived = 0,
    SystemClipboardFailure = 1,
    ConfigWasWrittenToDisk = 2,
    BeforeClose = 3,
    NotificationReceived = 4,
    NotificationRequested = 5,
    NotificationResolved = 6,
    TabUpdate = 7,
    PaneTabsUpdate = 8,
    Key = 9,
    Mouse = 10,
    Timer = 11,
    CopyToClipboard = 12,
    Visible = 13,
    FileSystemCreate = 14,
    FileSystemRead = 15,
    FileSystemUpdate = 16,
    FileSystemDelete = 17,
    PermissionRequestResult = 18,
    PaneClosed = 19,
    ListClients = 20,
    HostFolderChanged = 21,
    FailedToChangeHostFolder = 22,
    PastedText = 23,
    CellPixelSizeChanged = 24,
    InterceptedKeyPress = 25,
    PaneRenderReport = 26,
    PluginConfigurationChanged = 27,
    ContextMenuRequested = 28,
    HostTerminalThemeChanged = 29,
    HintText = 30,
    ActivePaneScroll = 31,
    AgentEvent = 32,
    PickResult = 33,
    AgentProvidersChanged = 34,
    ProjectProvidersChanged = 35,
    StatusSegments = 36,
    StatusSegmentActivated = 37,
    ContextMenuEntryActivated = 38,
    CustomMessage = 39,
    SessionUpdate = 40,
    RunCommandResult = 41,
    WebRequestResult = 42,
    CommandPaneOpened = 43,
    CommandPaneExited = 44,
    EditPaneOpened = 45,
    EditPaneExited = 46,
    CommandPaneReRun = 47,
    CwdChanged = 48,
    CommandChanged = 49,
    AvailableLayoutInfo = 50,
    PaneOutput = 51,
    RunCommandOutput = 52,
    WebRequestStreamChunk = 53,
    FailedToWriteConfigToDisk = 54,
    ClientTimezoneChanged = 55,
    HighlightClicked = 56,
    ContextMenuItemSelected = 57,
    Hook = 58,
    ModifiersHeld = 59
});
tags!(RequestV3 { Other = 0, Configuration = 1 });
tags!(RequestV4 { Previous = 0, Service = 1 });
tags!(RequestV5 { Previous = 0, RegisterAgentProvider = 1 });
tags!(ResizeAmount { Increase = 0, Decrease = 1 });
tags!(RestartSession { Resume = 0, Fresh = 1 });
tags!(Role { Parent = 0, Worker = 1 });
tags!(Run { Plugin = 0, Command = 1, EditFile = 2, Cwd = 3 });
tags!(SaveTo { Session = 0, Permanent = 1 });
tags!(SearchFlag { CaseSensitivity = 0, WholeWord = 1, Wrap = 2 });
tags!(SearchWay { Down = 0, Up = 1 });
tags!(ServiceCommand {
    GetHttpSections = 0,
    WatchFilesystem = 1,
    GetAgentProviders = 2,
    GetProjectProviders = 3,
    SetTimeout = 4,
    ExecCmd = 5,
    HttpAgentCard = 6,
    RunCommand = 7,
    WebRequest = 8,
    CancelWebRequest = 9,
    ScanHostFolder = 10,
    ChangeHostFolder = 11,
    Pick = 12,
    SetTabProjects = 13,
    SetProjectContext = 14,
    RegisterAgentProvider = 15,
    RegisterProjectProvider = 16,
    ValidateProjectMatch = 17,
    PublishProjectLocations = 18,
    HttpRespond = 19,
    HttpAssets = 20,
    HttpPublish = 21,
    HttpSection = 22,
    FsRead = 23,
    FsList = 24,
    FsMetadata = 25,
    FsWrite = 26,
    FsRemove = 27,
    FsCreateDir = 28,
    FsRename = 29,
    GetPaneGitProbe = 30,
    AgentControl = 31,
    AgentView = 32,
    RestartAgentPane = 33,
    SetPaneAgent = 34,
    SetPaneAgentActivity = 35,
    SetPaneAgentRun = 36,
    ResolveProject = 37,
    ProjectConfigRead = 38,
    ProjectConfigWrite = 39,
    SpawnAgent = 40,
    DataDefineEntity = 41,
    DataApply = 42,
    DataFetch = 43,
    DataCount = 44,
    DataWatch = 45,
    DataUnwatch = 46,
    DataCatalog = 47
});
tags!(ServiceSuccess {
    GetHttpSections = 0,
    WatchFilesystem = 1,
    GetAgentProviders = 2,
    GetProjectProviders = 3,
    SetTimeout = 4,
    ExecCmd = 5,
    HttpAgentCard = 6,
    RunCommand = 7,
    WebRequest = 8,
    CancelWebRequest = 9,
    ScanHostFolder = 10,
    ChangeHostFolder = 11,
    Pick = 12,
    SetTabProjects = 13,
    SetProjectContext = 14,
    RegisterAgentProvider = 15,
    RegisterProjectProvider = 16,
    ValidateProjectMatch = 17,
    PublishProjectLocations = 18,
    HttpRespond = 19,
    HttpAssets = 20,
    HttpPublish = 21,
    HttpSection = 22,
    FsRead = 23,
    FsList = 24,
    FsMetadata = 25,
    FsWrite = 26,
    FsRemove = 27,
    FsCreateDir = 28,
    FsRename = 29,
    GetPaneGitProbe = 30,
    AgentControl = 31,
    AgentView = 32,
    RestartAgentPane = 33,
    SetPaneAgent = 34,
    SetPaneAgentActivity = 35,
    SetPaneAgentRun = 36,
    ResolveProject = 37,
    ProjectConfigRead = 38,
    ProjectConfigWrite = 39,
    SpawnAgent = 40,
    DataDefineEntity = 41,
    DataApply = 42,
    DataFetch = 43,
    DataCount = 44,
    DataWatch = 45,
    DataUnwatch = 46,
    DataCatalog = 47
});
tags!(Side { Left = 0, Right = 1, Up = 2, Down = 3 });
tags!(Sort { Asc = 0, Desc = 1 });
tags!(Source { Cli = 0, Plugin = 1, Keybind = 2 });
tags!(SplitChild { Existing = 0, Terminal = 1, Plugin = 2 });
tags!(SplitDirection { Horizontal = 0, Vertical = 1 });
tags!(SplitSize { Percent = 0, Fixed = 1 });
tags!(StatusTarget { Session = 0, Tab = 1, Pane = 2 });
tags!(Style { Plain = 0, Emphasis = 1, Warning = 2 });
tags!(Switch {
    ListBookmarks = 0,
    RemoveBookmark = 1,
    Status = 2,
    Commit = 3,
    Cancel = 4,
    Prepare = 5,
    ListRemote = 6,
    NewRemote = 7,
    ManageBookmarks = 8,
    AssignBookmark = 9,
    MoveBookmark = 10
});
tags!(SwitchResult { Pending = 0, Ready = 1, Complete = 2, Inventory = 3, RemoteSessions = 4 });
tags!(TabsCommand { Mount = 0, Select = 1, Focus = 2, Retry = 3, CloseChild = 4, Close = 5 });
tags!(Target { Local = 0, Ssh = 1, Bubblewrap = 2 });
tags!(Test { Unit = 0, Integration = 1, All = 2 });
tags!(Theme { Dark = 0, Light = 1 });
tags!(Transition { Press = 0, Release = 1, Motion = 2 });
tags!(Tree { Pane = 0, Row = 1, Column = 2, Stack = 3 });
tags!(
    #[expect(clippy::enum_variant_names, reason = "tags must match the frozen Unblock variants")]
    Unblock { OnExitSuccess = 0, OnExitFailure = 1, OnAnyExit = 2 });
tags!(ValueV1 { Null = 0, Int = 1, Real = 2, Text = 3, Bool = 4, Blob = 5 });
tags!(Verb { Get = 0, Post = 1, Put = 2, Delete = 3, Patch = 4 });
tags!(WaitReason { Question = 0, Permission = 1, Other = 2 });
tags!(Warp { NewTab = 0, FocusedTab = 1, Floating = 2 });
tags!(WarpPlacement { NewTab = 0, FocusedTab = 1, Floating = 2 });
tags!(WatchMode { Rows = 0, Ids = 1 });
tags!(RequestBody { Direct = 0, Configuration = 1, Control = 2, Service = 3 });
tags!(SuccessBody { Direct = 0, Configuration = 1, Control = 2, Service = 3 });
