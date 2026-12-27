# Plugin command and event shapes

Use this JSON reference with the [SDKs](PLUGIN_SDK.md) or follow the
[no-SDK walkthrough](PLUGIN_RUNNERS.md#runner-walkthrough) in
`yinz plugins docs runners`.

## Public v1 exchanges

Send one externally tagged UTF-8 JSON value after an unsigned four-byte
big-endian byte count. Read stdin exactly and flush each stdout frame.
The host sends Hello with versions and limits. Reply Ready on grant 1 with
a mutually supported version (1), runner identity and capabilities.
Initialize assigns paths, plugin generation, role and server metadata.
Return Finished without host calls. Each subsequent Call targets that
generation. Initialize and Call grant the exact next unsigned 64-bit ID.
Never wrap. Within an acting call issue zero or more HostCalls in series.
Each consumes the current grant. Wait for HostReply with that ID and use
its successor `next_id` even on Err. End with one Finished on the current
grant. There are no unsolicited messages.

| Operation | Finished.value.Ok |
|---|---|
| Initialize, Load, Update, Tick, RetireClient, PermissionResult, Unload, Cancel | `"Unit"` |
| Pipe, Palette, Web (advertised parent hooks) | `"Unit"` |
| Message, Event (workers) | `"Unit"` |
| Render | `{"Frame":"text"}` or `"Unchanged"` |
| UnloadStatus | `{"Status":{"finished":true}}` with a boolean completion flag |
| Describe, DescribeNames | `{"Pane":true}` or `{"Pane":false}`, `{"Names":[]}` with actual names |

Workers share Tick and PermissionResult with parents and require `workers`.
Parents advertise `render` for panes and optional `describe` and
`describe-names` for declaration checks. Describe, DescribeNames,
RetireClient and UnloadStatus are actorless. Other Calls carry a client and
optional attachment generation. Retain both across deferred work and
supply the initiating actor in HostCall. Omitting the actor selects bare
scope and requires a null permission ID. Explicit null means detached.
Keep diagnostic text separate
from display `output`. Workers include `busy`, parents omit it.

On Initialize (including private Bind), Describe and DescribeNames,
`loaded` and `render_requested` must both be false. The same holds for
every guest `value.Err`, which also forbids `busy: true`. Other successes
report actual load completion and redraw state independently of success.
A successful delivery can precede load completion. A guest error consumes
a full response. Framing or protocol failure retires the process.
The blocking frame reader consumes the complete frame before a JSON decode
error. Header, length, reservation and body failures can leave the stream
off a boundary. Never resume a failed live exchange.

## Public v1 JSON Schema

Print the raw schema for the installed Yinz version, ready for a validator or
code generator:

```sh
yinz plugins docs schema > plugin-protocol-v1.schema.json
```

The [generated Draft 7 schema](schema/plugin-protocol-v1.schema.json) is
authoritative for canonical public v1 messages, events, commands and granted
replies. Its root describes one JSON payload after the four-byte length prefix.
Use `#/definitions/HostMessage` or
`#/definitions/RunnerMessage` for one direction. Both `Call` operations
`Update` and `Event` carry the same [bare Event](schema/plugin-protocol-v1.schema.json#/definitions/Event).
Validate `HostCall.command` against [PluginCommand](schema/plugin-protocol-v1.schema.json#/definitions/PluginCommand).
For `HostReply.reply.Ok`, look up the original command name in
[CommandReplies.properties](schema/plugin-protocol-v1.schema.json#/definitions/CommandReplies/properties)
and validate the bare value there. The envelope has no command name and accepts
overlapping successes. For example, a string map can look like a byte marker.
Listing a command here grants no permission to call it.

The Rust types and codec projections are the source. After changing them in a Yinz source
checkout, run `cargo x plugin-schema` and commit both the JSON schema and the generated
tables in this document. Run
`cargo x plugin-schema --check` to compare bytes without writing.
`cargo x test -p yinz-plugin-protocol` checks freshness and validates the
wire fixtures.

The schema describes what writers emit. Readers also accept some older or
explicit forms. For example, `Call` omits `entry` for `"enter"` and `group`
for `"start"`. In a PaneUpdate event, `/PaneUpdate/panes/0/0/metadata` selects
the first PaneInfo metadata map in tab key `0` when present. Each PaneInfo
carries this object even when empty (`{}`). The optional `pane` descriptor
in `plugin.kdl` instead determines whether the plugin owns a pane. Pane tab descriptors, layouts and transferred panes omit an empty
map. Each metadata value can be any JSON, including a marker lookalike.

Typed readers retain legacy input forms. Examples include positional
plugin-data definitions, attributes, fetch requests and rows in events and
replies, positional key metadata and legacy numeric byte arrays in direct
events and replies. Decoded aggregate limits still apply. Use canonical
named objects and the schema's byte representation when writing new data.
Older GetSessionInventory replies without `current_server_only` decode as
false. When an older client lacks inventory support the host returns true
for its current-server fallback. Rust authors can use
`PluginCommand::SwitchSession` for sessions on that server.

At compact command, event and reply byte positions the writer uses `{"$yinz-bytes":"…"}`.
Readers also accept legacy byte arrays and positional plugin-data rows. Actions inside
events, `RebindKeys`, `RebindKeysGuarded`, `SetInputLayer` and `SetContextMenu` retain integer
arrays. `RunAction` uses compact bytes. In `DataApply`, direct binary comparisons in `Update.filter`
use numeric arrays. See the [wire format](PLUGIN_RUNNERS.md#wire-format) for
the full list of byte positions. Pane render reports use keys such as
`terminal_7` and `plugin_7`. Nonfinite event timers and host data-cell `Real`
values serialize as JSON null and cannot round-trip through the reader.
Command writers reject nonfinite values.

Output and diagnostic ports accept plain text or `{"base64_utf8":"…"}`.
Both encoded object forms use standard base64 with canonical padding and
zero unused bits. Plain text has no base64 constraint. The runtime checks
decoded port UTF-8, text versus encoded selection, per-phase byte limits,
the 64 MiB decoded event budget and the 96 MiB frame ceiling. Session
ordering, grants, roles and deadlines also require runtime checks.

## SDK notation

Read the generated tables using these conventions.

- `string`, `boolean`, `number`, and `null` are JSON primitives. `Integer` is an exact signed or unsigned integer within
  the destination field’s range. Binary payloads use CompactBytes for the single-key
  base64 object and `Integer[]` for numeric arrays.
- In the generated tables, `Wire<"Name">` refers to `#/definitions/Name` in the
  schema, including any bounds and omission rules. `DecimalKey` is a canonical
  unsigned decimal string. `PaneKey` is a pane key such as `terminal_7`.
  Other SDK examples may also show forms accepted only by readers.
- `T[]` is an array. `[A, B]` is a positional array of two values. `{field: T}` is a
  JSON object. `field?` is optional. `Record<string, T>` is a JSON object.
- `A | B` permits either shape. Quoted strings are literal enum values.
- `CommandArgs` maps each command name to its payload. `undefined` means a unit
  command sent as a string. Other commands use a single-key object mapping
  name to payload.
- `CommandReplies` lists every granted success. Rows that specify only
  `null` acknowledge with JSON null. Some commands, including `ListClients` and
  `TestPlugin`, deliver their data later by event. HostReply carries failures in `reply.Err`.
- `EventPayloads` maps event names to payloads. Unit events are strings. Other
  events are single-key objects, such as `{"Timer":0.0}`.

These definitions retain the host field names and tuple positions. The Rust wire
models in `yinz-plugin-types` define commands and events. The exhaustive
`yinz_plugin_protocol::reply_model` table selects the Rust success model for
each `CommandType`. Production handlers use that model for granted results,
including unit acknowledgments.

For `SetTimeout` supply finite nonnegative seconds representable by
`Duration::try_from_secs_f64`. Zero is valid. A conversion failure at
dispatch logs an invalid timeout and schedules no Timer, even though the
command returns a unit acknowledgement. Subscribe first and allow for
delivery delay. Timer carries elapsed seconds without an ID.

When answering a context menu opening, preserve the configured item's
`id` to restore its original actions even after relabeling. An absent or
unknown ID has no configured actions. For a new selectable item supply
`context` and read it back as `ContextMenuItemSelected.item_context`.

`GetCellPixelSize` reports the acting client's terminal cell width and height in
pixels, or `null` until a valid report is available. It requires no permission.
`CellPixelSizeChanged` sends the current value when subscribed, then changes from
terminal reports and reconnects. Text-area reports carry the grid observed by
the reporting client, so a resize alone cannot reinterpret stale pixel data.
Shared plugins receive each report in the reporting client's context.
No default dimensions are invented. The value is the cell of the client's frame. The
cells of a pane shown at [another text size](PLUGINS.md#default-text-size) are
not reported.

Render carries the size of the pane for the acting client. Viewers of a shared plugin
can have different sizes, and one resize can render them one after another. Key cached
layouts, such as rows and hit regions, by actor. Before a pointer or key event the
host renders a shared plugin for the event's client again if it last rendered another
client at another size. A single cache therefore matches that event only if the plugin
draws the same for all viewers of one size, which `over_ssh`, `over_quic` and
`predictive_echo` in `ModeInfo` can prevent.

`"Unchanged"` keeps what the client was shown. After a size change the host sends the
client's last frame again if it had the size that is now asked for.

`SaveLayout` and `RenameLayout` write the layout directory, whose `default.kdl`
the next plain `yinz` start loads without a prompt. Besides
`ChangeApplicationState`, they require `OpenFiles`, `RunCommands`, and
`OpenTerminalsOrPlugins`, the permissions that applying a layout file through
`OverrideLayout` or `SwitchSession` requires. `DeleteLayout` requires only
`ChangeApplicationState`.

```text
type JsonValue = null | boolean | number | string | JsonValue[] | Record<string, JsonValue>;
type Permission =
  | "ReadApplicationState" | "ChangeApplicationState" | "OpenFiles" | "RunCommands"
  | "OpenTerminalsOrPlugins" | "WriteToStdin" | "WebAccess" | "ReadCliPipes"
  | "MessageAndLaunchOtherPlugins" | "Reconfigure" | "FullHdAccess" | "InterceptInput"
  | "ReadPaneContents" | "RunActionsAsUser" | "WriteToClipboard"
  | "ReadSessionEnvironmentVariables" | "PluginData" | "SharedPluginData"
  | "ReadFiles" | "WriteFiles" | "AuthorPlugins";

type PermissionStatus = "Granted" | "Denied";

type TerminalPaneId = { Terminal: number };
type PluginPaneId = { Plugin: number };
type PaneId = TerminalPaneId | PluginPaneId;

type PipeSource = { Cli: string } | { Plugin: number } | "Keybind";

// BEGIN generated EventPayloads
interface EventPayloads {
  ActionComplete: [Wire<"Action">, Wire<"PaneId"> | null, Record<string, string>];
  ActivePaneScroll: [Integer, Integer] | null;
  AgentEvent: Wire<"AgentEvent">;
  AgentProvidersChanged: Wire<"AgentProvider">[];
  AvailableLayoutInfo: [Wire<"LayoutInfo">[], Wire<"LayoutWithError">[]];
  CellPixelSizeChanged: { height: Integer; width: Integer } | null; // Wire<"SizeInPixels">
  ClientTimezoneChanged: { client_id: Integer; timezone: string | null };
  CommandChanged: [Wire<"PaneId">, string[], boolean, Integer[]];
  CommandPaneExited: [Integer, Integer | null, Record<string, string>];
  CommandPaneOpened: [Integer, Record<string, string>];
  CommandPaneReRun: [Integer, Record<string, string>];
  ContextMenuItemSelected: { context: Wire<"ContextMenuContext">; item_context: Record<string, string>; label: string };
  ContextMenuRequested: Wire<"ContextMenuContext">;
  CopyToClipboard: "Command" | "Primary" | "System";
  CustomMessage: [string, string];
  CwdChanged: [Wire<"PaneId">, string, Integer[]];
  EditPaneExited: [Integer, Integer | null, Record<string, string>];
  EditPaneOpened: [Integer, Record<string, string>];
  FailedToChangeHostFolder: string | null;
  FailedToWriteConfigToDisk: { file_path: string | null; reason: string | null };
  FileSystemCreate: ([string, Wire<"FileMetadata"> | null])[];
  FileSystemDelete: ([string, Wire<"FileMetadata"> | null])[];
  FileSystemRead: ([string, Wire<"FileMetadata"> | null])[];
  FileSystemUpdate: ([string, Wire<"FileMetadata"> | null])[];
  HighlightClicked: { context: Record<string, string>; matched_string: string; pane_id: Wire<"PaneId">; pattern: string };
  HintText: Record<DecimalKey, { indices: Integer[][]; text: string }>; // Wire<"StyledText">
  Hook: { payload: Wire<"HookPayload">; point: Wire<"HookPoint"> };
  HostFolderChanged: string;
  HostTerminalThemeChanged: "Dark" | "Light";
  InitialKeybinds: [Wire<"InputMode">, [Wire<"KeyWithModifier">, Wire<"Action">[]][]][];
  InterceptedKeyPress: Wire<"KeyWithModifier">;
  Key: Wire<"KeyWithModifier">;
  ListClients: Wire<"ClientInfo">[];
  ModeUpdate: Wire<"ModeInfo">;
  ModifiersHeld: { is_live: boolean; modifiers: ("Ctrl" | "Alt" | "Shift" | "Super")[] };
  Mouse: Wire<"Mouse">;
  NotificationReceived: Wire<"NotificationData">;
  NotificationRequested: Wire<"NotificationData">;
  NotificationResolved: Wire<"NotificationResolution">;
  PaneClosed: Wire<"PaneId">;
  PaneOutput: { context: Record<string, string>; data: CompactBytes; pane_id: Integer };
  PaneRenderReport: Record<PaneKey, Wire<"PaneContents">>;
  PaneTabsUpdate: Wire<"PaneTabsInfo">[];
  PaneUpdate: Wire<"PaneManifest">;
  PastedText: string;
  PermissionRequestResult: "Granted" | "Denied";
  PickResult: { request_id: string; result: { Ok: string | null } | { Err: string } }; // Wire<"PickResult">
  PluginConfigurationChanged: Record<string, string>;
  PluginDataChanged: { rows: Wire<"DataRows">; truncated: boolean; watch_id: Integer };
  ProjectProvidersChanged: Wire<"ProjectProvider">[];
  RunCommandOutput: { context: Record<string, string>; data: CompactBytes; stderr: boolean };
  RunCommandResult: [Integer | null, CompactBytes, CompactBytes, Record<string, string>];
  SessionUpdate: [Wire<"SessionInfo">[], [string, Wire<"Duration">][]];
  TabUpdate: Wire<"TabInfo">[];
  Timer: number | null;
  UserAction: [Wire<"Action">, Integer, Integer | null, Integer | null];
  Visible: boolean;
  WebRequestResult: [Integer, Record<string, string>, CompactBytes, Record<string, string>];
  WebRequestStreamChunk: { chunk: CompactBytes; done: boolean; error: string | null; stream_id: string };
}

type UnitEvent = "BeforeClose" | "ConfigWasWrittenToDisk" | "InputReceived" | "SystemClipboardFailure";
// END generated EventPayloads

type EventType = keyof EventPayloads | UnitEvent;

type Event = UnitEvent | { [K in keyof EventPayloads]: { [P in K]: EventPayloads[K] } }[keyof EventPayloads];

interface PluginIds {
  plugin_id: number; yinz_pid: number; initial_cwd: string; client_id: number;
  hostname: string; host_id: string;
  /** Maximum session-name bytes for the host's socket directory; absent on older hosts. */
  max_session_name_bytes?: number | null;
  /** Sent to bundled SDK plugins only; see "Compatibility on typed reads". */
  session_incarnation?: { id: string; legacy_session?: string | null } | null;
}

interface PipeMessage {
  source: PipeSource;
  name: string;
  payload: string | null;
  args: Record<string, string>;
  is_private: boolean;
  pane_id: PaneId | null;
  call?: string;
}

type Integer = integer;

type Bytes = integer[];

type StringMap = Record<string, string>;

type Tagged<M> = { [K in keyof M]: { [P in K]: M[K] } }[keyof M];

// BEGIN generated CommandArgs
interface CommandArgs {
  AdoptOrphanedPane: { host_id: string; placement: Wire<"WarpPlacement"> };
  AgentControl: { id: string; request: string };
  AgentView: { id: string; request: string };
  ArrangePanes: Wire<"PaneTree">;
  BlockCliPipeInput: string;
  BreakPanesToNewTab: [Wire<"PaneId">[], string | null, boolean];
  BreakPanesToTabWithId: [Wire<"PaneId">[], Integer, boolean];
  BreakPanesToTabWithIndex: [Wire<"PaneId">[], Integer, boolean];
  CallCommand: { id: string; name: string; payload?: string | null };
  CancelPluginTest: string;
  CancelWebRequest: string;
  ChangeFloatingPanesCoordinates: [Wire<"PaneId">, Wire<"FloatingPaneCoordinates">][];
  ChangeHostFolder: string;
  ChangeOverlayCoordinates: { override_user_placement: boolean; placements: [Wire<"PaneId">, Wire<"FloatingPaneCoordinates">][] };
  CheckPlugin: { mode: "Syntax" | "Semantic" | "Format" | "Prepare"; name: string; source: string };
  ClearKeyPressesIntercepts: undefined;
  ClearPaneHighlights: Wire<"PaneId">;
  ClearScreen: undefined;
  ClearScreenForPaneId: Wire<"PaneId">;
  CliPipeOutput: [string, string];
  CloseFocus: undefined;
  CloseFocusedTab: undefined;
  CloseMultiplePanes: Wire<"PaneId">[];
  ClosePluginPane: Integer;
  CloseSelf: undefined;
  CloseTabWithId: Integer;
  CloseTabWithIndex: Integer;
  CloseTerminalPane: Integer;
  CommandPalette: Wire<"PaletteCommand">;
  CopyToClipboard: string;
  CreateMultipane: Wire<"CreateMultipane">;
  CurrentSessionLastSavedTime: undefined;
  DataApply: { mutations: Wire<"Mutation">[]; namespace: string | null };
  DataCatalog: { namespace: string | null };
  DataCount: { request: Wire<"FetchRequest"> };
  DataDefineEntity: { allow_destructive: boolean; def: Wire<"CommandEntityDef">; namespace: string | null }; // SDK EntityDef
  DataFetch: { request: Wire<"FetchRequest"> };
  DataUnwatch: { watch_id: Integer };
  DataWatch: { mode: Wire<"WatchMode">; request: Wire<"FetchRequest"> };
  DeleteAllDeadSessions: undefined;
  DeleteAllDeadSessionsAndReply: undefined;
  DeleteConfirmedSession: [string, string];
  DeleteDeadSession: string;
  DeleteDeadSessionAndReply: string;
  DeleteLayout: { layout_name: string };
  Detach: undefined;
  DisconnectConfirmedClients: Integer[];
  DisconnectOtherClients: undefined;
  DumpLayout: string;
  DumpSessionLayout: { tab_index: Integer | null };
  EditConfiguration: Wire<"ConfigurationEdit">;
  EditLayout: { context: Record<string, string>; layout_name: string };
  EditScrollback: undefined;
  EditScrollbackForPaneWithId: Wire<"PaneId">;
  EmbedMultiplePanes: Wire<"PaneId">[];
  ExecCmd: string[];
  FloatMultiplePanes: Wire<"PaneId">[];
  FocusHostSession: undefined;
  FocusLastPane: undefined;
  FocusNextPane: undefined;
  FocusOrCreateTab: string;
  FocusPluginPane: [Integer, boolean, boolean];
  FocusPreviousPane: undefined;
  FocusTerminalPane: [Integer, boolean, boolean];
  FsCreateDir: { all: boolean; path: string };
  FsList: { path: string };
  FsMetadata: { follow_symlinks: boolean; path: string };
  FsRead: { max_bytes: Integer | null; offset: Integer | null; path: string };
  FsRemove: { path: string; recursive: boolean };
  FsRename: { from: string; to: string };
  FsWrite: { append: boolean; contents: CompactBytes; create_dirs: boolean; path: string };
  GenerateRandomName: undefined;
  GetAgentProviders: undefined;
  GetCellPixelSize: undefined;
  GetClientTimezone: { client_id?: Integer };
  /** Returns the current InspectConfiguration revision without the snapshot. */
  GetConfigurationRevision: undefined;
  GetDisconnectTargets: undefined;
  GetFocusedPaneInfo: undefined;
  GetHttpSections: undefined;
  GetLayoutDir: undefined;
  GetLocalTime: { epoch_ms: Integer };
  GetLocalUtcOffset: { client_id?: Integer; epoch_ms: Integer; timezone?: string };
  GetPaneCwd: { pane_id: Wire<"PaneId"> };
  GetPaneGitProbe: { cwd: string; pane_id: Wire<"PaneId">; refresh_token: string | null };
  GetPaneInfo: Wire<"PaneId">;
  GetPanePid: { pane_id: Wire<"PaneId"> };
  GetPaneRunningCommand: { pane_id: Wire<"PaneId"> };
  GetPaneScrollback: { get_full_scrollback: boolean; pane_id: Wire<"PaneId"> };
  GetPluginAliasConfiguration: string;
  GetPluginIds: undefined;
  GetPluginIdsForUrl: string;
  GetPluginIdsForUrlWithConfiguration: { configuration: Record<string, string>; url: string };
  GetPluginInfo: Integer | null;
  GetProjectProviders: undefined;
  GetSavedGeneration: string;
  GetSessionEnvironmentVariables: undefined;
  GetSessionInventory: string;
  GetSessionList: undefined;
  GetSessionRun: string;
  GetTabInfo: Integer;
  GetUserPluginDir: undefined;
  GetYinzVersion: undefined;
  GoToNextTab: undefined;
  GoToPreviousTab: undefined;
  GoToTab: Integer;
  GoToTabName: string;
  GoToTabWithId: Integer;
  GrantPluginPermissions: { permissions: Wire<"PermissionType">[]; plugin_url: string }; // SDK Permission
  GroupAndUngroupPanes: [Wire<"PaneId">[], Wire<"PaneId">[], boolean];
  HideFloatingPanes: { tab_id: Integer | null };
  HidePaneWithId: Wire<"PaneId">;
  HideSelf: undefined;
  HighlightAndUnhighlightPanes: [Wire<"PaneId">[], Wire<"PaneId">[]];
  /** Web interface commands for the configured web plugin; see "Web interface commands". */
  HttpAssets: { directory: string; prefix: string };
  HttpPublish: { body: string; content_type: string; path: string };
  HttpRespond: { request_id: Integer; response: string };
  /** Adds a section to the builtin web app; see "Web interface commands". */
  HttpSection: { directory: string; id: string; label: string; module: string };
  /** Pass a theme name to load its fields; null returns searchable theme names. */
  InspectConfiguration: string | null;
  InterceptKeyPresses: undefined;
  KillConfirmedSessions: [string, string][];
  KillSessions: string[];
  KillSessionsAndReply: string[];
  ListClients: undefined;
  ListNotifications: undefined;
  ListOrphanedPanes: undefined;
  LoadNewPlugin: { config: Record<string, string>; cwd?: string; load_in_background: boolean; skip_plugin_cache: boolean; url: string };
  MessageToPlugin: Wire<"MessageToPlugin">;
  MoveFocus: "Left" | "Right" | "Up" | "Down";
  MoveFocusOrTab: "Left" | "Right" | "Up" | "Down";
  MovePane: undefined;
  MovePaneWithDirection: "Left" | "Right" | "Up" | "Down";
  MovePaneWithPaneId: Wire<"PaneId">;
  MovePaneWithPaneIdInDirection: [Wire<"PaneId">, "Left" | "Right" | "Up" | "Down"];
  NewPane: undefined;
  NewTab: { cwd: string | null; name: string | null };
  NewTabUnfocused: { cwd: string | null; name: string | null };
  NewTabsWithLayout: string;
  NewTabsWithLayoutInfo: Wire<"LayoutInfo">;
  NewTiledPaneInTab: { tab_id: Integer };
  NextSwapLayout: undefined;
  Notify: [string, Wire<"PaneId"> | null, Wire<"NotifyClick"> | null];
  OpenCommandPane: [Wire<"CommandToRun">, Record<string, string>];
  OpenCommandPaneBackground: [Wire<"CommandToRun">, Record<string, string>];
  OpenCommandPaneFloating: [Wire<"CommandToRun">, Wire<"FloatingPaneCoordinates"> | null, Record<string, string>];
  OpenCommandPaneFloatingNearPlugin: [Wire<"CommandToRun">, Wire<"FloatingPaneCoordinates"> | null, Record<string, string>];
  OpenCommandPaneInGitCheckoutNearPlugin: [Wire<"CommandToRun">, string, Wire<"GitCheckout">];
  OpenCommandPaneInNewTab: [Wire<"CommandToRun">, Record<string, string>];
  OpenCommandPaneInPlace: [Wire<"CommandToRun">, Record<string, string>];
  OpenCommandPaneInPlaceOfPaneId: [Wire<"PaneId">, Wire<"CommandToRun">, boolean, Record<string, string>];
  OpenCommandPaneInPlaceOfPlugin: [Wire<"CommandToRun">, boolean, Record<string, string>];
  OpenCommandPaneNearPlugin: [Wire<"CommandToRun">, Record<string, string>];
  OpenCommandPaneOverlay: [Wire<"CommandToRun">, Wire<"OverlayPlacement">, Record<string, string>];
  OpenEditPaneInPlaceOfPaneId: [Wire<"PaneId">, Wire<"FileToOpen">, boolean, Record<string, string>];
  OpenEditorPaneInNewTab: [Wire<"FileToOpen">, Record<string, string>];
  OpenFile: [Wire<"FileToOpen">, Record<string, string>];
  OpenFileFloating: [Wire<"FileToOpen">, Wire<"FloatingPaneCoordinates"> | null, Record<string, string>];
  OpenFileFloatingNearPlugin: [Wire<"FileToOpen">, Wire<"FloatingPaneCoordinates"> | null, Record<string, string>];
  OpenFileInPlace: [Wire<"FileToOpen">, Record<string, string>];
  OpenFileInPlaceOfPlugin: [Wire<"FileToOpen">, boolean, Record<string, string>];
  OpenFileNearPlugin: [Wire<"FileToOpen">, Record<string, string>];
  OpenPluginPaneFloating: { configuration: Record<string, string>; context: Record<string, string>; floating_pane_coordinates: Wire<"FloatingPaneCoordinates"> | null; plugin_url: string };
  OpenPluginPaneInNewTab: { configuration: Record<string, string>; context: Record<string, string>; plugin_url: string };
  OpenPluginPaneInPlaceOfPaneId: { configuration: Record<string, string>; context: Record<string, string>; pane_id: Wire<"PaneId">; plugin_url: string };
  OpenTerminal: Wire<"FileToOpen">;
  OpenTerminalFloating: [Wire<"FileToOpen">, Wire<"FloatingPaneCoordinates"> | null];
  OpenTerminalFloatingNearPlugin: [Wire<"FileToOpen">, Wire<"FloatingPaneCoordinates"> | null];
  OpenTerminalInPlace: Wire<"FileToOpen">;
  OpenTerminalInPlaceOfPlugin: [Wire<"FileToOpen">, boolean];
  OpenTerminalNearPlugin: Wire<"FileToOpen">;
  OpenTerminalPaneInPlaceOfPaneId: [Wire<"PaneId">, Wire<"FileToOpen">, boolean];
  OpenUrl: string;
  OverrideLayout: [Wire<"LayoutInfo">, boolean, boolean, boolean, Record<string, string>];
  PageScrollDown: undefined;
  PageScrollDownInPaneId: Wire<"PaneId">;
  PageScrollUp: undefined;
  PageScrollUpInPaneId: Wire<"PaneId">;
  PaneTabs: Wire<"PaneTabsCommand">;
  ParseLayout: string;
  Pick: Wire<"PickCommand">;
  PostMessageTo: Wire<"PluginMessage">;
  PostMessageToPlugin: Wire<"PluginMessage">;
  PreviousSwapLayout: undefined;
  ProjectConfigRead: { directory: string };
  ProjectConfigWrite: { directory: string; expected: string | null; source: string };
  PublishProjectLocations: JsonValue;
  QuitYinz: undefined;
  ReadPluginLog: { lines: Integer; name: string };
  RebindKeys: { keys_to_rebind: [Wire<"InputMode">, Wire<"KeyWithModifier">, Wire<"Action">[]][]; keys_to_unbind: [Wire<"InputMode">, Wire<"KeyWithModifier">][]; write_config_to_disk: boolean };
  RebindKeysGuarded: { expected: Wire<"ExpectedBindings">; keys_to_rebind: [Wire<"InputMode">, Wire<"KeyWithModifier">, Wire<"Action">[]][]; keys_to_unbind: [Wire<"InputMode">, Wire<"KeyWithModifier">][]; write_config_to_disk: boolean };
  Reconfigure: [string, boolean];
  RegisterAgentProvider: Wire<"AgentProvider">;
  RegisterDefaultKeybindings: string;
  RegisterProjectProvider: Wire<"ProjectProvider">;
  ReloadPlugin: Integer;
  ReloadPluginByUrl: string;
  RemovePaneMetadata: [Wire<"PaneId">, string];
  RenameLayout: { new_layout_name: string; old_layout_name: string };
  RenamePluginPane: [Integer, string];
  RenameSession: string;
  RenameTab: [Integer, string];
  RenameTabWithId: [Integer, string];
  RenameTerminalPane: [Integer, string];
  ReplaceMultipaneChild: Wire<"ReplaceMultipaneChild">;
  ReplacePaneWithExistingPane: [Wire<"PaneId">, Wire<"PaneId">, boolean];
  ReplyToCall: { call: string; result: Wire<"Result_of_string_or_string"> };
  ReportPanic: string;
  RequestPluginPermissions: Wire<"PermissionType">[]; // SDK Permission
  RerunCommandPane: Integer;
  Resize: "Increase" | "Decrease";
  ResizePaneIdWithDirection: [Wire<"ResizeStrategy">, Wire<"PaneId">];
  ResizeWithDirection: Wire<"ResizeStrategy">;
  ResolveNotification: { decision: Wire<"NotificationDecision">; id: Integer };
  ResolveProject: { directory: string };
  RestartAgentPane: { context: Record<string, string>; pane_id: Wire<"PaneId">; prompt: string | null; session: "resume" | "fresh" };
  RevealPaneWithId: [Wire<"PaneId">, string | null];
  RunAction: [Wire<"RunAction">, Record<string, string>]; // SDK Action
  RunCommand: [string[], Record<string, string>, string, Record<string, string>, Integer | null, boolean | null];
  RunCommandInPane: { command: Wire<"CommandToRun">; context: Record<string, string>; keep_scrollback: boolean; pane_id: Wire<"PaneId"> };
  SaveLayout: { layout_kdl: string; layout_name: string; overwrite: boolean };
  SaveSession: undefined;
  ScanHostFolder: string;
  ScrollDown: undefined;
  ScrollDownInPaneId: Wire<"PaneId">;
  ScrollToBottom: undefined;
  ScrollToBottomInPaneId: Wire<"PaneId">;
  ScrollToTop: undefined;
  ScrollToTopInPaneId: Wire<"PaneId">;
  ScrollUp: undefined;
  ScrollUpInPaneId: Wire<"PaneId">;
  SendSigintToPaneId: Wire<"PaneId">;
  SendSigkillToPaneId: Wire<"PaneId">;
  SetCommands: Wire<"CommandInfo">[];
  SetContextMenu: { items: Wire<"CommandMenuItem">[]; request_id: Integer }; // SDK ContextMenuItem
  SetFloatingPanePinned: [Wire<"PaneId">, boolean];
  SetInputLayer: { layer: Wire<"InputLayer"> | null };
  SetPaneAgent: { agent: Wire<"AgentInfo"> | null; pane_id: Wire<"PaneId"> };
  SetPaneAgentActivity: { expected: Wire<"AgentInfo">; pane_id: Wire<"PaneId">; state: Wire<"AgentState"> };
  SetPaneAgentRun: { pane_id: Wire<"PaneId">; run_id: string | null };
  SetPaneBorderless: [Wire<"PaneId">, boolean];
  SetPaneCloseGuard: { pane_id: Integer; reason: string | null };
  SetPaneColor: [Wire<"PaneId">, string | null, string | null];
  SetPaneFrameStyle: "full" | "titles" | "none";
  SetPaneMetadata: [Wire<"PaneId">, string, JsonValue];
  SetPaneRegexHighlights: [Wire<"PaneId">, Wire<"RegexHighlight">[]];
  SetPaneSubtitle: { pane_id: Wire<"PaneId">; subtitle: string | null };
  SetPaneTitlePrefix: { pane_id: Wire<"PaneId">; prefix: string | null };
  SetProjectContext: [string[], [Wire<"PaneId">, string][], Record<string, string>];
  SetQuitNotice: { guard: boolean; notice: string | null };
  SetSelectable: boolean;
  SetSelfMouseSelectionSupport: boolean;
  SetTabProjects: Record<DecimalKey, string>;
  SetTimeout: number;
  ShowCursor: [Integer, Integer] | null;
  ShowFloatingPanes: { tab_id: Integer | null };
  ShowPaneWithId: [Wire<"PaneId">, boolean, boolean];
  ShowSelf: boolean;
  SpawnAgent: { context: Record<string, string>; cwd: string | null; name: string | null; source_directory: string | null; spec: Wire<"AgentSpawnSpec">; start_suppressed: boolean };
  StackPanes: Wire<"PaneId">[];
  StartOrReloadPlugin: string;
  Subscribe: Wire<"EventType">[];
  SubscribePaneOutput: Record<string, string> | null;
  SwitchSession: Wire<"ConnectToSession">;
  SwitchSessionDestination: Wire<"SwitchRequest">; // SDK SessionSwitchRequest
  SwitchTabTo: Integer;
  SwitchTabToId: Integer;
  SwitchToMode: Wire<"InputMode">;
  TestPlugin: { name: string; options: Wire<"PluginTestOptions">; request_id: string };
  ToggleActiveTabSync: undefined;
  ToggleFloatingPanes: { tab_id: Integer | null };
  ToggleFocusFullscreen: undefined;
  ToggleFocusNoUiFullscreen: undefined;
  TogglePaneBorderless: Wire<"PaneId">;
  TogglePaneEmbedOrEject: undefined;
  TogglePaneEmbedOrEjectForPaneId: Wire<"PaneId">;
  TogglePaneFrames: undefined;
  TogglePaneIdFullscreen: Wire<"PaneId">;
  ToggleTab: undefined;
  UnblockCliPipeInput: string;
  UndoRenamePane: undefined;
  UndoRenameTab: undefined;
  Unsubscribe: Wire<"EventType">[];
  UpdateMultipane: Wire<"UpdateMultipane">;
  UpdateYinz: undefined;
  UpdateYinzFromSource: undefined;
  UpdateYinzPrerelease: undefined;
  ValidateProjectMatch: JsonValue;
  WarpPaneFromSession: { from_session: string; pane_id: Wire<"PaneId">; placement: Wire<"WarpPlacement"> };
  WarpPaneToSession: { pane_id: Wire<"PaneId">; placement: Wire<"WarpPlacement">; to_session: string };
  WarpTabFromSession: { from_session: string; tab_id: Integer };
  WarpTabToSession: { tab_id: Integer; to_session: string };
  WatchFilesystem: undefined;
  WebRequest: [string, "Get" | "Post" | "Put" | "Delete" | "Patch", Record<string, string>, CompactBytes, Record<string, string>, string | null, string | null];
  Write: CompactBytes;
  WriteChars: string;
  WriteCharsToPaneId: [string, Wire<"PaneId">];
  WriteToPaneId: [CompactBytes, Wire<"PaneId">];
  YinzUpdateStatus: undefined;
}
// END generated CommandArgs

// BEGIN generated CommandReplies
interface CommandReplies {
  AdoptOrphanedPane: string;
  AgentControl: null;
  AgentView: null;
  ArrangePanes: null;
  BlockCliPipeInput: null;
  BreakPanesToNewTab: Integer | null;
  BreakPanesToTabWithId: Integer | null;
  BreakPanesToTabWithIndex: Integer | null;
  CallCommand: null;
  CancelPluginTest: null;
  CancelWebRequest: null;
  ChangeFloatingPanesCoordinates: null;
  ChangeHostFolder: null;
  ChangeOverlayCoordinates: null;
  CheckPlugin: Wire<"PluginCheckReport">;
  ClearKeyPressesIntercepts: null;
  ClearPaneHighlights: null;
  ClearScreen: null;
  ClearScreenForPaneId: null;
  CliPipeOutput: null;
  CloseFocus: null;
  CloseFocusedTab: null;
  CloseMultiplePanes: null;
  ClosePluginPane: null;
  CloseSelf: null;
  CloseTabWithId: null;
  CloseTabWithIndex: null;
  CloseTerminalPane: null;
  CommandPalette: null;
  CopyToClipboard: null;
  CreateMultipane: MultipaneInfo | null; // Wire<"ReplyNullableMultipane">
  CurrentSessionLastSavedTime: Integer | null;
  DataApply: Wire<"ApplyReport">;
  DataCatalog: Wire<"DataEntityInfo">[];
  DataCount: Integer;
  DataDefineEntity: Wire<"DataSchemaInfo">;
  DataFetch: Wire<"DataRows">;
  DataUnwatch: boolean;
  DataWatch: Wire<"DataWatchHandle">;
  DeleteAllDeadSessions: null;
  DeleteAllDeadSessionsAndReply: boolean;
  DeleteConfirmedSession: boolean;
  DeleteDeadSession: null;
  DeleteDeadSessionAndReply: boolean;
  DeleteLayout: boolean;
  Detach: null;
  DisconnectConfirmedClients: Integer[];
  DisconnectOtherClients: null;
  DumpLayout: string;
  DumpSessionLayout: { layout: string; metadata: Wire<"LayoutMetadata"> | null }; // Wire<"DumpSessionLayout">
  EditConfiguration: Wire<"ConfigurationSnapshot">;
  EditLayout: boolean;
  EditScrollback: null;
  EditScrollbackForPaneWithId: null;
  EmbedMultiplePanes: null;
  ExecCmd: null;
  FloatMultiplePanes: null;
  FocusHostSession: null;
  FocusLastPane: null;
  FocusNextPane: null;
  FocusOrCreateTab: Integer | null;
  FocusPluginPane: null;
  FocusPreviousPane: null;
  FocusTerminalPane: null;
  FsCreateDir: boolean;
  FsList: Wire<"FsEntry">[];
  FsMetadata: Wire<"FileMetadata"> | null;
  FsRead: CompactBytes;
  FsRemove: boolean;
  FsRename: boolean;
  FsWrite: boolean;
  GenerateRandomName: string;
  GetAgentProviders: AgentProvider[]; // Wire<"ReplyAgentProviders">
  GetCellPixelSize: { height: Integer; width: Integer } | null; // Wire<"ReplyCellPixelSize">
  GetClientTimezone: string | null;
  GetConfigurationRevision: string;
  GetDisconnectTargets: Integer[];
  GetFocusedPaneInfo: { pane_id: Wire<"PaneId">; tab_id: Integer }; // Wire<"FocusedPaneInfo">
  GetHttpSections: Wire<"WebSection">[];
  GetLayoutDir: string;
  GetLocalTime: string;
  GetLocalUtcOffset: Integer | null;
  GetPaneCwd: string;
  GetPaneGitProbe: Wire<"PaneGitProbe"> | null;
  GetPaneInfo: PaneInfo | null; // Wire<"ReplyPaneInfo">
  GetPanePid: Integer;
  GetPaneRunningCommand: string[];
  GetPaneScrollback: PaneContents | null; // Wire<"ReplyScrollback">
  GetPluginAliasConfiguration: Record<string, string>;
  GetPluginIds: Wire<"PluginIds">;
  GetPluginIdsForUrl: Integer[];
  GetPluginIdsForUrlWithConfiguration: Integer[];
  GetPluginInfo: Wire<"PluginInstanceInfo"> | null; // SDK PluginInfo
  GetProjectProviders: Wire<"ProjectProvider">[];
  GetSavedGeneration: string;
  GetSessionEnvironmentVariables: Record<string, string>;
  GetSessionInventory: Wire<"Inventory">; // SDK SessionInventory
  GetSessionList: SessionListSnapshot; // Wire<"ReplySessionList">
  GetSessionRun: string;
  GetTabInfo: TabInfo | null; // Wire<"ReplyTabInfo">
  GetUserPluginDir: string;
  GetYinzVersion: string;
  GoToNextTab: null;
  GoToPreviousTab: null;
  GoToTab: null;
  GoToTabName: null;
  GoToTabWithId: null;
  GrantPluginPermissions: null;
  GroupAndUngroupPanes: null;
  HideFloatingPanes: boolean;
  HidePaneWithId: null;
  HideSelf: null;
  HighlightAndUnhighlightPanes: null;
  HttpAssets: null;
  HttpPublish: null;
  HttpRespond: null;
  HttpSection: null;
  InspectConfiguration: Wire<"ConfigurationSnapshot">;
  InterceptKeyPresses: null;
  KillConfirmedSessions: boolean;
  KillSessions: null;
  KillSessionsAndReply: boolean;
  ListClients: null;
  ListNotifications: Wire<"NotificationInfo">[];
  ListOrphanedPanes: Wire<"OrphanedPane">[];
  LoadNewPlugin: null;
  MessageToPlugin: null;
  MoveFocus: null;
  MoveFocusOrTab: null;
  MovePane: null;
  MovePaneWithDirection: null;
  MovePaneWithPaneId: null;
  MovePaneWithPaneIdInDirection: null;
  NewPane: null;
  NewTab: Integer | null;
  NewTabUnfocused: Integer | null;
  NewTabsWithLayout: Integer[];
  NewTabsWithLayoutInfo: Integer[];
  NewTiledPaneInTab: { Terminal: Integer } | null;
  NextSwapLayout: null;
  Notify: null;
  OpenCommandPane: { Terminal: Integer } | null;
  OpenCommandPaneBackground: { Terminal: Integer } | null;
  OpenCommandPaneFloating: { Terminal: Integer } | null;
  OpenCommandPaneFloatingNearPlugin: { Terminal: Integer } | null;
  OpenCommandPaneInGitCheckoutNearPlugin: { Terminal: Integer };
  OpenCommandPaneInNewTab: Wire<"OpenPaneInNewTabResponse"> | null; // SDK PaneInNewTab
  OpenCommandPaneInPlace: { Terminal: Integer } | null;
  OpenCommandPaneInPlaceOfPaneId: { Terminal: Integer } | null;
  OpenCommandPaneInPlaceOfPlugin: { Terminal: Integer } | null;
  OpenCommandPaneNearPlugin: { Terminal: Integer } | null;
  OpenCommandPaneOverlay: { Terminal: Integer } | null;
  OpenEditPaneInPlaceOfPaneId: { Terminal: Integer } | null;
  OpenEditorPaneInNewTab: Wire<"OpenPaneInNewTabResponse">; // SDK PaneInNewTab
  OpenFile: { Terminal: Integer } | null;
  OpenFileFloating: { Terminal: Integer } | null;
  OpenFileFloatingNearPlugin: { Terminal: Integer } | null;
  OpenFileInPlace: { Terminal: Integer } | null;
  OpenFileInPlaceOfPlugin: { Terminal: Integer } | null;
  OpenFileNearPlugin: { Terminal: Integer } | null;
  OpenPluginPaneFloating: { Plugin: Integer } | null;
  OpenPluginPaneInNewTab: Wire<"OpenPaneInNewTabResponse">; // SDK PaneInNewTab
  OpenPluginPaneInPlaceOfPaneId: { Plugin: Integer };
  OpenTerminal: { Terminal: Integer } | null;
  OpenTerminalFloating: { Terminal: Integer } | null;
  OpenTerminalFloatingNearPlugin: { Terminal: Integer } | null;
  OpenTerminalInPlace: { Terminal: Integer } | null;
  OpenTerminalInPlaceOfPlugin: { Terminal: Integer } | null;
  OpenTerminalNearPlugin: { Terminal: Integer } | null;
  OpenTerminalPaneInPlaceOfPaneId: { Terminal: Integer } | null;
  OpenUrl: null;
  OverrideLayout: null;
  PageScrollDown: null;
  PageScrollDownInPaneId: null;
  PageScrollUp: null;
  PageScrollUpInPaneId: null;
  PaneTabs: Wire<"PaneTabsInfo"> | null;
  ParseLayout: Wire<"LayoutMetadata">;
  Pick: { cwd: string; options: Wire<"PickOptions"> } | null; // Wire<"ReplyPick">
  PostMessageTo: null;
  PostMessageToPlugin: null;
  PreviousSwapLayout: null;
  ProjectConfigRead: Wire<"ProjectConfigSnapshot">;
  ProjectConfigWrite: Wire<"ProjectConfigSnapshot">;
  PublishProjectLocations: null;
  QuitYinz: null;
  ReadPluginLog: string;
  RebindKeys: null;
  RebindKeysGuarded: Wire<"RebindOutcome">;
  Reconfigure: null;
  RegisterAgentProvider: AgentProvider[]; // Wire<"ReplyAgentProviders">
  RegisterDefaultKeybindings: null;
  RegisterProjectProvider: Wire<"ProjectProvider">[];
  ReloadPlugin: null;
  ReloadPluginByUrl: null;
  RemovePaneMetadata: boolean;
  RenameLayout: boolean;
  RenamePluginPane: null;
  RenameSession: null;
  RenameTab: null;
  RenameTabWithId: null;
  RenameTerminalPane: null;
  ReplaceMultipaneChild: MultipaneInfo | null; // Wire<"ReplyNullableMultipane">
  ReplacePaneWithExistingPane: null;
  ReplyToCall: null;
  ReportPanic: null;
  RequestPluginPermissions: null;
  RerunCommandPane: null;
  Resize: null;
  ResizePaneIdWithDirection: null;
  ResizeWithDirection: null;
  ResolveNotification: null;
  ResolveProject: ResolvedProject | null; // Wire<"ReplyResolvedProject">
  RestartAgentPane: { command: [string, ...string[]]; pane_id: { Terminal: Integer }; session_id: string | null };
  RevealPaneWithId: null;
  RunAction: null;
  RunCommand: null;
  RunCommandInPane: null;
  SaveLayout: boolean;
  SaveSession: boolean;
  ScanHostFolder: null;
  ScrollDown: null;
  ScrollDownInPaneId: null;
  ScrollToBottom: null;
  ScrollToBottomInPaneId: null;
  ScrollToTop: null;
  ScrollToTopInPaneId: null;
  ScrollUp: null;
  ScrollUpInPaneId: null;
  SendSigintToPaneId: null;
  SendSigkillToPaneId: null;
  SetCommands: null;
  SetContextMenu: null;
  SetFloatingPanePinned: null;
  SetInputLayer: null;
  SetPaneAgent: null;
  SetPaneAgentActivity: null;
  SetPaneAgentRun: null;
  SetPaneBorderless: null;
  SetPaneCloseGuard: null;
  SetPaneColor: null;
  SetPaneFrameStyle: null;
  SetPaneMetadata: boolean;
  SetPaneRegexHighlights: null;
  SetPaneSubtitle: null;
  SetPaneTitlePrefix: null;
  SetProjectContext: null;
  SetQuitNotice: null;
  SetSelectable: null;
  SetSelfMouseSelectionSupport: null;
  SetTabProjects: null;
  SetTimeout: null;
  ShowCursor: null;
  ShowFloatingPanes: boolean;
  ShowPaneWithId: null;
  ShowSelf: null;
  SpawnAgent: { branch: string | null; cwd: string | null; pane_id: { Terminal: Integer } };
  StackPanes: null;
  StartOrReloadPlugin: null;
  Subscribe: null;
  SubscribePaneOutput: null;
  SwitchSession: null;
  SwitchSessionDestination: Wire<"ClientReply">; // SDK SessionSwitchReply
  SwitchTabTo: null;
  SwitchTabToId: null;
  SwitchToMode: null;
  TestPlugin: null;
  ToggleActiveTabSync: null;
  ToggleFloatingPanes: null;
  ToggleFocusFullscreen: null;
  ToggleFocusNoUiFullscreen: null;
  TogglePaneBorderless: null;
  TogglePaneEmbedOrEject: null;
  TogglePaneEmbedOrEjectForPaneId: null;
  TogglePaneFrames: null;
  TogglePaneIdFullscreen: null;
  ToggleTab: null;
  UnblockCliPipeInput: null;
  UndoRenamePane: null;
  UndoRenameTab: null;
  Unsubscribe: null;
  UpdateMultipane: MultipaneInfo; // Wire<"ReplyMultipane">
  UpdateYinz: null;
  UpdateYinzFromSource: null;
  UpdateYinzPrerelease: null;
  ValidateProjectMatch: Wire<"ValidatedProjectMatch">;
  WarpPaneFromSession: string;
  WarpPaneToSession: string;
  WarpTabFromSession: string;
  WarpTabToSession: string;
  WatchFilesystem: null;
  WebRequest: null;
  Write: null;
  WriteChars: null;
  WriteCharsToPaneId: null;
  WriteToPaneId: null;
  YinzUpdateStatus: null;
}
// END generated CommandReplies

type Direction = 'Left' | 'Right' | 'Up' | 'Down';

type Resize = 'Increase' | 'Decrease';

type PaneFrameStyle = 'full' | 'titles' | 'none';

type InputMode = 'Normal' | 'Locked' | 'Resize' | 'Pane' | 'Tab' | 'Scroll' | 'EnterSearch' | 'Search' | 'RenameTab' | 'RenamePane' | 'Session' | 'Move' | 'Prompt' | 'Tmux' | 'Agent' | 'Select' | 'Notifications';

type KeyModifier = 'Ctrl' | 'Alt' | 'Shift' | 'Super';

type BareKey = 'PageDown' | 'PageUp' | 'Left' | 'Down' | 'Up' | 'Right' | 'Home' | 'End' | 'Backspace' | 'Delete' | 'Insert' | 'Tab' | 'Esc' | 'Enter' | 'CapsLock' | 'ScrollLock' | 'NumLock' | 'PrintScreen' | 'Pause' | 'Menu' | {F: number} | {Char: string};

interface KeyWithModifier {bare_key: BareKey; key_modifiers: KeyModifier[];}

type Mouse = Tagged<{ScrollUp: Integer; ScrollDown: Integer; ScrollLeft: Integer; ScrollRight: Integer; LeftClick: [Integer, Integer]; RightClick: [Integer, Integer]; Hold: [Integer, Integer]; Release: [Integer, Integer]; Hover: [Integer, Integer]}>;

type HttpVerb = 'Get' | 'Post' | 'Put' | 'Delete' | 'Patch';

type PercentOrFixed = {Percent: Integer} | {Fixed: Integer};

interface FloatingPaneCoordinates {x: PercentOrFixed | null; y: PercentOrFixed | null; width: PercentOrFixed | null; height: PercentOrFixed | null; pinned: boolean | null; borderless: boolean | null;}

interface OverlayPlacement {kind: 'Dismissible' | 'Modal'; coordinates?: FloatingPaneCoordinates | null; /** Below 100 opts into global background_opacity; the percentage does not override it. 100 or omitted means opaque. */ background_opacity?: number | null;}

interface ResizeStrategy {resize: Resize; direction: Direction | null; invert_on_boundaries: boolean;}

type PaneTarget = 'Local' | {Ssh: {host: string}} | {Bubblewrap: {root: string}};

interface CommandToRun {path?: string; args?: string[]; cwd?: string | null; target?: PaneTarget | null; remote_host?: string | null; remote_default_shell?: boolean;}

interface FileToOpen {path?: string; line_number?: Integer | null; cwd?: string | null;}

interface PluginMessage {name?: string; payload?: string; worker_name?: string | null;}

interface NotifyClick {message: string; payload: string;}

interface NewPluginArgs {should_float: boolean | null; pane_id_to_replace: PaneId | null; pane_title: string | null; cwd: string | null; skip_cache: boolean; should_focus: boolean | null;}

interface MessageToPlugin {plugin_url: string | null; destination_plugin_id: number | null; plugin_config: StringMap; message_name: string; message_payload: string | null; message_args: StringMap; new_plugin_args: NewPluginArgs | null; floating_pane_coordinates: FloatingPaneCoordinates | null;}

interface ConnectToSession {
  name: string | null; tab_position: number | null; pane_id?: [number, boolean] | null; layout: LayoutInfo | null; cwd: string | null;
  // TabInfo.incarnation of the tab the choice was listed under. See "Confirmed session switches".
  tab_incarnation?: string | null;
}

type GitCheckout = 'Current' | {NewBranch: {branch: string; base: string}} | {NewWorktree: {branch: string; base: string; path: string}};

interface ResolvedProject {identity: string; name: string; root: string;}
interface ProjectProvider {id: string; priority: number; plugin_id: number; generation: Integer;}
interface ValidatedProjectMatch {root: string; provider_identity: string; display_name: string; branch?: string;}

type LayoutInfo = {BuiltIn: string} | {File: [string, LayoutMetadata]} | {Stringified: string};

interface LayoutMetadata {tabs: TabMetadata[]; creation_time: string; update_time: string;}

interface TabMetadata {panes: PaneMetadata[]; name: string | null;}

interface PaneMetadata {name: string | null; is_plugin: boolean; is_builtin_plugin: boolean;}

interface LayoutDiagnostic {error_message: string; offset: Integer | null; len: Integer | null; help_message: string | null;}

type LayoutParsingError = 'SyntaxError' | {KdlError: {kdl_error: LayoutDiagnostic; file_name: string; source_code: string}};

interface LayoutWithError {layout_name: string; error: LayoutParsingError;}

interface FileMetadata {is_dir: boolean; is_file: boolean; is_symlink: boolean; len: Integer;}

interface FsEntry {path: string; metadata: FileMetadata | null;}

interface Position {line: Integer; column: Integer;}

type CellCoordinates = [Integer, Integer];

interface PaneContents {lines_above_viewport: string[]; lines_below_viewport: string[]; viewport: string[]; selected_text: {start: Position; end: Position} | null; cursor: CellCoordinates | null; last_output_ms_ago: Integer | null; is_scrolled: boolean;}

type PaneTabsId = number;

interface PaneTabDescriptor { metadata?: Record<string, JsonValue>; label: string; location: string; configuration: StringMap; initial_cwd?: string | null; }

type PaneTabLoadState = "Unloaded" | "Loading" | "PermissionPending" | "Ready" | { Failed: string };

interface PaneTabInfo { descriptor: PaneTabDescriptor; plugin_id: number | null; terminal_id?: number | null; state: PaneTabLoadState; }

interface PaneTabsInfo { overlay_group?: boolean; id: PaneTabsId; pane_id: PaneId; tabs: PaneTabInfo[]; active: number; bar_focused: number[]; }

interface PaneTabsLayout { tabs: PaneTabDescriptor[]; active?: number; }

type PaneTabsCommand = { Mount: { pane_id: PaneId; layout: PaneTabsLayout; existing: number } }
  | { Select: { id: PaneTabsId; index: number } } | { Focus: { id: PaneTabsId; bar: boolean } }
  | { Retry: { id: PaneTabsId; index: number } } | { CloseChild: { id: PaneTabsId; index: number } }
  | { Close: { id: PaneTabsId } };

type MultipaneId = number;

interface MultipaneSplit { direction: "LeftRight" | "TopBottom"; ratio: number; /* 1–9999 basis points */ }

type MultipaneChild = { Existing: PaneId } | { Terminal: CommandToRun } | { Plugin: { url: string; configuration: StringMap } };

interface MultipaneInfo { id: MultipaneId; children: [PaneId, PaneId]; x: number; y: number; rows: number; columns: number; split: MultipaneSplit; }

interface CreateMultipane { children: [MultipaneChild, MultipaneChild]; placement: OverlayPlacement; split: MultipaneSplit; focus?: 0 | 1 | null; /** Fewest cells either half keeps along the split; the halves share evenly when two do not fit. Default 0. */ min_cells?: number; }

interface UpdateMultipane { id: MultipaneId; coordinates?: FloatingPaneCoordinates | null; split?: MultipaneSplit | null; override_user_placement: boolean; /** Below 100 opts into global background_opacity; the percentage does not override it. 100 means opaque; omitted preserves eligibility. */ background_opacity?: number | null; }

interface ReplaceMultipaneChild { id: MultipaneId; slot: 0 | 1; child: MultipaneChild; }

interface PaneInfo {
  metadata: Record<string, JsonValue>;
  pane_tabs?: PaneTabsInfo | null;
  multipane?: MultipaneInfo | null;
  id: number; is_plugin: boolean; is_focused: boolean; is_fullscreen: boolean; is_floating: boolean; is_suppressed: boolean; is_stack_list_member: boolean;
  display_title?: string | null;
  title: string; exited: boolean; exit_status: number | null; is_held: boolean; restart_error: string | null;
  process_serial?: Integer | null;
  last_agent_session_id?: string | null;
  program_status?: ProgramStatusView; last_hook_at_ms?: Integer | null;
  pane_x: Integer; pane_content_x: Integer; pane_y: Integer; pane_content_y: Integer;
  pane_rows: Integer; pane_content_rows: Integer; pane_columns: Integer; pane_content_columns: Integer;
  // Column and row, zero based. A shell with smaller text can have a grid larger than its pane.
  // This is then the cell in that whole grid, so it can lie outside pane_content_columns and
  // pane_content_rows. Each client sees its own part of the grid, which this does not account for.
  cursor_coordinates_in_pane: CellCoordinates | null; terminal_command: string | null; plugin_url: string | null;
  is_selectable: boolean; index_in_pane_group: Record<string, Integer>; default_fg: string | null; default_bg: string | null;
  cwd: string | null; host: string | null; target: PaneTarget; agent: AgentInfo | null;
  agent_settings?: { model: string | null; effort: string | null };
}

interface ProgramStatusView {records: ProgramStatusRecord[]; current: ProgramStatusRecord | null;}
interface ProgramStatusRecord {
  id: string | null; state: "Idle" | "Working" | "Done" | "Blocked" | "Error";
  kind: "Permission" | "Question" | "Auth" | null; progress: number | null;
  app: string | null; title: string | null; msg: string | null; updated_ms: Integer;
}

interface TabGroupInfo {id: number; name: string;}
interface TabInfo {
  group?: TabGroupInfo | null;
  // Zero-based focus order for this client in TabUpdate, oldest first. Absent for the
  // active tab, tabs outside the history, session metadata and older hosts.
  focus_history_rank?: Integer | null;
  position: number; name: string; active: boolean; panes_to_hide: Integer; is_fullscreen_active: boolean; is_sync_panes_active: boolean;
  are_floating_panes_visible: boolean; other_focused_clients: number[];
  // Each other focused client's multiplayer color slot (`player_<slot>`), 1 to 10, or null past
  // the tenth. Client ids are never reused and grow without bound, so color by slot, not by id.
  // Absent from an older host, whose ids are the slots.
  other_focused_client_slots?: (number | null)[];
  active_swap_layout_name: string | null; is_swap_layout_dirty: boolean;
  viewport_rows: Integer; viewport_columns: Integer; display_area_rows: Integer; display_area_columns: Integer;
  selectable_tiled_panes_count: Integer; selectable_floating_panes_count: Integer; tab_id: number;
  // Equal only while the same tab is open. A later tab can reuse tab_id but not this value.
  // It is not a durable ID. Absent from an older host and from metadata it saved.
  incarnation?: string | null;
  has_bell_notification: boolean; is_flashing_bell: boolean;
}

interface PaneManifest {panes: Record<string, PaneInfo[]>;}

interface Duration {secs: Integer; nanos: number;}

type Keybinds = [InputMode, [KeyWithModifier, Action[]][]][];

interface ModeInfo {
  mode: InputMode; base_mode: InputMode | null; keybinds: Keybinds; style: Style; capabilities: {arrow_fonts: boolean; kitty_graphics: boolean; kitty_keyboard?: boolean | null};
  session_name: string | null; editor: string | null; shell: string | null; currently_marking_pane_group: boolean | null;
  pane_frame_style: PaneFrameStyle | null; session_dimmed: boolean | null; session_ancestry: string[]; host_fullscreen: boolean | null;
  nested_ascend_keys: KeyWithModifier[]; session_ascended: boolean | null; nested_descend_keys: KeyWithModifier[];
  // Columns of this pane's top `rows` rows behind the rendering client's display cutout (a camera
  // notch), in the cells the pane has for that client: compact ones where its text is compact.
  // Present only where the cutout overlaps the pane's content. `start` and `end` are both 0 if nothing
  // is hidden: the rows are then a tall tab bar in a window without a notch.
  top_cutout?: {start: Integer; end: Integer; rows: Integer};
  // Whether the client reached the session over SSH. Absent means unknown, as for a client from an
  // older build. A `shared true` plugin gets an update for each client, so keep this by actor.
  over_ssh?: boolean;
  // Only for a client over SSH, and absent if the client did not say: whether its connection goes
  // through a QUIC tunnel (false is SSH alone), and whether it draws typed text before the session
  // shows it. Keep these by actor too.
  over_quic?: boolean;
  predictive_echo?: boolean;
}

interface SessionInfo {
  name: string; tabs: TabInfo[]; panes: PaneManifest; connected_clients: Integer; is_current_session: boolean;
  available_layouts: LayoutInfo[]; plugins: Record<string, {location: string; configuration: StringMap}>;
  tab_history: Record<string, number[]>; pane_history: Record<string, PaneId[]>; creation_time: Duration;
}

interface SessionListSnapshot {live_sessions: SessionInfo[]; resurrectable_sessions: [string, Duration][];}

interface PaneGitProbe {host: string; cwd: string; exit_code: number | null; metadata: Bytes; config: Bytes;}

interface OrphanedPane {host_id: string; session_name: string | null; command: string; cwd: string | null; child_pid: number | null; started_at_unix: Integer; exit_status: number | null; buffered_bytes: Integer;}

interface ClientInfo {client_id: number; pane_id: PaneId; running_command: string; is_current_client: boolean; timezone: string | null;}

type NotificationSource = "Toast" | "Osc9" | "Osc99" | "Osc777";

type NotificationDelivery = "Toast" | "Desktop" | "Both";

interface NotificationData {id: Integer; received_at_unix_ms: Integer; source: NotificationSource; pane_id: PaneId | null; plugin_id: Integer | null; title: string; body: string; delivery: NotificationDelivery;}

type NotificationDecision = "Pass" | "Suppress" | {Replace: {title?: string | null; body?: string | null; delivery?: NotificationDelivery | null}};

interface NotificationResolution {original: NotificationData; title: string; body: string; delivery: NotificationDelivery; suppressed: boolean; fallback_reason: string | null;}

interface NotificationInfo {id: Integer; message: string; received_at_unix_ms: Integer; outcome: NotificationResolution | null;}

interface PaneInNewTab {tab_id: number | null; pane_id: PaneId | null;}

type PaletteColor = {Rgb: [number, number, number]} | {EightBit: number};

interface StyleDeclaration {base: PaletteColor; background: PaletteColor; emphasis_0: PaletteColor; emphasis_1: PaletteColor; emphasis_2: PaletteColor; emphasis_3: PaletteColor;}

interface Style {colors: Styling; rounded_corners: boolean; hide_session_name: boolean;}

interface Styling {
  pane_surround: PaletteColor | null;
  text_unselected: StyleDeclaration; text_selected: StyleDeclaration; ribbon_unselected: StyleDeclaration; ribbon_selected: StyleDeclaration;
  table_title: StyleDeclaration; table_cell_unselected: StyleDeclaration; table_cell_selected: StyleDeclaration; list_unselected: StyleDeclaration; list_selected: StyleDeclaration;
  frame_unselected: StyleDeclaration | null; frame_selected: StyleDeclaration; frame_highlight: StyleDeclaration; exit_code_success: StyleDeclaration; exit_code_error: StyleDeclaration;
  multiplayer_user_colors: Record<`player_${1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10}`, PaletteColor>;
}

type HighlightStyle = 'None' | 'Emphasis0' | 'Emphasis1' | 'Emphasis2' | 'Emphasis3' | 'BackgroundEmphasis0' | 'BackgroundEmphasis1' | 'BackgroundEmphasis2' | 'BackgroundEmphasis3'
  | {CustomRgb: {fg: [number, number, number] | null; bg: [number, number, number] | null}} | {CustomIndex: {fg: number | null; bg: number | null}};

interface RegexHighlight {pattern: string; style: HighlightStyle; layer: 'Hint' | 'Tool' | 'ActionFeedback'; context: StringMap; on_hover: boolean; bold: boolean; italic: boolean; underline: boolean; tooltip_text: string | null;}

interface ContextMenuItem {id?: Integer | null; label?: string; shortcut?: string | null; actions?: Action[]; context?: StringMap; disabled?: boolean; separator?: boolean;}

interface ContextMenuContext {
  request_id: Integer; client_id: number; pane_id: PaneId; tab_position: number; click: [Integer, Integer]; click_in_pane: [Integer, Integer];
  on_frame: boolean; pane_title: string; pane_command: string | null; pane_exited: boolean; pane_exit_status: number | null; pane_is_held: boolean; pane_is_floating: boolean;
  selected_text: string | null; word_under_cursor: string | null; line_under_cursor: string | null;
  link: {plugin_id: number; pattern: string; matched: string; context: StringMap} | null; url: string | null; items: ContextMenuItem[];
}

type AgentState = 'Busy' | 'Waiting' | 'Idle' | 'Exited';

interface AgentInfo {kind: string; state: AgentState; source?: 'Spawned' | 'Registered' | 'Reported' | 'Detected'; detail?: string | null; waiting_on?: string | null; wait_reason?: 'question' | 'permission' | 'other' | null; wait_needs_a_person?: boolean; cwd?: string | null; session_id?: string | null; run_id?: string | null;}

interface AgentSpawnSpec {
  bubblewrap?: boolean;
  kind?: string | null; command?: string | null; args?: string[]; model?: string | null; effort?: string | null; prompt?: string | null;
  branch?: string | null; base?: string | null; worktree?: boolean | null; worktree_dir?: string | null; env?: StringMap; permission_mode?: string | null;
  resume?: string | null; hooks?: boolean | null; reuse?: boolean | null; reuse_prompt?: string | null; allow_outside_worktree?: boolean | null;
}

interface SpawnedAgent {pane_id: TerminalPaneId; branch: string | null; cwd: string | null;}

interface AgentEvent {pane_id: number; kind: string; hook: string; session_id: string | null; state: AgentState | null; detail: string | null; prompt: string | null; last_message: string | null; tool_name: string | null; cwd: string | null; raw: string;}

type HookPoint = 'agent_exit' | 'agent_start' | 'agent_waiting' | 'agent_idle' | 'pane_exit' | 'session_start' | 'context_menu' | 'notification';

type HookPayload = {pane_id: number; agent: AgentInfo; previous_state: AgentState | null; command: string | null}
  | {pane_id: number; exit_code: number | null; cwd: string | null; command: string | null; held: boolean}
  | {session_name: string; client_id: number}
  | AgentExitHookPayload;

// agent_exit re-entry uses the same string values as the initial configuration.
interface AgentExitHookPayload {
  agent_pane_id: string; agent_pane_title?: string; agent_exit_code?: string;
  agent_cwd: string; agent_command: string; agent_kind?: string; agent_target: string;
  agent_session_id?: string;
}

type WarpPlacement = 'NewTab' | 'FocusedTab' | 'Floating';




interface ProjectConfigSnapshot {root: string; source: string | null; config: ProjectConfig; error: string | null;}

// Plugin-owned nodes exclude agent_exit. See PLUGIN_SDK.md, "Per-project configuration".
// Duplicate top-level names are errors. A sections-only file retains default_branch = "main".
// Reads and writes return the same shape; source preserves the original KDL text.
// Rust readers decode sections omitted by older replies as empty and serialize it as {}.
interface ProjectConfig {default_branch: string | null; sections: Record<string, ConfigurationNode>;}

type SessionDestination = "CurrentServer" | "Local" | {Remote: string};
interface SessionInventoryEntry {destination: SessionDestination; name: string | null; status: string; current: boolean; saved: boolean;}
interface SessionBookmark {destination: SessionDestination; name: string; slot: number;}
interface SessionInventory {current_machine: SessionDestination; entries: SessionInventoryEntry[]; bookmarks?: SessionBookmark[]; current_server_only: boolean;}
interface SessionSwitchTarget {destination: SessionDestination; name: string; saved: boolean;}
type SessionSwitchRequest = {Prepare: {id: string; target: SessionSwitchTarget}} | {Status: string} | {Commit: string} | {Cancel: string}
  // Bundled plugins only
  | {NewRemote: {id: string; host: string; name: string | null}}
  | "ListBookmarks" | {RemoveBookmark: SessionBookmark}
  | {ManageBookmarks: {refresh: boolean}}
  | {AssignBookmark: {bookmark: SessionBookmark; expected: SessionBookmark | null}}
  | {MoveBookmark: {bookmark: SessionBookmark; slot: number; expected: SessionBookmark | null}};
type SessionSwitchReply = "Pending" | "Ready" | "Complete" | {Inventory: SessionInventory};

type DataValue = 'Null' | {Int: Integer} | {Real: number} | {Text: string} | {Bool: boolean} | {Blob: Bytes};

type AttrKind = 'Text' | 'Int' | 'Real' | 'Bool' | 'Blob' | 'Json';

interface AttrDef {name: string; kind: AttrKind; indexed: boolean; full_text: boolean; unique: boolean; required: boolean; default: DataValue | null;}

interface EntityDef {name: string; version: number; attrs: AttrDef[];}

type Pred = Tagged<{Eq: [string, DataValue]; Ne: [string, DataValue]; Gt: [string, DataValue]; Gte: [string, DataValue]; Lt: [string, DataValue]; Lte: [string, DataValue]; In: [string, DataValue[]]; IsNull: string; NotNull: string; Prefix: [string, string]; Contains: [string, string]; And: Pred[]; Or: Pred[]; Not: Pred}>;

interface FetchRequest {namespace: string | null; entity: string; filter: Pred | null; search: string | null; sort: [string, 'Asc' | 'Desc'][]; select: string[]; limit: number; offset: number; after_id: Integer | null;}

type Mutation = {Put: {entity: string; uid: string | null; values: [string, DataValue][]; expect_rev?: Integer | null}}
  | {Update: {entity: string; filter: Pred; values: [string, DataValue][]; expect_rev?: Integer | null}} | {Delete: {entity: string; filter: Pred}}
  | {AssertRows: {entity: string; filter: Pred; rows: [Integer, Integer][]}};

interface DataRows {columns: string[]; rows: DataValue[][]; truncated: boolean; next_cursor: Integer | null;}

interface DataSchemaInfo {namespace: string; entity: string; version: number; created: boolean; attrs_added: string[]; indexes_created: string[]; full_text_rebuilt: boolean;}

interface ApplyReport {rows_written: Integer; rows_deleted: Integer; ids: Integer[]; per_mutation: Integer[];}

type WatchMode = 'Rows' | 'Ids';

interface DataWatchHandle {watch_id: Integer; rows: DataRows;}

interface DataEntityInfo {namespace: string; owner_plugin: string; def: EntityDef;}

interface OriginatingPlugin {plugin_id: number; client_id: number; context: StringMap;}

interface RunCommandAction {
  cmd: string; args?: string[]; cwd?: string | null; direction?: Direction | null; hold_on_close?: boolean; hold_on_start?: boolean;
  originating_plugin?: OriginatingPlugin | null; use_terminal_title?: boolean; target?: PaneTarget; remote_default_shell?: boolean;
}

interface RunCommand extends Omit<RunCommandAction, 'cmd' | 'direction'> {command: string; require_cwd?: boolean;}

type GitRevision = {Branch: string} | {Tag: string} | {Commit: string};

interface GitPlugin {repo: string; entrypoint: string; revision: GitRevision | null;}

type RunPluginLocation = {File: string} | {Yinz: string} | {Git: GitPlugin};

interface RunPlugin { _allow_exec_host_cmd?: boolean; location: RunPluginLocation; configuration: StringMap; initial_cwd: string | null; relative_path?: string | null; declared_path?: string | null;}

type RunPluginOrAlias = {RunPlugin: RunPlugin} | {Alias: {name: string; configuration: StringMap | null; initial_cwd: string | null; run_plugin: RunPlugin | null}};

type Run = {plugin: RunPluginOrAlias} | {command: RunCommand} | {EditFile: [string, Integer | null, string | null]} | {Cwd: string};

interface TiledPaneLayout {
  tab_group?: TabGroupInfo | null; group_focused?: boolean;
  user_named?: boolean;
  children_split_direction: 'Horizontal' | 'Vertical'; name: string | null; children: TiledPaneLayout[]; split_size: PercentOrFixed | null;
  run: Run | null; borderless: boolean | null; focus: boolean | null; external_children_index: Integer | null;
  children_are_stacked: boolean; is_expanded_in_stack: boolean; exclude_from_sync: boolean | null; run_instructions_to_ignore: (Run | null)[];
  hide_floating_panes: boolean; pane_initial_contents: string | null; default_fg: string | null; default_bg: string | null;
}

interface FloatingPaneLayout extends FloatingPaneCoordinates {
  exclude_from_sync?: boolean;
  name: string | null; run: Run | null; focus: boolean | null; already_running: boolean; pane_initial_contents: string | null;
  logical_position: Integer | null; default_fg: string | null; default_bg: string | null;
}

type SwapTiledLayout = [Partial<Record<'NoConstraint', TiledPaneLayout>>, string | null];

type SwapFloatingLayout = [Partial<Record<'NoConstraint', FloatingPaneLayout[]>>, string | null];

interface TabLayoutInfo {tab_index: number; tab_name: string | null; tiled_layout: TiledPaneLayout; floating_layouts: FloatingPaneLayout[]; swap_tiled_layouts: SwapTiledLayout[] | null; swap_floating_layouts: SwapFloatingLayout[] | null;}

type CommandOrPlugin = {Command: RunCommandAction} | {Plugin: RunPluginOrAlias} | {File: FileToOpen};

type UnblockCondition = 'OnExitSuccess' | 'OnExitFailure' | 'OnAnyExit';

type NewPanePlacement = {NoPreference: {borderless: boolean | null}} | {Tiled: {direction: Direction | null; borderless: boolean | null}}
  | {Floating: FloatingPaneCoordinates | null} | {InPlace: {pane_id_to_replace: PaneId | null; close_replaced_pane: boolean; borderless: boolean | null}}
  | {Stacked: {pane_id_to_stack_under: PaneId | null; borderless: boolean | null}} | {Overlay: OverlayPlacement};

interface OpenFilePayload {path: string; line_number: Integer | null; cwd: string | null; originating_plugin: OriginatingPlugin | null;}

interface MouseEvent {event_type: 'Press' | 'Release' | 'Motion'; left: boolean; right: boolean; middle: boolean; wheel_up: boolean; wheel_down: boolean; wheel_left?: boolean; wheel_right?: boolean; shift: boolean; alt: boolean; ctrl: boolean; position: Position;}

interface HeldTerminal {command: RunCommand; first_run: boolean; exit_status: number | null;}

interface WarpedPane {held?: HeldTerminal | null;host_id: string; control_socket: string; title: string | null; contents: string | null; borderless: boolean; remote: {host: string; pane_token: string; received: Integer; cmd: RunCommand} | null; agent?: AgentInfo | null;}

interface WarpedTab {name: string | null; tiled_layout: TiledPaneLayout; floating_layout: FloatingPaneLayout[]; tiled_panes: WarpedPane[]; floating_panes: WarpedPane[]; hide_floating_panes: boolean;}

interface ActionPane {pane_id: PaneId;}

interface ActionTab {id: number;}

interface PaneLaunch {pane_name: string | null; near_current_pane: boolean; no_focus: boolean; tab_id: number | null;}

interface CommandPaneLaunch extends PaneLaunch {command: RunCommandAction | null;}

interface PluginPaneLaunch {plugin: RunPluginOrAlias; pane_name: string | null; skip_cache: boolean; no_focus: boolean; tab_id: number | null;}

interface ActionPipe {name: string | null; payload: string | null; args: StringMap | null; plugin: string | null; configuration: StringMap | null; launch_new: boolean; skip_cache: boolean; floating: boolean | null; in_place: boolean | null; cwd: string | null; pane_title: string | null;}

interface ActionPayloads {
  GoToTabInGroup: {index: number}; SwitchTabGroup: {id: number};
  RenameTabGroup: {id: number; name: string}; CloseTabGroup: {id: number};
  Write: {key_with_modifier: KeyWithModifier | null; bytes: Bytes; is_kitty_keyboard_protocol: boolean}; WriteChars: {chars: string};
  WriteToPaneId: ActionPane & {bytes: Bytes}; WriteCharsToPaneId: ActionPane & {chars: string}; Paste: {chars: string; pane_id: PaneId | null};
  SwitchToMode: {input_mode: InputMode}; SwitchModeForAllClients: {input_mode: InputMode}; Resize: {resize: Resize; direction: Direction | null};
  MoveFocus: {direction: Direction}; MoveFocusOrTab: {direction: Direction}; MovePane: {direction: Direction | null};
  DumpScreen: {file_path: string | null; include_scrollback: boolean; pane_id: PaneId | null; ansi: boolean}; EditScrollback: {ansi: boolean};
  ScrollUpAt: {position: Position}; ScrollDownAt: {position: Position}; MoveTextSelection: {direction: Direction}; PanPane: {direction: Direction}; MoveNotificationSelection: {direction: Direction}; SetPaneFrameStyle: PaneFrameStyle;
  NewPane: {direction: Direction | null; pane_name: string | null; start_suppressed: boolean};
  NewBlockingPane: CommandPaneLaunch & {placement: NewPanePlacement; unblock_condition: UnblockCondition | null};
  EditFile: {payload: OpenFilePayload; direction: Direction | null; floating: boolean; in_place: boolean; close_replaced_pane: boolean; start_suppressed: boolean; placement: NewPanePlacement; near_current_pane: boolean; no_focus: boolean; tab_id: number | null};
  NewFloatingPane: CommandPaneLaunch & {placement: NewPanePlacement}; NewTiledPane: CommandPaneLaunch & {direction: Direction | null; borderless: boolean | null};
  NewInPlacePane: CommandPaneLaunch & {pane_id_to_replace: PaneId | null; close_replaced_pane: boolean}; NewStackedPane: CommandPaneLaunch;
  ShowFloatingPanes: {tab_id: number | null}; HideFloatingPanes: {tab_id: number | null}; AreFloatingPanesVisible: {tab_id: number | null};
  PaneNameInput: {input: Bytes}; NewTab: {layout_source?: string | null; tiled_layout: TiledPaneLayout | null; floating_layouts: FloatingPaneLayout[]; swap_tiled_layouts: SwapTiledLayout[] | null; swap_floating_layouts: SwapFloatingLayout[] | null; tab_name: string | null; should_change_focus_to_new_tab: boolean; cwd: string | null; initial_panes: CommandOrPlugin[] | null; first_pane_unblock_condition: UnblockCondition | null};
  GoToTab: {index: number}; GoToTabName: {name: string; create: boolean}; TabNameInput: {input: Bytes}; MoveTab: {direction: Direction};
  Run: {command: RunCommandAction; near_current_pane: boolean; no_focus: boolean}; SetPaneColor: ActionPane & {fg: string | null; bg: string | null};
  SetPaneAgent: ActionPane & {agent: AgentInfo | null}; AgentEvent: AgentEvent;
  SwitchSession: {name: string; tab_position: number | null; pane_id?: [number, boolean] | null; layout: LayoutInfo | null; cwd: string | null};
  WarpPane: {pane_id: PaneId | null; to_session: string; placement: WarpPlacement}; AdoptPane: {payload: WarpedPane; placement: WarpPlacement};
  WarpTab: {tab_id: number | null; to_session: string}; AdoptTab: {payload: WarpedTab}; WarpTabFrom: {from_session: string; tab_id: number};
  LaunchOrFocusPlugin: {plugin: RunPluginOrAlias; should_float: boolean; move_to_focused_tab: boolean; should_open_in_place: boolean; close_replaced_pane: boolean; skip_cache: boolean; tab_id: number | null};
  LaunchPlugin: {plugin: RunPluginOrAlias; should_float: boolean; should_open_in_place: boolean; close_replaced_pane: boolean; skip_cache: boolean; cwd: string | null; no_focus: boolean; tab_id: number | null};
  MouseEvent: {event: MouseEvent}; SkipConfirm: {action: Action}; SearchInput: {input: Bytes}; Search: {direction: 'Down' | 'Up'};
  SearchToggleOption: {option: 'CaseSensitivity' | 'WholeWord' | 'Wrap'};
  OverrideLayout: {tabs: TabLayoutInfo[]; retain_existing_terminal_panes: boolean; retain_existing_plugin_panes: boolean; apply_only_to_active_tab: boolean; unresolved_layout?: {layout: string; name?: string | null; cwd?: string | null} | null};
  NewTiledPluginPane: PluginPaneLaunch & {cwd: string | null}; NewFloatingPluginPane: PluginPaneLaunch & {cwd: string | null; placement: NewPanePlacement};
  NewInPlacePluginPane: PluginPaneLaunch & {close_replaced_pane: boolean}; StartOrReloadPlugin: {plugin: RunPluginOrAlias};
  CloseTerminalPane: {pane_id: number}; ClosePluginPane: {pane_id: number};
  FocusTerminalPaneWithId: {pane_id: number; should_float_if_hidden: boolean; should_be_in_place_if_hidden: boolean};
  FocusPluginPaneWithId: {pane_id: number; should_float_if_hidden: boolean; should_be_in_place_if_hidden: boolean};
  RenameTerminalPane: {pane_id: number; name: Bytes}; RenamePluginPane: {pane_id: number; name: Bytes}; RenameTab: {tab_index: number; name: Bytes};
  GoToTabById: ActionTab; CloseTabById: ActionTab; RenameTabById: ActionTab & {name: string}; RenameSession: {name: string};
  Reconfigure: {config: string; write_to_disk: boolean}; Notify: string; CliPipe: ActionPipe & {pipe_id: string; focus_plugin?: boolean}; KeybindPipe: ActionPipe & {plugin_id: number | null};
  ListPanes: {show_tab: boolean; show_command: boolean; show_state: boolean; show_geometry: boolean; show_all: boolean; output_json: boolean;
    omit_commands?: boolean}; // Skips the pane command and directory lookup. Omitted when false.
  ListTabs: {show_state: boolean; show_dimensions: boolean; show_panes: boolean; show_layout: boolean; show_all: boolean; output_json: boolean};
  CurrentTabInfo: {output_json: boolean}; StackPanes: {pane_ids: PaneId[]}; ChangeFloatingPaneCoordinates: ActionPane & {coordinates: FloatingPaneCoordinates};
  TogglePaneBorderless: ActionPane; SetPaneBorderless: ActionPane & {borderless: boolean};
  ScrollUpByPaneId: ActionPane; ScrollDownByPaneId: ActionPane; ScrollToTopByPaneId: ActionPane; ScrollToBottomByPaneId: ActionPane;
  PageScrollUpByPaneId: ActionPane; PageScrollDownByPaneId: ActionPane; HalfPageScrollUpByPaneId: ActionPane; HalfPageScrollDownByPaneId: ActionPane;
  ResizeByPaneId: ActionPane & {resize: Resize; direction: Direction | null}; MovePaneByPaneId: ActionPane & {direction: Direction | null};
  MovePaneBackwardsByPaneId: ActionPane; ClearScreenByPaneId: ActionPane; EditScrollbackByPaneId: ActionPane & {ansi: boolean};
  ToggleFocusFullscreenByPaneId: ActionPane; ToggleFocusNoUiFullscreenByPaneId: ActionPane; TogglePaneEmbedOrFloatingByPaneId: ActionPane;
  ClosePaneByRef: {pane_ref: string};
  CloseFocusByPaneId: ActionPane; RenamePaneByPaneId: {pane_id: PaneId | null; name: Bytes}; UndoRenamePaneByPaneId: ActionPane;
  TogglePanePinnedByPaneId: ActionPane; FocusPaneByPaneId: ActionPane; UndoRenameTabByTabId: ActionTab; ToggleActiveSyncTabByTabId: ActionTab;
  ToggleFloatingPanesByTabId: ActionTab; PreviousSwapLayoutByTabId: ActionTab; NextSwapLayoutByTabId: ActionTab; MoveTabByTabId: ActionTab & {direction: Direction};
}

type UnitAction = 'NewTabGroup' | 'GoToNextTabGroup' | 'GoToPreviousTabGroup' | 'MovePaneToPreviousTabGroup' | 'MovePaneToNextTabGroup' | 'FocusPaneTabs' | 'PreviousPaneTab' | 'NextPaneTab' | 'Quit' | 'FocusNextPane' | 'FocusPreviousPane' | 'FocusLastPane' | 'SwitchFocus' | 'MovePaneBackwards' | 'ClearScreen'
  | 'DumpLayout' | 'SaveSession' | 'ScrollUp' | 'ScrollDown' | 'ScrollToBottom' | 'ScrollToTop' | 'ScrollToPreviousPrompt' | 'ScrollToNextPrompt'
  | 'SelectCommandAtScrollPosition' | 'CopyLastCommandOutput' | 'SwapTextSelectionEnds' | 'FollowPaneCursor' | 'ActivateNotification' | 'ActivateLastNotification' | 'ReturnFromNotification' | 'ToggleNotificationDetail' | 'PageScrollUp' | 'PageScrollDown' | 'HalfPageScrollUp' | 'HalfPageScrollDown'
  | 'ToggleFocusFullscreen' | 'ToggleFocusNoUiFullscreen' | 'TogglePaneFrames' | 'ToggleCommandPalette' | 'OpenAgents' | 'OpenSessions' | 'ToggleActiveSyncTab' | 'TogglePaneEmbedOrFloating' | 'ToggleFloatingPanes'
  | 'CloseFocus' | 'UndoRenamePane' | 'NoOp' | 'GoToNextTab' | 'GoToPreviousTab' | 'CloseTab' | 'ToggleTab' | 'UndoRenameTab' | 'Detach'
  | 'SetDarkTheme' | 'SetLightTheme' | 'ToggleTheme' | 'Copy' | 'Confirm' | 'Deny' | 'ToggleMouseMode' | 'PreviousSwapLayout' | 'NextSwapLayout' | 'QueryTabNames'
  | 'BreakPane' | 'BreakPaneRight' | 'BreakPaneLeft' | 'FocusHostSession' | 'FocusGuestSession' | 'ToggleHostFullscreen'
  | 'ListClients' | 'TogglePanePinned' | 'TogglePaneInGroup' | 'ToggleGroupMarking';

type Action = UnitAction | Tagged<ActionPayloads>;

type PluginCheckMode = 'Syntax' | 'Semantic' | 'Format' | 'Prepare';

interface OutlineEntry {line: Integer; kind: 'Require' | 'Permission' | 'Function' | 'Handler' | 'Define'; text: string}

/** pane: "always", "unless KEY=VALUE", or "none"; omitted when the check fails. */
interface PluginCheckReport {diagnostics: string[]; outline: OutlineEntry[]; permissions: Permission[]; warnings: string[]; formatted_source?: string; pane?: string}

interface PluginTestOptions {kind?: "unit" | "integration" | "all"; filter?: string; timeout_ms?: number}

interface AgentProvider {
  kind: string; executable: string; aliases?: string[]; launch?: AgentLaunch; restart?: AgentRestart | null;
  input?: AgentInput | null; hooks?: AgentHookArtifact[];
}

interface AgentLaunch {
  args?: string[]; model_args?: string[]; prompt_args?: string[]; resume_args?: string[];
  resume_last_args?: string[]; resume_before_args?: boolean; permissions?: Record<string,string[]>; permission_descriptions?: Record<string,string>; efforts?: Record<string,string[]>;
}

interface AgentRestart {
  values?: string[]; switches?: string[]; inline_values?: string[]; forbidden_commands?: string[];
  remove_values?: string[]; remove_switches?: string[]; remove_optional_values?: string[]; keep_positionals?: boolean; max_positionals?: number;
}

interface AgentInput {
  /** Whole-composer clear key used before explicit prompts. Defaults to "Ctrl c". */
  clear_key?: string;
  submit_key?: string; submit_delay_ms?: number; paste_prefix?: string; command_prefixes?: string[]; newline?: "\n" | "\r" | "\r\n";
}

interface AgentHookArtifact {base?: "config" | "home"; path: string; content: string; marker: string; executable?: boolean;}

/** pane: null while the declaration is unknown, such as during a clone. */
interface PluginInfo { pluginId: number; background: boolean; pane: boolean | null; }

interface PickOptions {
  kind: "directory" | "file";
  roots?: string[] | null;
  extensions?: string[] | null;
  hidden?: boolean | null;
  timeoutMs?: number | null;
}

type PickCommand = { Start: { request_id: string; options: PickOptions } } | { Cancel: { request_id: string; timeout: boolean } } | "Request" | { Attach: { pane_id: PaneId } } | { Complete: { result: { Ok: string | null } | { Err: string } } };

interface ConfigurationNode {name: string; arguments: JsonValue[]; properties: Record<string, JsonValue>; children: ConfigurationNode[];}

interface ConfigurationPatch {reset?: boolean; path: string[]; node: ConfigurationNode | null;}

interface ConfigurationEdit {revision: string; destination: "session" | "permanent"; patches: ConfigurationPatch[]; reset: string[][]; preview?: boolean;}

interface ConfigurationSetting {name: string; label: string; kind: string; choices: string[]; minimum: number | null; maximum: number | null; help: string; timing: string; path?: string[]; default?: string; category?: string; range?: [number, number];}

interface ConfigurationSnapshot {action_children: Record<string, ConfigurationNode[]>; action_properties: Record<string, Record<string, string | number | boolean>>; section_timing: Record<string, string>; sections: string[]; templates: Record<string, ConfigurationNode[]>; actions: ConfigurationNode[]; revision: string; catalog: ConfigurationSetting[]; saved: ConfigurationNode[]; clients: Record<string, ConfigurationNode[]>; overrides: ConfigurationPatch[]; notice: string; managed?: string[][];}
```

The shared Rust types for these bare success values are available from both
`yinz_types` and `yinz_plugin_types`.

| Commands | Rust type |
|---|---|
| `InspectConfiguration`, `EditConfiguration` | `configuration::ConfigurationSnapshot` |
| `ProjectConfigRead`, `ProjectConfigWrite` | `project_config::Snapshot` |
| `GetSessionInventory` | `session_destination::Inventory` |
| `SwitchSessionDestination` | `session_destination::ClientReply` |

`RebindKeysGuarded` answers with `data::RebindOutcome`. Its `expected` value is
the part of the client's `ModeInfo` that the edits were planned from: session
name, live mode, base mode, `capabilities.kitty_keyboard` and the complete
keybindings. Omit `kitty_keyboard` when `ModeInfo` omits it. The server compares
these values and applies the edits in one step. It also refuses an edit to a key
that a session override or a plugin default controls. A save also conflicts if
applying the saved bindings to another attached client would leave that client
able to enter or stay in Locked mode without a usable key to leave it.

| Outcome | Meaning |
|---|---|
| `{"Conflict": {"reason": string}}` | Refused. Nothing changed, live or on disk. |
| `"Applied"` | Live for this client. No save was requested. |
| `"Saved"` | Live, and the managed configuration file holds this client's keybindings. |
| `{"AppliedNotSaved": {"file_path": string or null, "reason": string}}` | Live, but the file could not be written. |

A host error means the outcome is unknown. The change may have been applied.
`RebindKeys` keeps its null reply and checks nothing.

`capabilities.kitty_keyboard` says whether this client can send exact Kitty
keyboard chords, such as Ctrl+Shift letters or Ctrl+M apart from Enter. It is
absent until the client's terminal answers, so treat an absent value as `false`.
A later `ModeUpdate` carries the answer. A client that draws natively reports
`true`. A terminal client reports `false` while `support_kitty_keyboard_protocol`
is `false`, whatever its terminal supports.

The actions in `ModeUpdate`, `InitialKeybinds`, `UserAction` and `ActionComplete`
omit what JSON cannot carry. `swap_tiled_layouts` or `swap_floating_layouts` of a
`NewTab` or `OverrideLayout` is null when any of its layouts depends on a pane
count. The action that Yinz runs keeps them. An action that still has no JSON
form, such as one with a path that is not UTF-8, arrives as `"NoOp"`, and its key
stays bound. `yinz plugins keys` names that action. `RebindKeysGuarded` accepts
the received form as `expected`. A real `"NoOp"` in a draft conflicts with a
replacement action that the runner can see.

`"NoOp"` also stands for an action that is newer than the plugin's SDK, alone or
inside `SkipConfirm`, because an SDK that does not know an action cannot read the
event. Yinz compares the version in `Ready.runner` with the release that added the
action. This applies to external runners named `yinz-plugin-sdk`. A runner with
another name, and a builtin, receives every action, so it must tolerate names that
it does not know. A `yinz-plugin-sdk` version that cannot be parsed counts as the
oldest.

`unresolved_layout` is present in an `OverrideLayout` whose layout could not be
loaded. `layout` is the reference as the configuration names it. `tabs` is then
empty, and running the action opens nothing. A runner that drops the field can
still move the binding and use it as `expected`. Yinz restores the missing
field when the runner sends the binding back on the same key or unbinds the
original key in the same request. A bare override on an unrelated key stays bare.

A received action whose swap layouts are null is not a full copy. When a
`RebindKeys` or `RebindKeysGuarded` request binds an action that equals the
received form of one that is still bound for the client or in the saved
configuration, Yinz binds the full action. To move a binding, unbind the old key
and rebind the new one in the same request. An action sent after its binding is
gone stays without its swap layouts, and a tab that it opens uses the session's.
Never bind or run a received `"NoOp"` in place of the action it stands for: it
does nothing.

A folder or file path that is not UTF-8 arrives in readable form, with U+FFFD in
place of each invalid sequence, in the events that carry one: `ModeUpdate`,
`CwdChanged`, `HostFolderChanged`, `PaneUpdate`, `PaneTabsUpdate`,
`SessionUpdate`, the `FileSystem` events and the `PaneExit` hook. The rest of the
event is complete. Such a path is for display: it does not name the folder or
file that Yinz means.

An event that still cannot be sent to a plugin, such as one larger than a frame,
is skipped for that plugin or worker. Yinz logs the first skip of each event type
for a plugin instance. The plugin keeps running and gets the next event.

The `split_size` of a `TiledPaneLayout` is measured along its parent's
`children_split_direction`. A percentage is a share of the parent, less the
parent's fixed-size children, and not of the tab. Children without a size share
equally what the percentages leave. In a split smaller than the tab along that axis,
when every child has a size, percentages that do not add up to 100 fill it in their
ratio. In one as large as the tab, the last percentage takes what is left. A child
without a fixed size gets at least the room its panes need, 5 rows or columns for
each, and larger children give up the cells for it. Rounding a nested split can take
one of them. A layout whose panes do not fit at that size is rejected.

In a `RunCommand`, `require_cwd: true` makes the launch fail when `cwd` is not an
available directory. Without it, the command starts in the directory inherited from
the session. It applies to one launch, and saved layouts drop it.

The configuration snapshot requires `templates`, a map from path patterns such
as `keybinds/*` and `ui/pane_frames` to node lists. Each reply node holds arbitrary
JSON arguments and property values. Children must be nodes, and the Rust reader
rejects unknown fields on the node itself. Omitted arguments, properties and
children decode as empty collections. For `EditConfiguration` patch input, the
editor converts arguments and properties to KDL and accepts only strings,
booleans and integer values representable as signed 64-bit numbers.

Optional fields of a setting are left out when they say nothing. `path` is where the
value is stored; without it the setting is the top-level entry `name`. `default` is what
applies without a value, as text for users. `category` groups settings. `range` holds the
inclusive limits of a `decimal` or `integer` setting. `minimum` and `maximum` limit a
`number` setting. The snapshot's `managed` lists the paths that earlier permanent edits
set or removed; a permanent `reset` gives up only these.

Set `preview` to true in an `EditConfiguration` request to ask what the edit would
do. The host checks the revision and the edit as for a write, then replies with
the resulting snapshot without applying or saving anything. That snapshot keeps
the submitted revision and an empty notice, so the same edit without `preview`
still applies if nothing else changed. Omitting the field means false.

A project config read can return the original source and default configuration
with a parse error in `error`. A rejected write raises a command error.

`GetSessionInventory` returns the bare inventory object. The stock client sends
`current_server_only: false`, and the host preserves a successful client's flag
while merging the entries. The host's fallback for a client without session
request support sets the flag to true. Use `SwitchSession` for sessions
on that server when the client lacks this support. Older replies that omit it decode to false.
The optional `bookmarks` array lists native shortcuts by machine, name and
slot (1 through 9). Match a `CurrentServer` entry against `current_machine`.
Only entries in the inventory are selectable. A bookmark adds no switching
permissions. Clients without bookmarks omit the field. If the array alone
would push the native inventory over 256 KiB, the window omits it for that
poll and keeps all session rows. The host includes
bookmarks only for bundled SDK plugins. It omits them from bare and tagged
replies to external v1 plugins for compatibility with older typed readers.
`SwitchSessionDestination` forwards the correlated successful client reply with
its tag. Stock clients use `"Pending"`, `"Ready"` and `"Complete"` for switches.
A successful client reply carrying an inventory keeps the `{"Inventory": ...}`
tag.

The host reserves session management operations for bundled plugins and sends them only
to clients advertising `supports_session_management`. `NewRemote` prepares
a new session on a remembered SSH host and uses the usual status, commit and
cancel requests. A null name lets the host choose. In a native window,
`ListBookmarks` returns a tagged inventory with no session entries and all
bookmarks, including those for offline machines. `RemoveBookmark` returns
`"Complete"` only when the slot still holds the specified machine and name
and the window has saved the change.

The following requests also require `supports_bookmark_manager` on the acting
native window. `ManageBookmarks` returns all occupied slots and a matching
availability entry for each machine and name. The opening request sets
`refresh` to true to start background checks. Polls set it to false.
`AssignBookmark` replaces the contents of `bookmark.slot`. `MoveBookmark`
moves the exact source bookmark to `slot`, swapping with its occupant. Both
requests include the destination slot’s previous contents in `expected`, or
null for an empty slot. The window checks both sides of a move under the file
lock and returns `"Complete"` after saving. An intervening edit to either slot
fails the operation. External plugins have no access to these requests.

#### Confirmed session switches

`SwitchSession` with `tab_incarnation` confirms the choice in the destination
session before it switches. Copy the value from the `TabInfo.incarnation` the
tab or pane was listed under. The host asks the destination for its live panes
and requires a tab with that incarnation. It replaces `tab_position` with the
tab's live position. With `pane_id`, the pane must also exist, be selectable and
not be suppressed. It can have moved to another tab.

The command fails and the client stays attached if the tab or pane is gone, if
the destination does not answer within 3 seconds, or if its server is too old
to report incarnations. The destination can still close the tab between the
confirmation and the client's attachment. Omit `tab_incarnation` to switch
without this check.

`PaneRenderReport` is built only while a plugin subscribes to it. A plugin's first event after it subscribes
covers every pane, as of the latest report. Later events carry only the panes whose viewport, selection or
cursor changed.

`SetProjectContext` replaces the registered project names, pane assignments, and
optional map of project names to saved sources. Omitted sources default to an empty
map. The project picker shows each source as secondary literal text, with `Current`
for the selected project. The project store prefers a nonblank saved Git remote,
falling back to the root folder, and preserves the saved spelling.

`LoadNewPlugin.cwd` sets the base directory for relative file URLs and the new
plugin's default working directory in either placement. An explicitly configured
alias directory takes precedence. If `cwd` is omitted or null, relative file URLs
and foreground plugins use the calling plugin's directory; background plugins
keep the session's default directory unless the alias specifies one.

## Typed synchronous replies

The production host (#516) constructs a `TypedReply` for each granted
command. It checks the selected model and preserves the producer's existing
range, path and null projections. Direct Rust callers of `run_plugin_command`
still receive `DecodedResponse::Json` or, for `FsRead`, `DecodedResponse::Bytes`.
Permission refusals and operation errors keep their separate
delivery paths and diagnostics.

Pass the command and the bare success value to `decode_typed_reply`. Pass a
matching `TypedReply` to `encode_typed_reply` to produce the bare value.
`reply_model` exposes the selected schema, including nullability and launch
tag restrictions. The command selects the model separately from the bare
success value.

```rust
use yinz_plugin_protocol::{FocusedPaneInfo, TypedReply, decode_typed_reply, encode_typed_reply};
use yinz_types::{data::{CommandType, PaneId}, internal_ids::TerminalId};

let command = CommandType::GetFocusedPaneInfo;
let reply = TypedReply::FocusedPaneInfo(FocusedPaneInfo {
    tab_id: 42,
    pane_id: PaneId::Terminal(TerminalId::new(17)),
});
let bare = serde_json::json!({"tab_id":42,"pane_id":{"Terminal":17}});
assert_eq!(decode_typed_reply(&command, bare.clone()).unwrap(), reply);
assert_eq!(encode_typed_reply(&command, reply).unwrap(), bare);
```

The typed decoder checks required keys, tags, arrays and tuples throughout the
selected model. A required key with a nullable value still appears in the
object. Open JSON leaves, such as Node arguments and properties or pane
metadata map values, keep their supplied JSON values. The older
`encode_reply` and `decode_reply` API still provides opaque JSON for ordinary
replies. `has_typed_reply` continues to report only the five compact-byte
commands listed in the [runner protocol](PLUGIN_RUNNERS.md#wire-format).

### Selected reply shapes and ranges

- `GetFocusedPaneInfo` uses a `u32` tab ID and a required tagged pane ID.
  `GetPanePid` returns an `i32` using the signed representation of the
  producer's PID bits. `GetPaneCwd` and `GetPaneRunningCommand` return a string
  and list of strings, respectively. An unavailable layout or plugin
  directory yields an empty string.
- `GetLocalUtcOffset` returns signed `i32` seconds east of UTC or null.
  `GetClientTimezone` returns the client report string or null.
  `CurrentSessionLastSavedTime` returns elapsed milliseconds as a nullable
  `u64`. `SaveSession` returns a boolean acknowledgment.
- Both floating-visibility commands return true for a change and false when
  the requested state already holds. Operation errors use the error channel.
- `FsList` is an ordered list of named entries with a string `path` and a
  required `metadata` key that can contain a metadata object or null.
  `FsMetadata` returns the metadata object or bare null. `DataApply` includes
  `per_mutation` even for an empty vector.
- `CreateMultipane` and `ReplaceMultipaneChild` can return null on
  post-launch readback. `UpdateMultipane` always returns the stored object on
  success. A populated multipane uses a two-item tuple of tagged child IDs
  and a split of `LeftRight` or `TopBottom` with an inclusive ratio of
  1 through 9999 basis points. The same rule applies inside a pane snapshot.
- A populated `GetCellPixelSize` requires nonzero `u32` width and height.
  Tab IDs, tab positions, tab sizes, and projected pane counts in
  `GetTabInfo` fit `u32`. Both rectangles in flat `GetPaneInfo` and each
  pane-group index also fit `u32`. Visible cursors use `[x, y]` with
  nonnegative `i64` components.
- `GetPaneScrollback` can return bare null. An object includes
  `last_output_ms_ago` as unsigned milliseconds or explicit null, and
  `is_scrolled` as a boolean. Its cursor uses `[x, y]`. A populated selection
  has named `start` and `end` objects with a signed `line` and nonnegative
  `column`, both in `i64` range.
- `GetSessionList` always returns an object. Its live entries use `u32`
  client counts, the same pane and tab ranges as the direct queries, and
  `u32` pane-map positions and tab-history IDs. A live `creation_time` and
  the age in each `[name, age]` saved tuple use
  `{"secs": <u64>, "nanos": 0}`. These bounds apply to the selected query.
  The SDK writer rejects the entire pane or session snapshot if a supplied
  pane-group index, tab history, or pane history contains two native client
  keys with the same numeric ID. A single attachment generation projects
  to its decimal numeric JSON object key.
- `ListOrphanedPanes` entries include an integer `exit_status` for a known
  exit code. Null means there is no available exit code. A running process
  and a process killed by a signal both produce null.
- The project-provider list commands return the registry list with
  `id`, `priority`, and host-assigned `plugin_id` and `generation`
  required on each entry. Registration inputs retain their existing
  defaults. `ValidateProjectMatch` returns `root`, `provider_identity`,
  `display_name`, and `branch` when available. `ResolveProject` returns
  bare null for a miss, or `identity`, `name`, and a required string
  `root` for a local match. `PublishProjectLocations` acknowledges with
  bare null.
- `SetCommands` replaces the calling instance's named commands and acknowledges
  with bare null. A refused call changes nothing. See
  [Named commands](PLUGINS.md#named-commands) for the rules and message routing.
- `PipeMessage.call` is present when the sender expects this plugin's reply. Either the
  message came from a CLI pipe, reached the plugin that registered its name, and is not
  the end-of-input message, or another plugin sent it with `CallCommand`. The key is omitted
  otherwise, including for `MessageToPlugin`. Its value is an opaque ID that the host makes.
- `ReplyToCall` answers a call with `{"Ok": text}` or `{"Err": reason}` and acknowledges
  with bare null. It needs no permission. Send it from the `pipe` operation or from any
  later one. The host accepts the first reply from the instance that received the call,
  including its named workers. It logs and ignores a late, repeated or foreign reply, and
  still acknowledges it. Text over 32 MiB is refused with an error, and the call can still
  be answered. `UnblockCliPipeInput` ends a CLI call without a reply: send it from the `pipe`
  operation, or later if that operation also sent `BlockCliPipeInput`. It cannot end a
  plugin's call.
- `CallCommand` calls a registered command and acknowledges with bare null before the
  provider runs. It needs `MessageAndLaunchOtherPlugins`. The result arrives at most once, as
  a `CustomMessage` event named `command-result` whose text is the JSON
  `{"id": id, "result": {"Ok": text}}` or
  `{"id": id, "result": {"Err": {"kind": kind, "message": text}}}`, where `kind` is
  `not_found`, `stopped` or `failed`. Only the instance or named worker that made the call
  receives it. An `id` over 1 KiB, or a `payload` over 95 MiB after JSON escaping, is
  refused with an error and gives no result. See
  [Call a command from another plugin](PLUGINS.md#call-a-command-from-another-plugin).

### Compatibility on typed reads

| Selected reply | Omitted key accepted by the typed reader | Current output |
|---|---|---|
| `GetPluginIds` | `max_session_name_bytes` defaults to none | Key with integer or null |
| `GetPluginIds` | `session_incarnation` defaults to none | No key for external plugins; bundled plugins get an object |
| `GetPluginInfo` | `pane` defaults to none | Key with boolean or null |
| `GetPaneInfo`, `GetSessionList.live_sessions[*].panes.panes[tab][*]` | `metadata` defaults to an empty map | Key with a map |
| `ProjectConfigRead`, `ProjectConfigWrite` | `config.sections` defaults to an empty map | Key with a map |
| `GetSessionInventory` | `current_server_only` defaults to false | Key with boolean |
| `ListNotifications[*]` | `outcome` defaults to none | Key with null or named resolution |

`session_incarnation` identifies one session from its creation to its end. A rename
and a live update keep its `id`; a new, recreated or resurrected session gets another.
`legacy_session` is the name of a session that was updated from a version without
incarnations, and null otherwise. The host sends the field only to bundled SDK plugins,
which scope stored rows by it. It omits the field from replies to external v1 plugins,
because older typed readers refuse a key that they do not know.

The bare inventory fallback for an unsupported client emits
`current_server_only: true`. A successful switch returns `"Pending"`,
`"Ready"`, `"Complete"`, or the forwarded `{"Inventory": ...}`. The tagged
inventory includes an explicit boolean `current_server_only`.

The host and SDK use `configuration::ConfigurationSnapshot` for both editor commands.
Their `templates` map is required. A supplied override requires `path` and
a nullable `node`. The reader defaults omitted `reset` to false, and the
writer always emits its boolean. Typed Nodes in `saved`, `clients`, override
nodes, `actions`, `action_children`, `templates`, and shared
`project_config::Snapshot` sections can omit empty `arguments`, `properties`,
and `children`. The writer includes all three collections, and the reader
applies the same rule to typed children.

The direct tab query and `GetSessionList` tab entries accept absent or null
`group` and `incarnation`, and absent or empty `other_focused_client_slots`. Each populated
slot is null or an integer from 1 through 10. The direct and session pane
paths accept absent or null `pane_tabs`, `multipane`, `display_title`,
`last_agent_session_id`, and signed `last_hook_at_ms`. The optional
`agent_settings` carries the main agent's model and reasoning effort. Only builtin
SDK readers receive it in pane and session-list replies, and only when at least
one value is known. The optional unsigned
`process_serial` identifies successful reruns in local session manifests. It is
absent before the first rerun and is not stored in peer checkpoints. A populated pane-tabs
group at either pane path or in the direct `PaneTabs` reply accepts absent or
null slot `terminal_id` and descriptor `initial_cwd`. It also accepts absent
or empty descriptor `metadata`, whose values are open JSON. The writer omits
these empty collections and absent options. An omitted `overlay_group` or
explicit false reads as false and is omitted on write. A configured group
writes true. The pane-tabs cwd and a pane's Bubblewrap root are UTF-8 strings.
Yinz writes a native path that is not UTF-8 in the readable form that events use.
The SDK rejects an unrepresentable native path in the entire supplied reply.

A populated `agent` object on either pane path requires `kind` and `state`.
Omitted `source` defaults to `Spawned`, omitted `wait_needs_a_person` defaults
to false, and omitted `detail`, `waiting_on`, `cwd`, `session_id`, and
`run_id` default to none. The writer includes these seven keys. It omits
`wait_reason` when absent, and the reader also accepts explicit null there.

A supplied pane `program_status` contains required `records` and nullable
`current`. The empty object form `{"records":[],"current":null}` is accepted
and omitted on write. A supplied view is an object. All eight record keys
shown in `ProgramStatusRecord` are required. A concrete state is required for
every record, and `updated_ms` is an unsigned `u64`. Progress is null or an
integer from 0 through 100 on `Working` and `Blocked`. Only `Blocked` can
carry a kind. These checks apply to current and retained records on both
typed paths. The [OSC input](PROGRAM_STATUS.md) uses its own lowercase tags.

Both agent-provider reply lists accept omitted `aliases`, `hooks`, and
`launch` with empty collections and the default launch configuration.
Omitted or null `restart` and `input` yield none. Within supplied objects,
launch and restart vectors and maps default to empty, their flags to false,
and restart `max_positionals` to zero. Input defaults to `Ctrl c`, `Enter`,
100 milliseconds, an empty paste prefix, `["/"]`, and LF. The supported
newline strings are LF, CR and CRLF. Hooks require `path`, `content`, and
`marker`, and default `base` to `config` and `executable` to false. Provider
`kind` and `executable` are required. The current writer emits the complete
named entries, including defaults. `CheckPlugin` omits unavailable
`formatted_source` and `pane` and writes strings when available.

For a managed `plugin.kdl`, `CheckPlugin` parses the supplied source. Use the
explicit manifest filename for permission-free `Syntax`. With `ReadFiles`, `Semantic` and `Prepare` check paths relative to the selected directory. `Format` reports
the runner's formatter as the alternative. These checks never build or launch
a manifest runner. Only the CLI offers `--handshake`.

### Picker and binary replies

For a granted `Pick`, a populated bare object is the `Pick(Request)` result
and contains `options` and string `cwd`. The other successful Pick operations
and a Request without an active pick use bare null. For example,
`{"options":{"kind":"file","roots":["/work"],"extensions":null,"hidden":null,"timeoutMs":null},"cwd":"/work"}`
is current output. The reader also accepts omission of the four nullable
options. A supplied current root list contains exactly one nonempty,
NUL-free path. Historical readers accept ordered nonempty multi-root lists,
including repeats, and discard an old boolean or null `options.recursive`.
The current writer omits that field, and `Pick(Start)` retains its strict
input rules. `decode_pick_request_reply` and `encode_pick_request_reply` use
the same rules as the common SDK Pick model.

The five compact byte replies keep the [runner byte positions and budgets](PLUGIN_RUNNERS.md#wire-format).
The Rust reader accepts compact markers and numeric arrays in the typed
slots. It also accepts the documented positional envelope variants,
including a positional Git response. Ordinary named fields remain required,
including `next_cursor` in fetch rows and initial watch rows, `default` in
catalog attributes, and `exit_code` in a populated Git probe. The SDK's
`encode_typed_reply` requires finite real values. If the same payload violates
an existing byte limit or slot rule, the byte diagnostic takes precedence.
Production keeps the existing serde projection of a native nonfinite Real
as `{"Real":null}`.

## Pane and agent launch replies

File, terminal, and ordinary command launch replies carry a bare
`{"Terminal": id}` or null. This includes `NewTiledPaneInTab`, which opens one
terminal in an existing tab. The PTY allocates the terminal identity even when a
plugin is the launch origin or replacement target. An ID can also identify a
held pane or a pane whose command failed.

Bare null means the reply carries no affected pane ID. Direct near-plugin
commands can queue the launch before a bounded completion wait, so an
unconfirmed wait can return null while the launch is still pending. The
explicit terminal, edit, and command `…InPlaceOfPaneId` handlers report
completion errors as guest errors. `OpenTerminalNearPlugin` does too: its
directory must exist, and a missing directory or a shell that cannot start is a
guest error. Null still means unconfirmed, so do not repeat the launch on null.
The builtin source-based `OpenCommandPaneNearPlugin` path also reports launch errors that way.
`OpenCommandPaneInGitCheckoutNearPlugin` requires a Terminal ID for success
and reports failure, including a missing ID, as a guest error.

`OpenPluginPaneFloating` returns a bare `{"Plugin": id}` or null.
`OpenPluginPaneInPlaceOfPaneId` requires a bare Plugin ID for success.
For a fresh floating or explicit in-place Git load that needs repository
resolution, the plugin pane ledger attaches the allocated ID to the `Show`
completion and sends it to the screen with `PluginResolving`. The screen
acknowledges the launch while repository preparation, declaration, and any
placement are still pending. A later load failure is reported separately.

A floating launch first looks for a [configured overlay slot](PLUGINS.md#overlay-plugin-tabs)
matching the plugin location. A slot with a recorded ID can return it
immediately, retaining its configuration and coordinates. An unloaded slot
uses its stored descriptor. When the group is first created, the launch
configuration can be merged into the descriptor for the first selected slot.
The first slot and later unloaded slots use `LoadPaneTab` with a `Placed`
request. Once the plugin thread schedules repository work, it can send
`PaneTabLoaded` with the allocated identity. The screen can then complete the
launch before Git preparation, declaration, or initialization finishes. A
returned ID can later name a failed slot or become unusable if the slot is
retired. A slot that fails or closes and supplies no affected ID yields null.

`SpawnAgent` returns exactly `pane_id`, `branch`, and `cwd`. The Terminal ID
is required. Both other keys are present and independently nullable, and a
populated `cwd` is a display string. `RestartAgentPane` returns exactly
`pane_id`, `session_id`, and `command`. It requires a Terminal ID and an
explicit nullable `session_id`. The nonempty `command` starts with the
effective executable, followed by its arguments in order. The host reports
launch and restart errors through the existing guest error channel.

Rust consumers can use `LaunchReply` with `encode_launch_reply` and
`decode_launch_reply`, or use `TypedReply::Launch` with the command-selected
SDK codec. Both paths select the same model. Pane tag objects contain exactly
one entry, with a `u32` ID. For example, a fresh restart returns
`{"pane_id":{"Terminal":7},"session_id":null,"command":["agent"]}` and a resumed
restart returns `{"pane_id":{"Terminal":7},"session_id":"prior","command":["agent","resume","prior"]}`.
An independent spawn can return `{"pane_id":{"Terminal":8},"branch":"topic","cwd":null}`.

All three new-tab openers include both `tab_id` and `pane_id` in object replies.
Each key can independently be null. A populated pane can be either a Terminal
or Plugin, depending on the affected pane reported by the loaded layout.
`OpenCommandPaneInNewTab` can also return bare null before routing.
An unconfirmed new-tab launch may still take effect. Refresh both tab and
pane state (TabUpdate and PaneUpdate) and check for the requested result
before retrying to avoid duplicates.

## Headless plugins

A headless plugin cannot issue commands requiring its own pane. Declare
`pane` in the [manifest](PLUGIN_RUNNERS.md#manifest).
An ordinary open that completes with a running headless plugin returns
`{"Plugin": id}`. That ID addresses the running plugin for `MessageToPlugin`.
Focusing it has no effect, and closing it unloads the plugin. An ordinary
in-place headless open leaves the target in its slot. A configured floating
slot requires a declaration. Without one, the host retires the slot and
unloads the plugin. Its reply follows the [overlay completion rules](#pane-and-agent-launch-replies).
`plugins list --running --json` reports `pane` with the same meaning as
`PluginInfo.pane`.

## Pane slots

A pane opened in place of another takes that pane's slot. The other pane is
closed, or suppressed behind the new pane until the new pane leaves the slot.
`ReplacePaneWithExistingPane`, and the `…InPlaceOfPlugin` and `…InPlaceOfPaneId`
commands, require a target that holds a slot: a tiled, floating, or overlay pane.
A suppressed or missing target, or one that would be replaced by itself, is
refused with a host error. Nothing is moved, and a pane spawned for the request
is closed instead of left running unseen. The commands that open in place of the
calling plugin fail the same way while the plugin is hidden.

With `close_replaced_pane` false, the `…InPlaceOfPlugin` and `…InPlaceOfPaneId`
commands *lend* the slot. Every close of the new pane, including an explicit one,
restores the pane behind it. This includes Ctrl-C on a held command,
`CloseTerminalPane`, and the user’s close-pane key. For example, an `agent_exit` hook P over agent A can open command C in its own slot.

The stack is `A <- P <- C`. When the user presses Ctrl-C on held `C`, `P`
returns to the slot, and `A` remains suppressed behind `P`. On `CommandPaneExited`,
the plugin can close `C` with `CloseTerminalPane` to take its slot back. It can
also use `ReplacePaneWithExistingPane` with `[C, P, false]`.

Other suppressions are one unit. These include an `agent_exit` hook over its pane,
the scrollback editor over its terminal, and panes opened in place of the focused
pane, such as `OpenCommandPaneInPlace` or a user's in-place pane. An explicit
close of either pane closes both. A natural exit or `CloseSelf` still restores the
pane behind. An explicit close also closes every pane in front of the closed pane,
whether that pane was lent or not. To close a whole stack, close its bottom pane.
For example, `CloseTerminalPane` on `A` closes `A`, `P`, and `C`. A slot lent
before a session warp arrives as an ordinary suppression.

An explicit close stops at the first pane that lent its slot. That pane stays
open and takes the slot back, even if the pane it lent the slot to was itself
hidden. If the slot belonged to a child of a multipane that closes, the pane takes
the place of the multipane.

When a new pane replaces and closes the pane in a slot, the panes hidden behind the
closed pane wait for the new one. A lent slot stays lent, and an ordinary
suppression stays one unit with the new pane. For example, if `P` stands in for `A`
and `C` replaces and closes `P`, then `A` returns when `C` exits.

A pane that moves to another tab gives its slot back to the pane hidden behind it,
which stays in the first tab. A session warp moves both. A pane moved with
`ReplacePaneWithExistingPane` keeps its pane tabs.

A stand-in that is hidden on request does not give the slot back. This happens with
`HideSelf`, and when `ReplacePaneWithExistingPane` suppresses the stand-in. The pane
behind it stays hidden, also when the stand-in exits, until it is shown by ID.

`OpenPluginPaneInPlaceOfPaneId` and `OpenTerminalPaneInPlaceOfPaneId` require
`OpenTerminalsOrPlugins`. `OpenEditPaneInPlaceOfPaneId` requires `OpenFiles`, and
`OpenCommandPaneInPlaceOfPaneId` requires `RunCommands`.

`OpenPluginPaneInPlaceOfPaneId` loads `plugin_url` with `configuration` in place
of `pane_id` and borrows the target's slot when a pane is placed. The command
is refused when the target holds no slot or an instance with that URL and
configuration is running or loading. For an existing instance, focus or close
it, or use a distinct configuration. Success returns the new Plugin identity.
A fresh resolving Git load can return it before declaration or placement as
described under [launch replies](#pane-and-agent-launch-replies). `context` is
reserved and plugin panes do not echo it. An ordinary headless load still
returns the Plugin identity and leaves the target in place.

`SetPaneCloseGuard` makes the host refuse requests to close a terminal pane, and
every close that would take that pane with it. The close commands still reply
`null` when refused. See [guarding a pane](PLUGIN_SDK.md#guard-a-pane-against-closing)
for what a guard covers and how long it lasts.

`SetInputLayer` sets, replaces or, with a null `layer`, removes this plugin's key
layer for its client. It requires both `InterceptInput` and `RunActionsAsUser`. See
[key layers](PLUGIN_SDK.md#key-layers) for the order in which keys resolve.

## Arranging a tab's panes

`ArrangePanes` lays out all tiled panes of one tab as a tree. It requires
`ChangeApplicationState`, as `StackPanes` does.

```ts
type PaneTree =
  | {Pane: PaneId}
  | {Row: [number, PaneTree][]}     // side by side, left to right
  | {Column: [number, PaneTree][]}  // top to bottom
  | {Stack: PaneId[]};              // one place, one member open, top to bottom
```

Each child is `[weight, tree]` and takes its weight's share of the sum of the
weights in its container. Weights are integers from 1 to 4294967295. This puts
terminal 1 on the left two thirds of the tab and terminal 2 on the right third:

```json
{"ArrangePanes":{"Row":[[2,{"Pane":{"Terminal":1}}],[1,{"Pane":{"Terminal":2}}]]}}
```

A `Stack` puts its members in one place, top to bottom in the given order. One
member is open and the others show a title row. A stack of one pane is the same
as `Pane`. This stacks terminals 2 and 3 beside terminal 1:

```json
{"ArrangePanes":{"Row":[[1,{"Pane":{"Terminal":1}}],[1,{"Stack":[{"Terminal":2},{"Terminal":3}]}]]}}
```

The open member is the first listed pane that showed its content before the
command, or the first listed pane if none did. A focused member opens instead,
also when the client focused on it is viewing another tab. A client viewing the
tab goes before one that is not.
The panes are stacked only as the tree says: a stack that is not repeated in the
tree is taken apart.

The tree must also name the hidden members of the tab's tiled stack lists.
`PaneInfo` reports them with `is_suppressed` and `is_stack_list_member`. It does
not say whether a hidden member belongs to a tiled or a floating list. A tree
that names a hidden member of a floating list is refused and changes nothing.

The panes fill the area inside the tab's bars. Rounding can move an edge by a
cell from its exact share. The bars and the panes' contents stay as they are.
Every client keeps its focus, except that clients focused on different members
of one stack end up sharing one of them. The panes keep their shares when the terminal is
resized, and the next swap layout command places them in tree order, except
where the swap layout asks for a specific command or plugin.

The reply is `null` once the panes have moved. A refusal is a host error that
says why, and changes nothing. The command is refused when:

- A `Row`, `Column` or `Stack` is empty, or a weight is 0.
- A pane is named twice, is unknown, is not tiled, or is in another tab.
- A tiled pane of the tab, or a hidden member of one of its tiled stack lists, is
  not named. The error lists the missing and the unexpected IDs.
- A UI bar is named. The error lists bars separately. Every unselectable tiled
  pane is a bar. So is every borderless plugin pane, even a selectable one.
  `PaneInfo` does not show whether a pane is borderless, so a plugin cannot
  always tell from it that a pane is a bar.
- A pane of the tab is fullscreen, or the tab's layout is still pending.
- A pane would be smaller than 5 columns by 5 rows, frame included. A stack needs
  one more row for each member after the first.
- A bar lies inside the area of the panes, or a bar at an edge takes a
  percentage of the tab instead of a fixed size.
- A UI bar is a member of a stack or of a tiled stack list.

If yinz cannot confirm the outcome in time, the command fails with an error that
says so. The arrangement may still have been applied, or may be applied later.
Check the geometry in the next `PaneUpdate` before retrying.

`PaneUpdate` follows every accepted call, including one that moves nothing. A
plugin that arranges panes in response to `PaneUpdate` must skip the command when
nothing it cares about changed, or it loops. A refusal sends no update.

Decide that by comparing something that neither an arrangement nor a user's reorder
or focus change alters, such as which panes are in which group. Do not compare trees
built from manifest order. Updates that were already queued still arrive one by one
after an arrangement, and the hidden members of a stack list have no defined order in
the manifest. Such a plugin can alternate between two trees forever. The
[`agent-stack` example](PLUGINS.md#rust-manifest-examples) compares groups.

## Data watch delivery

`DataWatch` returns the initial query result and registers for `PluginDataChanged`
events. Watches include commits from every local server using the same
`plugin-data.db`. Namespace permissions and query filters also apply to these
external changes. No plugin command or event format changes are required.

The host checks SQLite's connection-local `data_version` every 250 ms while at
least one watch exists. A changed version triggers query evaluation and comparison
with the last delivered results. Query execution and event delivery can add
latency. Polling stops when the last watch is removed or its plugin unloads.

Events contain complete query results, including selection, ordering, limits,
and truncation. Several writes can coalesce into one event per watch. Intermediate
states, including a change followed by its reversal, can be omitted. `Ids` watches
only report changes to their selected IDs and result metadata. Unchanged results
produce no event. Local and external refreshes share the same comparison state,
so the poller does not duplicate a local notification.

Events for each watch follow refresh order. There is no global transaction order
across watches or servers. These events are query updates, not a durable change
log. A plugin that reloads must register its watches again.

## Restart an exited agent

`RestartAgentPane` requires `RunCommands`. The target must be an exited, held
terminal agent pane. It may be suppressed behind an `agent_exit` plugin.
The host cleans the structured held command with the normal restart grammar,
keeps launch flags, cwd and target, then applies the provider's session and
opening prompt arguments. Unknown or ambiguous restart arguments return the
same refusal as `PaneInfo.restart_error`. Resume requires a remembered session
id. Providers that cannot resume with a prompt return an error. Prompts must
fit in 1 MiB and contain no NUL bytes.

The reply contains `pane_id` (`{"Terminal":7}`), `session_id` (null for fresh),
and `command` (the executable followed by its ordered arguments). It confirms
that the screen accepted the restart for PTY spawning. Provider startup
follows asynchronously. Inspect the pane before retrying after a transport
timeout. `context` is echoed in
`CommandPaneExited` to the calling plugin. Close the hook plugin with `CloseSelf`
after success to reveal the running agent.

The pane remains an agent pane and fires `agent_exit` again on its next exit.
If its hook instance is still loaded, it receives `Hook {point: "agent_exit", payload}`.
The payload contains the new firing's configuration keys and string values, including
optional fields only when available. Identical payloads also produce an event.
The first firing still supplies these values through the plugin's configuration.

The host records the hook point and terminal pane ID when it launches the instance.
While the hook is enabled, it uses that association for re-entry even if the payload or binding changes.
It queues events while the instance loads and removes the association before unload cleanup.
If the instance is gone or unavailable, the next firing launches the current binding.
`Hook` requires a subscription. It needs no extra permission because the user's hook
binding authorizes delivery to that plugin alone. It is never broadcast to other plugins.

`agent_exit` configuration includes `agent_session_id` when known, even after
`SessionEnd` cleared the live record. `PaneInfo.last_agent_session_id` carries
that same memory. A fresh restart clears it until a new session reports itself.
`RunCommandInPane` also clears the previous session id, even when the command
and arguments are unchanged. Use `RestartAgentPane` with `session: "resume"`
to retain the selected session. A report from a different provider clears the
previous provider's id before recording its own. Reusing the pane for a
non-agent command removes the remembered id and disarms `agent_exit`.

`AgentControl` also accepts `{"Restart":{"pane_id":{"Terminal":7},
"prompt":"P","session":"resume"}}`. Its ordinary `AgentResponse` has a
`restarted` object with the same reply fields on success, or outcome `rejected`
and a message on error. This direct control request retains the held command's
original plugin routing. Use `RestartAgentPane` to receive exit context in the
calling hook plugin.

`AgentControl` accepts `{"Usage":{"provider":"codex"}}` or provider `"claude"`
to read the local provider account's subscription quotas. It requires
`RunCommands` and runs outside the plugin executor. The response has outcome
`ok` and a `usage` object, including when quota data is unavailable:

```json
{
  "provider": "codex",
  "status": "ok",
  "observed_at_ms": 1793000000000,
  "plan": "plus",
  "windows": [{
    "label": "5 hours",
    "used_percent": 42.5,
    "resets_at_ms": 1793003600000
  }],
  "message": null
}
```

`status` is `ok`, `unavailable`, `unsupported`, `expired`, or `error`. The
observation time, plan, reset time, and message can be null. Percentages can
exceed 100. Unknown quotas have no windows; an empty list does not mean zero
usage. Errors contain safe diagnostics, never credentials or raw provider
responses. This request has no pane target: the server's provider environment
selects the local account. Clients must not attribute these quotas to an SSH
agent or a pane with different credentials. The Agents panel caches per
provider and preserves the original observation time when a refresh fails.
The server also retains successful observations across callers: an `error`
response may carry the previous windows, plan, and original observation time.
These values are stale. Claude observations are cached for five minutes, and
rate-limited checks back off from 15 minutes to one hour while honoring longer
`Retry-After` delays.

## Web interface commands

Six commands serve the mobile web interface. Each requires `RunCommands`.

- `HttpSection {id, label, module, directory}` adds a section to the builtin web
  app, or replaces the sender's section with that ID. Any plugin with the web
  capability and `shared true` can send it. The reply is Unit.
- `GetHttpSections` returns the registered sections in registration order, each
  with `id`, `label` and the module's URL. It includes the reserved sections of a
  plugin that is reloading or crashed.
- `HttpRespond {request_id, response}` answers one web request delivered to
  this instance. `response` is JSON:
  `{"status":200,"headers":{"content-type":"…"},"body":"…"}`. An unknown or
  already answered `request_id` is ignored.
- `HttpAssets {prefix, directory}` freezes a directory of static assets
  (plugin-relative, or `builtin:web/static`) under a URL prefix such as
  `/static/`.
- `HttpPublish {path, content_type, body}` publishes a public, pre-rendered
  page such as `/` or `/login`.
- `AgentView {id, request}` runs a native agent-view operation. The reply
  arrives as `CustomMessage("agent-view-response", {"id", "reply"})`, where
  `reply` is `{"ok": …}` or `{"error": {"code", "message"}}`.

`HttpAssets`, `HttpPublish`, `AgentView` and `GetHttpSections` are reserved for
the configured web plugin (`web { plugin … }`) and builtin plugins; any other
plugin gets the error "reserved for the configured web plugin".

### Web sections

`HttpSection` freezes `directory`, a plugin-relative directory, with the limits
of `HttpAssets`. The host derives every address from `id`: the files are at
`/static/plugins/<id>/`, the module is `/static/plugins/<id>/<module>`, and
authenticated requests at `/api/plugins/<id>` and below reach the sender's web
hook. The files are public.

| Field | Rule |
|---|---|
| `id` | `^[a-z][a-z0-9-]{0,31}$` |
| `label` | 1 to 32 characters, not blank, no control characters |
| `module` | A `.js` path inside `directory`. Components use letters, digits and `. _ ~ -`, and do not start with a dot. The whole URL has at most 256 characters |

The first plugin to register an ID keeps it until it unloads. Another plugin's
request for that ID fails, and so does a ninth section. A refused command
changes nothing. An instance that is unloading, reloading or crashed cannot
register, including in `BeforeClose`.

A reload or crash withdraws the files of the plugin's sections and reserves their
IDs. Their requests get `503` with `Retry-After: 5`, and the app keeps listing
them with their last label and module. A reload that finishes frees the IDs
that the new instance did not register in its load. A reload that fails keeps
them all reserved.

When that list changes, the host sends the builtin app
`CustomMessage("web-sections-changed", "")` with the next listener pulse, at
most 500 ms later. The app reads the sections again and publishes its pages.

Sections apply only to the builtin app, `yinz:web`. With a custom app or without
a web interface, the host checks the fields and the sender, then ignores the
section. Hosts from before this command refuse it as unknown.

### Native agent views

`AgentView.request` is a JSON object of at most 64 KiB. Subscribe to
`CustomMessage` and correlate `agent-view-response` by the caller's `id`.
Only the configured web plugin and builtins with `RunCommands` may call it.
Use the existing `shared true` plugin configuration for a session-lifetime web
handler that survives terminal detach. Operations reject unknown fields. No native action enum is accepted from a guest.

| `op` | Fields | `ok` payload |
| --- | --- | --- |
| `list` | optional `pane_annotation_keys` | `{session, now_ms, counts:{waiting,busy,idle}, agents:[row]}` |
| `launch_choices` | optional registered `project` | `{server_instance, providers, projects, worktrees:[{branch,path}]}` with a null branch for a detached checkout |
| `launch` | `submission_id`, `kind`, `project`, `checkout` | `{session, pane_id, kind}` |
| `launch_status` | `submission_id`, `agent:AgentRef` | `{session, pane_id, agent}` |
| `destinations` | `agent:AgentRef` | `{groups:[{id,name,tabs:[{id,name,incarnation}]}], current_group, current_tab, allow_new_group}` |
| `move` | `agent:AgentRef`, `destination` | `{"ok":true}` |
| `close` | `agent:AgentRef` | `{"ok":true}` |
| `history` | `run`, optional `agent` (live lookup), `query` (default empty), `from`, `worker`, `before`, `after_revision`, `tz`, `pane_annotation_keys` | History page below |
| `hit` | `run`, `revision`, optional `tz` | History page with context/latest navigation |
| `event` | `run`, `revision`, optional `tz` | `{header:string, markdown:string, tool:string}` |
| `tools` | `run`, either `revisions` (1–30) or `range` with optional `before`, optional `tz` | Reader; range mode also includes `page` |
| `file` | `run`, `path` (relative to the run's directory, or absolute beneath it; at most 4096 bytes) | `{text, truncated}`: up to 256 KiB of UTF-8 text from a regular file. Local runs on this host only; symlinks are refused and Bubblewrap runs must be inside their checkout. Otherwise `not_found`; non-text files are `invalid` |
| `usage` | `agent` (live lookup) | `{usage:ProviderUsage, display}`; `display` holds the command palette's quota labels (`weekly_label`, `value`, `remaining`, `stale`, `short`, `other`, `compact`, `reset`), with percentages as remaining share |
| `prompts` | none | `{prompts:[{text,description}]}`: the newest distinct prompts, at most 500 |
| `assistant_reply` | `agent:AgentRef`, `run` (the live agent's current run), `filter` with optional `main_only`, `query` (at most 1024 bytes), `revision`, `after`, `turn` | `{reply:{revision,text}}`, or a null `reply` |
| `prompt` | `agent:AgentRef`, `submission_id`, `text` | `{response:AgentResponse}` |
| `submission_status` | `agent:AgentRef`, `submission_id` | `{response:AgentResponse}` |
| `discard_submission` | `agent:AgentRef`, `submission_id` | `{response:AgentResponse}` |
| `screen` | `agent:AgentRef`, `lines` (1–200, default 80) | `{response:AgentResponse}` |
| `terminal` | `agent:AgentRef`, optional opaque `after` | `{response:AgentResponse}` |
| `terminal_input` | `agent:AgentRef`, `data` as base64 keyboard bytes, a native `KeyWithModifier`, or `{"mouse":"<base64>"}` (1–32768 encoded bytes per batch) | `{response:AgentResponse}` |
| `terminal_stream` | as `terminal` | as `terminal`. The web listener dispatches this operation's route before it opens a native terminal socket; see [WEB.md](WEB.md#terminal-socket) |
| `keys` | `agent:AgentRef`, `keys` (1–8) | `{response:AgentResponse}` |
| `focus` | `agent:AgentRef` | `true` |

Only `list` and `history` accept `pane_annotation_keys`. Supply an array of
zero to eight distinct case-sensitive strings, each at most 128 ASCII bytes
and matching `[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)+` in full. Each selects a
literal top-level pane key. Invalid selectors, including JSON null, return
`invalid` before lookup. Other operations reject this field.

The admitted caller's `ReadApplicationState` grant enables selected values
on the native list row or History's resolved `live` object. Without the grant
the normal view succeeds with the projection omitted. The host reads the pane
in that snapshot for a unique local id or scoped peer detail id. Peer data
reflects its published checkpoint. A retargeted History page uses the live
row it displays. Stored, absent or ambiguous targets have no projection.

The optional `pane_annotations` object preserves JSON types, including explicit
null. In native row order and then selector order, the host admits complete
entries of up to 32 levels and 4 KiB of compact JSON after escaping. The object
may occupy 8 KiB and the added fields together may occupy 64 KiB including
their framing. Missing or oversized entries are skipped independently. An empty
object is omitted.

Launch accepts `{type:"existing",path}` or `{type:"new",branch}`. Use the advertised
`server_instance`, a period, and a fresh random nonce as the submission ID. After
an uncertain response, repeat the same body to retrieve its launch receipt.
Reusing the ID with different choices, across CLI and web, or for a web retry
against an untagged historical receipt returns `launch_conflict`. Historical receipts
remain available by ID through CLI `launch-status`. If the requested group has
no open tabs at reservation, `destination_closed` permits a fresh submission
with a new ID and an omitted group to use the active group. `launch_rejected`
means that preparing the checkout failed before any agent was started, with no
cleanup left to do. Correct the choices and submit them with a new ID. The first
response carries the preparation error. Repeating the submission returns the same
code with a fixed message, because the receipt does not keep the error. A
worktree or branch that the attempt left behind is never deleted. While it exists,
both messages name it; launch into a kept worktree with `{type:"existing",path}`. Other
failures leave the outcome to the receipt. If the reserved tab
closes during preparation, the browser keeps the failed submission for inspection.

After a successful launch, poll `list` for a complete local `AgentRef` whose row matches the receipt's `session`,
`pane_id` and provider (`kind`). Send `{submission_id, agent}` to `launch_status`
using the original submission ID. Open the conversation only after verification
returns the expected `{session, pane_id, agent}`. A stale receipt or changed
target returns `target_changed`. To recover, repeat the saved `launch`
submission with the same ID and body.

For move, send `{type:"tab",group,tab,incarnation}`, `{type:"new_tab",group,name}`
or `{type:"new_group",name,tab_name}`. Names are optional. The incarnation
must match the advertised tab even if the numeric ID has since been reused.
The serving screen checks the complete local agent reference before listing
destinations, moving, or closing. Local live rows include the current
`location` with `group` and `tab` name/ID pairs.

`AgentRef` is `{id, kind, session_id}`. All identity strings must be nonblank
and contain no control characters. Actions take a fresh snapshot and require a
unique match for the complete identity.
Terminal reads return `response.terminal` with native `cols`, `rows`, an opaque
`cursor` of at most 64 bytes, `snapshot`, `snapshot_continues`,
`supports_kitty_keyboard_protocol` and base64 VT `data`. Reset and resize the
emulator when `snapshot` is true. Snapshots larger than 256 KiB arrive in parts.
After writing each part with `snapshot_continues: true`, immediately request the
next part with its cursor. After the final part, immediately poll its live cursor and
apply the delta before enabling input. If that read returns a replacement
snapshot, follow its final cursor to live output as well. A missing `snapshot_continues`
defaults to false. A read awaiting a complete parser boundary has no frame and
can be polled again.
Prompt, terminal input, terminal reads, screen and keys also recheck kind and conversation on the owning screen.
The screen encodes physical keys using the pane's current keyboard mode. Mouse
batches must consist entirely of complete legacy or SGR reports. They reach the
PTY without changing the agent input revision. A base64 keyboard string with
the same bytes still counts as keyboard input.
Local requests use `WebGuarded`. Peer requests use `WebPeerGuarded`, which
also checks the running Screen instance before dispatch. The host uses the
snapshot's scanned socket owner for one dispatch attempt. An older peer
cannot dispatch the new variant.
Focus revalidates selectability and suppression and uses the first attached
terminal. Local focus executes in that same screen turn through the palette's
focus core; a pending terminal layout returns recoverable `unavailable` for retry.
Peer focus requires matching scanned and published names, then sends the
read-only `VerifyFocus` action to the scanned socket in the existing
`WebPeerGuarded` envelope. The peer checks the running instance, canonical
pane, provider, conversation, selectability and suppression before replying.
The probe and final serving Screen check share a five-second budget. A
successful probe permits the serving Screen to recheck its cache and dispatch
the palette's name-based session switch. The destination can still change
between verification and terminal reconnect. A rename awaiting publication,
an older peer that cannot verify Focus, or a timeout returns recoverable
`unavailable`. A confirmed identity mismatch returns `target_changed`.

Rows contain `id`, `ref`, `session`, `current_session`, `pane_id` (canonical),
`pane` (display number), `provider`, `model`, `effort`, `state`, `glyph`, `status`, `host`, `title`,
`activity`, `project`, `branch`, `last_reply` (`{revision,text,truncated}` or null),
`last_hook_at_ms`, `focused`, `selectable`, `suppressed`, `directory`, `run`,
`wait_needs_a_person`, `source`, `can_prompt`, `prompt_unavailable` and
`usage_unavailable`. Each row and history header carries `model` and `effort` as
strings, with null for each unknown value. Population, labels, presentation,
live headers and quota reasons reuse the terminal palette. The list orders rows
by owning session and pane ID so reports leave agents in place.
A web row previews the last reply in the
main conversation. Its revision identifies the archive entry even when the preview
is truncated. Web List associates labels with individual
snapshot rows even when their public row IDs coincide. Exited panes and Exited agent records
are excluded from both live lists; their retained run history remains readable.
`can_prompt` describes complete identity, independently of current input readiness.
Missing conversation IDs report `Agent has no conversation ID`.

Peer List and live History rows with current instance metadata carry
`detail_id`. This opaque selector binds the running Screen instance, canonical
pane ID, provider and optional conversation. The checkpoint incarnation stays
private. The selector remains stable through rename, checkpoint republication
and run discovery, and is also the peer's `ref.id`. Public row IDs and local
refs keep their existing format. Ambiguous peer selectors and missing instance
metadata leave the row visible with stored-run access when available.
History and Usage accept the selector in the existing `agent` field, with legacy
IDs eligible for local live rows only. Usage returns `not_found` without a
unique binding. Action requests continue to carry `AgentRef`.

Web `prompt` text beginning with `/` uses command submission for Claude, Codex
and Pi, with arbitrary command names and arguments. It retains the same complete
identity guards, limits and submission ID as ordinary prompts. The command token
is typed and arguments are bracketed-pasted. Other providers reject slash input
as unsupported. `command_sent` confirms the input and submit-key writes only;
`acknowledged` remains false, and no prompt turn completion is implied. Inspect
pane output for provider rejection or dialogs. Retrying the same ID returns its
retained command delivery result without another write. Conversation changes
after the submit key do not turn delivery into prompt completion.
Commands are delivered to idle and working agents alike.

History pages contain `run`, `retargeted`, `agent_gone`, `live` (row or null),
`header` (`name,status,location,started,task,project,branch,session_id,details`),
`events`, `earlier`, `next_from`, `previous_run`, `origin_run`, `resumable:false`,
`status`, `navigation` and `activity_ranges`. Run-only reads need no live snapshot.
A missing or ambiguous live lookup sets `agent_gone` and still reads the supplied
run. A unique match whose current run changed sets `retargeted`, returns the new run and clears old
worker/page/delivery cursors. Clients must replace their cached run on retarget.
`tz` uses the palette's requesting-client timezone rules; omitted/invalid zones
use its explicit unavailable-zone behavior, never the server's local timezone.

Each event has `revision`, `revisions` (one revision for ordinary events, empty
for grouped activity), `range`, `kind`, `created_at_ms`, `time`, `markdown`,
`truncated`, `tool_calls` and a closed `request` for its event/hit/tools reader.
`navigation` maps native row IDs (`earlier`, `continue`, `latest`, `context`,
`received`, `previous`, `origin`, `event:…`, `tools`) to callable requests.
It omits archived search, workers-picker and resume actions. Current-run history
navigation (`earlier`, `continue`, `latest`, `received`) preserves the original
optional `agent` ID, including while that agent is gone. Follow requests as
returned, reapplying `tz`; each bound request takes a fresh live snapshot and
updates the live row/header. For example, a live-bound response may return:

```json
{"op":"history","run":"R","agent":"live:session:7","worker":null,"before":null,"after_revision":42}
```

If the agent disappears, this refresh keeps reading R with `agent_gone:true` and
`live:null`, and its returned refresh still carries the agent ID. If the agent
returns or changes to R2, following that refresh detects it; a changed run returns
`retargeted:true`, R2 content and navigation bound to R2. Replace cached history
on retarget: old worker, page and delivery cursors have been cleared.
`previous`/`origin` links deliberately omit `agent`, even for self-referential
lineage, so intentional stored-run browsing stays independent of the live agent.
Run-only history and hit/event/tools inspection also remain independent; those
reader operations do not accept `agent`. Worker scopes can be supplied on
history/range requests.

Chronological `before` is `{created_at_ms:number|null, revision:number}`; null
sorts before dated entries, with revision breaking timestamp ties. `range` is
`{start:Cursor|null, end:Cursor|null, worker:string|null}` with exclusive, ordered
prose boundaries. `after_revision` is an inclusive revision delivery watermark;
it cannot be combined with `before`. `from` is the search continuation (or a
legacy empty-query delivery watermark), independent of chronological paging.
Search cannot combine with worker/before/after_revision; `from` cannot combine
with worker/before/after_revision. Revisions must be positive (delivery/from may
be zero) and below `i64::MAX`, leaving space for the next revision. Cursor times
are bounded to years -9999 through 9999.

Follow `earlier` navigation for older messages, `continue` for search pages and
`received` for live revision delivery. Before merging events, remove cached tool
activity whose range overlaps any `activity_ranges` interval in the same worker
scope. Preserve replacement intervals even when no new event occupies them.
Then merge by revision and order by timestamp/revision. This retains tools across
earlier pages and handles late revisions without duplicate prose. A boolean
`earlier` and scalar `next_from` alone do not encode current palette navigation.
Range tools return a Reader with readable retained previews and the native page
under `page`; `header` remains a string. Truncation/status remain visible; these
are bounded previews, not full raw archived payloads.

Prompts are nonblank, at most 32 KiB UTF-8 and contain no control characters
except newline/tab. Submission IDs are 1–64 ASCII letters, digits, `.`, `_`, `-`.
Prompt delivery reuses `wait:false`, a 30000 ms timeout and the existing retry
state machine. Keep the same submission ID after uncertain delivery; there is
no automatic resubmission. A retained rejection remains a rejection on retry.
The read-only `submission_status` operation looks up the ID on the guarded local or peer agent. An acknowledged receipt carries the turn ID when available. An unknown or expired ID returns `status_unavailable`, which leaves delivery uncertain.
Prompts to a working built-in agent return `steered` once the text and submit key are
written. `acknowledged` remains false; the agent takes the text up later, and
`submission_status` then reports `submitted` or the turn's outcome if the agent
acknowledges it. Retrying the ID returns `steered`, or `submitted` once
acknowledged, without another write. A prompt sent
while an earlier one is still being delivered, or awaits an idle agent's
acknowledgement, is held and then delivered. A refusal caused by an unconfirmed
earlier submission carries `unconfirmed_submission`, that submission's ID; the
field is omitted otherwise. The `discard_submission` operation asks the guarded
local or peer agent to release that unconfirmed claim and never sends terminal
input. Success returns `ok` with the discarded `submission_id`. If no such claim
remains, it returns `status_unavailable`. A refusal returns `rejected` or
`target_changed` with a message, for example while a newer prompt still awaits
acknowledgement. Native also releases unconfirmed claims once the agent settles.
Keys are exactly `esc`, `enter`, `tab`, `up`, `down`, `left`, `right`, `backspace`,
`y`, `n`, `1`–`9`. Screen output removes Unicode controls except newline/tab.
No restart, interrupt, pane close or spawn action is exposed.

Errors use `{error:{code,message}}`: `invalid` for request validation,
`not_found` for missing usage targets/retained events, `target_changed` for
missing/stale action refs, `paused` during update pause, `unavailable` for
snapshot/focus timeout or detached focus (`No terminal attached`),
`launch_unknown` for a launch whose outcome is uncertain, and `failed`
for routing/storage failures. Snapshot/focus replies have 5 s bounds; peer
controls share one 32 s send/receive/cleanup deadline. Non-success native
`AgentResponse` outcomes remain under `ok.response`, including uncertain prompt
outcomes with the original submission ID. Detached list/history/prompt/read/key
requests do not require a palette or terminal client. Focus succeeds as
`{"ok":true}`, not a fabricated `AgentResponse`.

See [the builtin mobile app](WEB.md#builtin-mobile-app) for examples of these operations.

### Directory project resolution

`ResolveProject {directory}` requires `ReadApplicationState`. It resolves a local
host directory (relative to the plugin working directory when not absolute) with
the shared project registry and published repository locations. The reply is
`{identity, name, root}`, or `null` for a folder with no project. Invalid or missing
directories and failed probes return errors. The host reads the shared registry;
the plugin does not need `PluginData`, `ReadFiles`, or `RunCommands`.

Remembered roots can contain several repositories. Registered discovered projects,
subdirectories and linked Git worktrees use the project membership rules. For an
unregistered checkout, the resolver supplies its
repository identity without registering a project. Published custom-provider
matches take precedence over Git; this command does not invoke provider plugins
for directories outside their published snapshot.

`identity` is an opaque persistence key, distinct from the display `name`. For a
registered project it is `project:<registered-root>`: renaming the display name,
changing branches, and entering linked worktrees or member repositories do not
change it. Moving or merging project roots can change it; it is not a permanent
UUID. Unregistered checkouts use the arrangement key based on provider identity,
normalized Git remote, or host-qualified Git common directory, in that order.
Registering such a checkout can change its key. `root` is the local configuration
root (the primary checkout for Git), not the identity of a multi-repository project.
Store the returned identity rather than deriving a key from `name` or `root`.

`GetClientTimezone {client_id?}` defaults to the acting client. Its nullable string
is the validated report: an IANA name, POSIX rules, a fixed UTC offset, or `tzif:`
followed by base64 TZif data. It returns null for an attached client that has
not reported a zone or whose report is missing or invalid, and when the selector
is omitted and the acting client has since detached. An explicit `client_id`
that no current attachment holds, such as an ID retained after its client
disconnected, raises the error `timezone client has disconnected` instead.
Explicit rules are parsed as rules, never as filesystem paths.

`GetLocalUtcOffset {epoch_ms, client_id?, timezone?}` returns seconds east of UTC
at the requested instant, including DST and historical transitions. Select either
a client or an explicit rule string; supplying both is an error. Missing/invalid
selected rules or an out-of-range selected timestamp return null, with no
server-zone fallback. A `client_id` with no current attachment raises the same
disconnect error as `GetClientTimezone`. Omitted selectors preserve the
server-local behavior and its fallback to the current server offset for
out-of-range timestamps.
`GetLocalTime` also remains server-local. These queries require no permission;
`ListClients` still requires `ReadApplicationState`.

`ClientTimezoneChanged` requires no permission and broadcasts every subject
client to all subscribed instances (pane, background/headless and shared).
Successful attachments publish their current value, including null. Validated
report changes publish updates; identical reports within an attachment are
suppressed. Disconnect clears the state and publishes null. Every new attachment
publishes again, including reused IDs. Subscription requests a snapshot of all
attached interactive clients, including unknown zones, ordered with live updates;
snapshot duplicates are allowed. Snapshots are scoped to the subscribing instance
and its runtime generation. The payload's `client_id` is the subject, while the
callback retains the recipient's normal actor. Select the subject explicitly
when resolving its offset.

Events that arrive while an instance loads, including a snapshot requested by a
subscription in `load`, are delivered before palette messages that arrive during
the same load. A provider registered in `load` after its subscription therefore
answers discovery with the snapshot applied. An instance still waiting for a
permission answer receives those events only after the answer, but serves the
palette without waiting for it.

A null payload does not distinguish a disconnect from an attached client without
a report. Treat it as invalidating that subject's cached zone and offset, and
present the zone as unknown without querying the subject in response: after a
disconnect, the explicit query raises. A later attachment publishes the subject's
value again. Handle the disconnect error wherever a retained ID is queried
outside an event, such as on a timer or in a deferred continuation.

`ListClients` captures each client's `timezone` with the listing snapshot, before
asynchronous process enrichment. Palette discovery, source refresh and execution
contexts carry `timezone: string | null` for the requesting client at the time of
each request. Older omitted fields decode as null.

An offset of zero is valid at UTC. Callers can distinguish the integer
`0` from `null`, which indicates an unavailable offset.

### Migrating Rust plugin reply decoders

The WASM-era `yinz-plugin-api` crate and its protobuf reply format have been
retired. Code that decoded those messages must migrate its plugin calls to the
Rust SDK and consume the values documented above. For example,
`GetClientTimezone` returns a string or null directly. Null means the selected
attached client has no usable report. A retained explicit `client_id` whose client
has disconnected raises an error rather than returning null; handle it wherever
migrated code maps a missing zone to unknown. The client/server IPC
schema continues to serve Yinz clients and servers.

## Authenticated HTTP transport

The configured web plugin receives authenticated requests through its v1 web hook.
Requests below `/api/plugins/<id>` go to the plugin that registered
[that section](#web-sections) with the builtin app. Until the app is ready, all
requests get `503`. Each request includes `id`, `method`,
`path`, `segments`, `query` (last value wins), `query_pairs` (ordered duplicates),
`headers`, `body`, `auth`, `client`, `attached`, `server.session` and `deadline_ms`.
Only `accept`, `accept-language`, `content-type`, `if-none-match` and `user-agent`
are forwarded. `auth` contains the public session ID and label; bearer tokens,
cookies and proxy identity headers stay native. Detached requests have a null
client. An attached call and its continuations retain the selected acting client.

`HttpRespond`, `HttpAssets`, `HttpPublish` and `AgentView` require `RunCommands`.
The last three also require a builtin identity or the configured web target.
A section plugin answers its own requests with `HttpRespond`. Only the selected live parent instance of that target can publish its site;
named workers cannot publish or answer a parent's requests. Each incarnation has
its own reply slots, capped at 64. Unknown, duplicate and closed replies are ignored.
Unload, reload, failed initialization and crashes close waiting slots as unavailable.
A retired incarnation cannot publish over or retire its replacement's snapshot.

`HttpRespond.response` is JSON with integer `status` (200–599), string-valued
`headers` and string `body` (at most 4 MiB). A nonempty body requires content-type;
304 bodies must be empty. Allowed response headers are content-type, etag,
cache-control, vary, retry-after, location and nonempty x-yinz-* names. Names and
values must satisfy HTTP syntax. Location requires a 3xx response and a safe
root-relative URI; authority, backslashes and escaped slash/control attacks are
refused. Invalid matching replies fail as 502. Native security headers remain
authoritative, API caching is always no-store, and Vary includes Authorization.
Unavailable replies are 503 with Retry-After (starting: 1 second, busy: 2,
unavailable or paused: 5); the HTTP deadline produces 504. Failed targets are
unloaded before automatic restart, with a 30-second restart interval.

`HttpAssets` freezes a plugin-relative directory or `builtin:<relative-path>`
from the session's retained builtin tree. All directory components are confined,
symlinks and special files are rejected, and reads are bounded: depth 6, 256
allowlisted files, 2 MiB/file, 8 MiB/tree. Extensions are js/mjs, css, svg, png,
ico, webmanifest, json, woff2 and txt. ETags contain the first 16 SHA-256 bytes.
Public prefixes use lowercase letters, digits, slash, underscore and hyphen,
with leading/trailing slash; API paths are reserved. Up to four prefixes may
coexist, including nested prefixes resolved by longest match.

`HttpPublish` accepts exact canonical public paths and HTML (`text/html; charset=utf-8`),
manifest (`application/manifest+json`) or text (`text/plain; charset=utf-8`).
Pages are limited to 16 and 512 KiB each. A page cannot lie under an asset prefix,
regardless of publication order. Replacing an existing page/prefix uses its
existing slot. Failed publication preserves the prior immutable snapshot.
Public GET/HEAD/ETag requests are served natively without guest calls.


The authoring SDK preserves the guest request and response envelopes above.
HEAD uses explicit HEAD > GET fallback > wildcard after path specificity; the
handler still sees HEAD and sends one ordinary representation. Native response
finalization suppresses HEAD bytes and supplies representation content-length.
Request-created async operations have a local ownership scope retired on every
terminal path; borrowed pre-existing operations survive and native commands
already sent are not rolled back. AgentView's SDK error string is additive and
versioned; the native `{id,reply:{ok:...}|{error:{code,message}}}` wire shape is
unchanged. See the SDK guide for explicit status mapping and trust boundaries.
