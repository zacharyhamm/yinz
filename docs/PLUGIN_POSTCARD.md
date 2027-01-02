# Postcard runner contract

Current hosts prefer Postcard automatically after a compatible
[JSON v1 handshake](PLUGIN_RUNNERS.md#handshake). The Rust SDK advertises
support by default. JSON-only runners need no changes. The
[delivery comparison](PLUGIN_DELIVERY_COMPARISON.md) covers the gains,
memory regressions and measurement limits.

The host keeps a shared parent that advertises `pipe` and all its named
workers on JSON v1. The parent can register [named commands](PLUGINS.md#named-commands)
after startup, and any of these processes can answer them. Keeping the
entire provider on JSON v1 preserves the 32 MiB reply limit across mixed
versions without retrying an executed command.

## Diagnostics and rollback

For a trusted manifest whose runner supports Describe, compare these
two offline probes in the same configuration.

```sh
yinz plugins check NAME --handshake
env YINZ_PLUGIN_FORCE_JSON=1 yinz plugins check NAME --handshake
```

The probe starts a separate parent and runs Initialize and Describe.
Check its reported codec and capabilities. For a running instance, use
`yinz plugins log TARGET`. Match the plugin, client and generation in
the Info records with `phase=worker_ready`. Check both `role=parent`
and `role=worker`. Each process negotiates afresh, including after reload.
The codec field records the result without logging frame contents.

| Observation | What to check |
|---|---|
| `codec=yinz-postcard/1` | The peers agreed on individual messages. Check the effective capabilities for the required hooks. Ready alone cannot guarantee a negotiated Render or worker Event. |
| `codec=json/1` | Expected for shared pipe providers and their workers. Also check for a legacy peer, a missing exact capability, a force setting or a valid decline. The old `YINZ_TEST_PLUGIN_POSTCARD` flag has no effect on current builds. |
| `codec=unavailable` or startup failure | Check the runner identity, stderr, startup deadline, frame bounds and selection against the transcript. A malformed offer or false decline fails startup. |
| Missing event after startup | Inspect skipped event diagnostics and the selected codec's budgets. A failed exchange can retire the runner. Reconcile any external effects before issuing another command. |

To roll back one configured SDK runner, set `YINZ_PLUGIN_FORCE_JSON` to
the string `"1"` in its [environment](PLUGIN_RUNNERS.md#runners), apply
the configuration and run `yinz plugins reload TARGET`. For a server-wide
rollback, start a replacement server with `YINZ_PLUGIN_FORCE_JSON=1` in
its environment. The host checks this before applying runner overrides.
A child can suppress its own advertisement but cannot re-enable offers.
Changing a CLI client's environment leaves existing server processes
and live streams unchanged.

Confirm `json/1` on each new generation and exercise a callback and
worker reply. If necessary restore the previous executable and matching
configuration, then start fresh processes. Remove the override and
repeat the same checks to restore automatic selection. Never change a
codec midstream or replay a command with an unknown outcome.

## Independent message selection

The Rust SDK advertises both `yinz-postcard/1` and
`yinz-postcard-messages/1` in Ready by default. Released hosts check
the first capability before the second. Across host versions, advertise
both for individual messages (`PostcardMessages`) or omit both for JSON v1.
With only `yinz-postcard/1`, current hosts send JSON Initialize, but older
releases may send a family offer (`PostcardOffer`) and wait for a reply.

Allow up to 1,536 revisions and 262,144 bytes per control payload. The opening object
key must fit in the first 65,536 bytes, including whitespace. Check it
before allocating the remaining body. Use `Handshake::limit()` when
reading a selection. The current offer has 1,091 revisions for 1,066 IDs.
The host recomputes the exact sorted selection from both sets of identities.
Both sides require all mandatory IDs. An unmatched optional ID becomes
unavailable. Never retry a missing message using an unselected revision or JSON.

The [message registry](../yinz-plugin-protocol/src/postcard/messages.rs)
assigns the following envelope 1 IDs. The
[frame samples](../yinz-plugin-protocol/src/unit/postcard/messages.hex)
are sorted by ID and revision. Use the
[explicit Postcard tags](../yinz-plugin-protocol/src/postcard/wire/tags.rs)
for every tagged field, independent of language enum order.

| IDs | Direction | Contents |
|---|---|---|
| 1, 5, 7–19 | Host to runner | Existing lifecycle layouts in the table below |
| 30–36 | Runner to host | Finished Unit, Frame, Unchanged, Status, Pane, Names, Error |
| 40, 41, 42 | Request, success, error | Opaque scripted callback |
| 100–165 | Host to parent | Individual Update events |
| 300–365 | Host to worker | Same event numbers plus 200 |
| 1000–1302 | Runner to host | Individual commands |
| 2000–2302 | Host to runner | Request ID + 1000, with its own success revision |
| 3000–3302 | Host to runner | Request ID + 2000, with its own error revision |

Unit, Status and Error are mandatory Finished paths. Each uses the
Terminal record with its own fixed Outcome tag. A Render needs both
Frame and Unchanged. Describe needs Pane and DescribeNames needs Names.
Require Message and at least one worker event for workers. Continue to
apply Ready capabilities, grants and role checks. IDs 2, 3, 4, 6, 20,
21 and 22 are permanently retired.

Each Update or worker event starts with Call. PaneUpdate IDs 105 and 305
have two revisions. Revision 1 carries ManifestV1 immediately after Call.
Reject a present display title anywhere in the manifest, even an empty
string. Revision 2 carries EventV6 with Previous and PaneUpdate tags
followed by ManifestV2. AgentProvidersChanged IDs 160 and 360 also have
two revisions, [described below](#agent-provider-fields), as do the
events that [carry actions](#actions-and-bindings). All other
events currently use revision 1 and the corresponding EventV6 branch. Check every tag against the envelope ID.
For example, ID 109 carries Previous, Report, Timer and the finite f64
bits. Its revision is independent of both pane IDs.

A command carries RequestHeader with the grant, actor scope, permission
ID, selected success and error pairs and a sorted list of required
completion pairs. Each pair is two var-u16 values, ID then revision.
Follow it with RequestBody, including the family and command tags.
Use the [native direct projections](../yinz-plugin-protocol/src/postcard/wire/controls/direct.rs)
for all 44 direct commands and their results. Subscription sets use
unique parent Update IDs. Configuration, control and service payloads
reuse their frozen native declarations.

Before sending or dispatching, check the selected request, success,
error and [completion paths](../yinz-plugin-protocol/src/postcard/callback/individual.rs).
Compute the list from the actual command and the initiating role. For
example, a streaming RunCommand requires both output and result on that
role's pipe. ListClients requires the list on the requesting pipe.
ScanHostFolder requires FileSystemUpdate on that pipe. WatchFilesystem
also requires create, read and delete events. RestartAgentPane and
RunCommandInPane give the replacement command the caller's generation
and require CommandPaneReRun and CommandPaneExited on its pipe.
RerunCommandPane preserves the held command's origin, if any, so it
declares no events on the caller's pipe. RunAction requires open and exit
notifications when it gives a command or editor the caller's origin.

PostMessageToPlugin and InterceptKeyPresses target the parent. For a
worker call the host checks the parent generation's selection before
dispatch. The worker omits these parent events from its completion list.
Permission requests complete through private PermissionResult (9).
Public permission broadcasts are optional. Before acquiring a temporary
subscription, the SDK checks both the deferred request and the eventual
Unsubscribe, including their success and error paths.

A success carries ReplyHeader with grant, successor and original command
ID, then SuccessBody with the designated family and result tags. An error
carries the same header followed by a diagnostic string. Bind either to
the exact outstanding command, even for two commands returning unit.
Use `Codec::encode_denial_for` with the received command's `origin()`.

A known raw SDK request uses the same selected native path. Raw callers
recover the v1 success projection, including literal JSON metadata. ID 40
is reserved for unknown or malformed direct requests. Its RequestHeader
selects IDs 41 and 42 with no completions, followed by one opaque JSON
value. A scripted peer can return ReplyHeader with command 40 and
opaque JSON or a diagnostic string. The production host only denies
these requests. This path never dispatches a command.

## Handshake and grants

The [wire transcript](../yinz-plugin-protocol/src/unit/postcard/messages.jsonl)
contains four complete JSON payloads in order. Prefix each with its unsigned
four-byte big-endian length, without a newline. The transcript test compares
the offer and selection byte for byte and verifies the table below.

1. Host sends unchanged v1 Hello, grant 1, versions [1], no extensions,
   maximum payload 100663296 bytes, stderr bound 65536 bytes and deadline
   30000 ms.
2. Runner sends v1 Ready for grant 1, version 1. After v1 validation
   call `Handshake::after_ready`. Skip the offer if either capability is
   missing or for shared parents with `pipe` and their workers.
3. To upgrade, the host sends `PostcardMessages` with exchange_id 1,
   envelope 1 and a list of revisions. Each record carries a positive ID and revision,
   whether the message is required, and a lowercase SHA-256 identity. Each
   pair occurs once. Required status is consistent across an ID.
4. Runner sends PostcardSelection containing its own inventory and the
   selected [ID, revision] pairs sorted by ID. For each ID take the highest
   common revision with identical identity. Skip unmatched optional IDs.
   Require every mandatory ID on either side. For incompatible envelopes
   or missing mandatory paths return PostcardDecline with the runner
   inventory instead. Check control frame limits before allocating.
   A JSON Initialize keeps the full v1 frame limit. Its opening object
   and complete key must fit in the first 65,536 bytes including whitespace.

The host recomputes the result from both inventories. An invalid control
frame, wrong grant, false decline or different selection terminates the
exchange. A valid decline continues with JSON. Switch only after the complete
selection is written and validated. Ready capabilities and permissions still
apply independently. A capability needs its corresponding negotiated message.
In particular, a pane needs Render and workers need both Message and Event.
Never send an omitted ID or silently mix encodings.
Keep this choice through cleanup. Retire the stream after interrupted writes,
failed exchanges and invalid grants. An ambiguous command must never be replayed.

Negotiation consumes no new grant. For example, host Initialize(2), runner
Finished(2), host Load(3), runner HostCall(3), host HostReply(3, next_id 4),
runner Finished(4), host Tick(5). Keep all v1 grant, generation, actor,
operation, port and permission checks in the session layer.

## Envelope 1

The same length prefix measures the entire binary payload, inclusive maximum
96 MiB. Its first six bytes are envelope version u8, direction u8 (1 host to
runner, 2 runner to host), message ID u16 big-endian and revision u16
big-endian. Exactly one Postcard body follows. Check the sender against both
the transport and registry. [Golden frames](../yinz-plugin-protocol/src/unit/postcard/frames.hex)
include the prefix, one hexadecimal frame per row.

| ID | Message | Direction | Revision | Required |
|---|---|---|---|---|
| 1 | Initialize | HostToRunner | 1 | yes |
| 5 | Load | HostToRunner | 1 | yes |
| 5 | Load | HostToRunner | 2 | yes |
| 7 | Tick | HostToRunner | 1 | yes |
| 8 | RetireClient | HostToRunner | 1 | yes |
| 9 | PermissionResult | HostToRunner | 1 | yes |
| 10 | Unload | HostToRunner | 1 | yes |
| 11 | UnloadStatus | HostToRunner | 1 | yes |
| 12 | Cancel | HostToRunner | 1 | yes |
| 13 | Render | HostToRunner | 1 | no |
| 14 | Pipe | HostToRunner | 1 | no |
| 14 | Pipe | HostToRunner | 2 | no |
| 15 | Palette | HostToRunner | 1 | no |
| 15 | Palette | HostToRunner | 2 | no |
| 16 | Web | HostToRunner | 1 | no |
| 16 | Web | HostToRunner | 2 | no |
| 17 | Describe | HostToRunner | 1 | no |
| 17 | Describe | HostToRunner | 2 | no |
| 18 | DescribeNames | HostToRunner | 1 | no |
| 19 | Message | HostToRunner | 1 | no |

## Payloads and evolution

Use the [wire declarations](../yinz-plugin-protocol/src/postcard/wire.rs)
in field order. Each call operation has its own ID. Call carries the grant,
instance generation, optional actor, restore flag and group continuation flag.
RequestHeader's outer actor option distinguishes bare scope from explicit scope.
The inner option distinguishes detached from attached. Options always emit
a 0 or 1 byte. Booleans use the same two bytes. Unsigned integers, enum tags
(starting at zero), sequence counts and byte lengths use minimal Postcard
varints. Counts, lengths and tags fit u32.

Data uses explicit JSON, native byte, array and object variants. Use a JSON
leaf for a complete opaque value, splitting containers into fields or array
elements where a typed native buffer occurs. Use typed byte positions only.
Never infer bytes from JSON contents. JSON is a length-prefixed UTF-8 slice
validated without numeric conversion or marker expansion. Object fields
carry UTF-8 names and preserve order. Validate the application value against
the operation or original command separately.

Revision 2 of Load and Describe carries configuration as unique string
pairs. Pipe uses the same rule for arguments. Palette and Web carry the
guest message and request as JSON. Finished.Pane carries a boolean and
Finished.Names carries a list of worker names. A zero-length Frame
clears the display. Unchanged retains it.

### Host callbacks

Scripted Rust hosts should build a success with `Granted::new(kind, reply)`
using the received command's kind, then call
`Codec::encode_success(id, next_id, success)`. For example, acknowledge
Subscribe with `TypedReply::Unit(())`. The generic `Codec::encode_host`
rejects Postcard replies because they lack the originating command.
Use `Codec::encode_denial_for` for errors.

Before dispatch, validate the grant and its successor, the acting scope,
the full command including subscription names, the selected reply tag and
the availability of any required completion. This also applies to raw calls.
A denial consumes one grant. An invalid reply grant or tag retires the
exchange. Never send another request to recover an uncertain outcome.

For [configuration commands](../yinz-plugin-protocol/src/postcard/wire/events/configuration.rs),
the command determines the allowed success tag through the reply model table.
An error or guarded conflict consumes the usual grant. A conflict is a
successful Rebind outcome. Menu commands carry actions even though menu
reports omit them. Configuration node arguments, properties and action
property values use bounded JSON leaves. Setting ranges carry finite f64 bits.

[Service commands](../yinz-plugin-protocol/src/postcard/wire/events/services.rs)
and their successes use the same frozen command index from the tag table.
Use this path for raw SDK calls too. Preserve agent and browser
payloads as strings and plugin-defined project values as opaque JSON.
Paths used by commands must be valid UTF-8.

For PluginDataChanged, EventV6 tag 1 carries the watch ID,
[rows](../yinz-plugin-protocol/src/postcard/wire/events/store.rs)
and the event's own truncation flag. Rows retain their columns, ordered
cells, truncation and cursor. Defaults, mutations, predicates and reads
share the same value tags. Real numbers and timer delays use finite f64
bits. Allow up to 64 MiB per command buffer or Git probe field. For data
replies and change events the same limit covers all blobs together.
A watch requires a delivery path for the initiating role.

### Agent provider fields

A provider's `model_env`, `effort_env` and `permission_env` templates and its
`slash_commands`, `reset_command`, `mid_turn` and `clear_key_mid_turn` input
settings need
[AgentProviderV2](../yinz-plugin-protocol/src/postcard/wire/events/providers.rs).
It appends three ordered maps to the launch record. To the input record it
appends a boolean, an optional string, an optional mode (tag 0 `joins`, tag 1
`queued`) and a boolean, in the order above. It changes nothing else.

| Message IDs | Revision with these fields | Layout |
|---|---|---|
| 1170 | 2 | RequestHeader, then the provider |
| 2170, 2171 | 2 | ReplyHeader, then the list |
| 160, 360 | 2 | Call, then the list |

When a peer selects an earlier revision the host omits
these fields and still sends the list. A runner cannot send a registration
that would lose them, and the SDK returns an error before writing it.

### Actions and bindings

Inside EventV6.Previous, EventV5 tag 2 is invalid. Tags 3 through 6 carry ModeUpdate,
InitialKeybinds, UserAction and ActionComplete respectively. A mode carries
the receiving client's own fields. Initial bindings remain a separate
event. Modes, keys, actions and layer sequences preserve order and repeats.

Revision 1 of each message below pins [ActionV1](../yinz-plugin-protocol/src/postcard/wire/events/actions.rs),
with tags 1 through 190. Revision 2 pins ActionV2, which adds tag 191
`RunMacro` (a name, then an ordered string map) and changes nothing else.

| Message IDs | Messages |
|---|---|
| 103, 142, 144, 152 | ModeUpdate, UserAction, ActionComplete and InitialKeybinds updates |
| 303, 342, 344, 352 | The same events for workers |
| 1166, 1167, 1168, 1208, 1244 | The commands that carry actions |

When a peer selects revision 1 the host sends NoOp in place of a later
action. A command that carries one fails before it is written.
Use the [frozen tag bytes](../yinz-plugin-protocol/src/unit/postcard/actions.hex)
followed by the listed fields in order. SkipConfirm prefixes another action.
Allow at most eight wrappers per action. Each uses one level of the
nesting budget and one action allocation. Unknown binary tags,
unrepresentable commands and excessive depth fail before dispatch. Keep
the existing v1 JSON projection for embedded styles, warp handoffs, resume
state and agent themes. Tiled children and configuration node children
refer back to the enclosing record. Input and rename buffers are native
bytes and share the 64 MiB aggregate allowance.

Before sending an event, apply [SDK action availability](../yinz-plugin-protocol/src/action_versions.rs)
to each action slot, replacing an unsupported action and all its wrappers
with one NoOp. Use the same guest view for guarded expectations. Keep
lossy editor and shell paths and omit pane-count swap sets in event
actions as in JSON v1. Commands never apply that fallback. Append an
action revision and new enclosing revisions when adding a tag. Leave
HostReply and unrelated messages alone unless their own payload changes.

### Typed pane, tab, launch and session callbacks

For each command in the
[control inventory](../yinz-plugin-protocol/src/postcard/wire/controls.rs),
use the Control branch of RequestBody and SuccessBody, including for raw
SDK calls. Check ControlValue against the
[command's reply model](../yinz-plugin-protocol/src/reply_models.rs).
Reject a JSON success for a typed call and a mismatched result tag even if
the two payloads could encode the same value, such as an absent terminal
and an absent plugin. Keep the original grant and actor checks on every path.

Write and WriteToPaneId carry up to 64 MiB of native bytes. Scrollback
uses Contents. Pane metadata uses literal JSON. Pane, tab, pane tab and
session queries pin PaneV2, TabV1, PaneTabsV1 and SessionV1 respectively.
A tab number retains its legacy zero alias for the first tab. Tab positions
are zero-based and stable tab IDs are separate targets. Launch paths require
UTF-8. Validate the target before launching, including nested multipane
commands. Transfer requests carry explicit pane or tab identities and
orphan adoption carries the supervisor ID.

Preserve session run, saved generation, tab incarnation, switch request ID
and expected bookmark fields. Confirmed client lists use the public ordered
client numbers. Reject a native attachment generation on a disconnect
request because converting it to a number would discard a condition.
The actor's attachment generation travels separately. The
[command fixtures](../yinz-plugin-protocol/src/unit/postcard/controls.jsonl)
exercise the v1 and binary codecs without applying the operations.

### Typed events

Inside EventV6.Previous, EventV5 tag 0 carries a pane manifest and tag 1
a [typed report](../yinz-plugin-protocol/src/postcard/wire/events/reports.rs).
Decode typed reports directly into the
SDK event shared by the ordinary hook and deferred waits.

Use zigzag varints for signed fields. A timer carries its f64 bits as a
u64 varint. Durations use seconds and subsecond nanoseconds. Maps carry
unique key-value pairs ordered by key. Pane identities distinguish terminals
and plugins even at the same number. Paths use the v1 readable UTF-8
projection. Pane annotations retain opaque JSON values. A marker-shaped
object in metadata is ordinary JSON. Session reports omit checkpoint host,
web peer and agent completion state. Menu items omit configured actions.

The [pane layouts](../yinz-plugin-protocol/src/postcard/wire/events/panes.rs)
are positional. PaneUpdate revision 1 uses PaneV1 with `name`. Read it as
`title` and set `display_title` to None. Revision 2 uses PaneV2 with `title`
and a required option tag for `display_title` in **each** pane. Reject
downgrade of any present value, including the empty string. Both revisions
pin session manifests to PaneV2, pane tabs to PaneTabV1 and layout tabs
to LayoutPaneV1. The [Python peer](../yinz-plugin-protocol/src/unit/v1_conformance/pane_peer.py)
checks both layouts with three panes and a subsequent callback and timer.

Pane output, command output, command result stdout and stderr, web result
bodies and web stream chunks use native event bytes. Their lengths
sum to at most 64 MiB per event, including both command streams together.
Check the aggregate on send and receive before copying into guest buffers.
The frame limit still applies. A native command or web completion carries
the original context as string pairs, so its body and context do not use
the opaque JSON budget. During unload keep each reply's actor and grant
order and restore the unload actor for Cancel.

### Frame budgets

Finished messages use UTF-8 directly for captures. Charge the
actual envelope and body size against the frame limit. Apply the v1 display
and log budgets independently to evaluation and binding. JSON escaping and
the v1 named-port base64 selection rules apply only to JSON frames.

Per frame, allow 4 MiB of opaque JSON, 32 nested containers, 65536 total
sequence elements and JSON container entries (empty JSON containers count
once), and 8 MiB of sequence storage. Text and bytes borrow the frame.
Check the remaining bytes, depth and cumulative budgets before reservation.
Extra bytes, invalid tags and truncated fields fail the frame.

If a command or web result exceeds these limits, the host sends a failure
with the original request context. A command gets exit code 2 and the reason
on stderr. A web request gets status 400 and the reason in the body. The
host refuses requests whose context would prevent even this failure from
fitting. A named command gets the usual `failed` result with its original
call ID. Substitution happens only before writing any bytes. Other oversized
events are still skipped.

The [lifecycle registry](../yinz-plugin-protocol/src/postcard.rs) and
individual message registry produce the dispatcher and inventory.
An individual identity expands only the selected branch at each
message tag and the complete layouts of nested fields and adapters.
The host caches its inventory across launches. A runner discards the
inventory after negotiation and keeps the selected IDs and revisions. For
inspection, `REGISTRY`, `MESSAGES` and `Negotiated::entries()` expose the full
layout on each `Entry`. Accessing a registry keeps its expanded layouts in
memory for the rest of the process.

The identity hashes the following UTF-8 string without a newline. Substitute
decimal numbers, the exact registry name and layout, with no added spaces.
`@Data` and `@Tree` refer back to their enclosing recursive declarations.

```text
postcard/1;dir={direction};id={id};name={name};revision={revision};len=var-u32;tag=var-u32;items=65536;depth=32;allocation=8388608;{layout}
```

- Allocate a new positive ID for a new directional message. ID zero is
  reserved. Never repurpose an ID or change its direction.
- Freeze the existing declarations, including nested types, adapters and
  option rules. Introduce new types and append a revision with a distinct
  packet variant under the same ID. Keep unrelated identities unchanged.
  Version incompatible envelope changes separately.
- Add a reader and writer sample and independently checked frame per new
  revision in registry order. Include every revision in the table and both
  transcript inventories, selecting only the highest revision per ID. The
  golden test negotiates each revision separately. Review the diff against
  the published identities. Never replace old golden bytes to make
  a changed layout pass. Run `cargo x test -p yinz-plugin-protocol -E 'test(postcard)'`.
- Withdraw retired revisions from the advertised inventory. Keep the codec,
  identity, historical transcript and golden test only for revisions that
  a released Yinz pair could select. Preserve any nested layouts still used
  by active messages. When withdrawing the last revision, reserve the ID
  permanently in `RETIRED_IDS`. Older peers may still advertise it.
  Omit it if optional and decline if required.

## Support window

The tested release window covers this tree and v0.1.7-alpha.5 in both
directions. That release uses JSON v1. Independent binary peers also
exercise PaneUpdate revisions 1 and 2. The registries above list every
currently supported binary revision, including older layouts that a
current pair would skip. A peer can implement a subset if it accepts
JSON fallback and supplies the required paths for its role.

For a release, check the last shipped host against the candidate SDK
and the candidate host against the last shipped SDK. Keep a common
path through the rollback window. Before withdrawing a revision, check
whether either direction still relies on it, publish the affected IDs
and replacement revisions, and verify the downgrade or JSON decline
with the old peer. Retain the historical fixtures and reserve withdrawn
IDs as described above. The [release checklist](PLUGIN_TESTING.md#codec-release-checks)
covers the checks to repeat when moving the release boundary.

## Compatibility checks

Run these from the repository root on Linux or macOS with Python 3,
`cargo-nextest` and the normal Yinz build tools. The mixed-release test
also needs `tar`, the local Git object for v0.1.7-alpha.5
(`60ff69562aa31d208857303644931d58a29f8932`) and its locked Cargo
dependencies in the local cache. It builds that release offline in a
disposable source archive under `target/`. Allow time for a cold build.

```sh
cargo x plugin-schema --check
cargo x test -- -p yinz-plugin-protocol -E 'test(postcard_inventory) + test(plugin_schema_is_current) + test(postcard_sdk_accepts_published_message_offer)' --no-tests fail
cargo x test -- -p yinz-plugin-host -p yinz-plugin-protocol -p yinz --no-capture -E 'test(postcard_mixed_release)' --no-tests fail
cargo x test -- -p yinz-plugin-host -p yinz-plugin-protocol --no-capture -E 'test(postcard_binary_peers)' --no-tests fail
```

The inventory compares live variants with the lifecycle fixtures, event
projections, action tags and command families. It exercises each command
with a matching success, a denial and a wrong result model. The historical
digest covers the release-independent wire samples in ID and revision
order. Each input pair consists of the 64 ASCII identity characters
followed by the complete length-prefixed frame.

The released host runs its own parent and worker test against the current
SDK. The current host runs the same exchange against the released SDK.
Both must use JSON v1, return `tsur` and retire the worker. A current pair
selects all 1,066 IDs on both pipes with both environment settings absent.
The current SDK answers the published message offer with the frozen
selection and completes Initialize using Finished.Unit.
The reload check switches a manifest from a JSON runner to the SDK and
back with outstanding worker replies.

The [Python pane peer](../yinz-plugin-protocol/src/unit/v1_conformance/pane_peer.py)
has its own pinned identities and byte layouts. Each process plays host
or runner. Four individual exchanges select PaneUpdate revision 1 or 2,
exchange three panes and a native GetYinzVersion callback, then deliver
Timer revision 1 on the same Update stream.
A JSON fallback fails the check.
