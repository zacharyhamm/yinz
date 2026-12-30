//! Plugin protocol 1. Each message is a single length-prefixed UTF-8 JSON value.
//! Use [Session] to validate the grant and operation before applying any effects.
//! JSON payloads are bare values for the event, command and reply codecs.
pub use crate::frame::FrameCodec;
use serde::{de, Deserialize, Deserializer, Serialize};
pub use serde_json::{json, Value as Json};
use std::{fmt, path::PathBuf};
pub use yinz_types::{data::PermissionStatus, input::layout::RunPluginLocation};
pub(crate) mod literal;
mod ports;
mod session;
pub use ports::*;
pub use session::*;

/// The sole supported protocol version.
pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 96 * 1024 * 1024;
pub const CODEC: FrameCodec = FrameCodec::new(MAX_FRAME);
pub const CAPABILITIES: [&str; 5] = ["render", "pipe", "palette", "web", "workers"];

/// Private builtin runner payload and permission cancellation marker.
#[doc(hidden)]
pub const BUILTIN_PERMISSION_CANCELLATION: &str = "yinz-builtin-sdk:cancel-permission";

// Serde derives otherwise accept positional arrays for structs.
pub(crate) fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    struct Map<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Map<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a named object")
        }
        fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Map(std::marker::PhantomData))
}
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
fn record<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    object(d).map(Some)
}
fn actor<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Actor>, D::Error> {
    Ok(Option::<Named<Actor>>::deserialize(d)?.map(|a| a.0))
}
fn scope<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Actor>>, D::Error> {
    actor(d).map(Some)
}

/// Byte ceilings and absolute call budget in milliseconds.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_frame: usize,
    pub stderr_bound: usize,
    pub call_deadline: u64,
}

/// Software identity, distinct from protocol version.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub name: String,
    pub version: String,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(any(test, feature = "schema"), schemars(extend("minItems" = 1)))]
    pub extensions: Vec<String>,
}

/// First host grant. The host offers no extensions.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub exchange_id: u64,
    pub versions: Vec<u32>,
    #[serde(deserialize_with = "object")]
    pub limits: Limits,
    #[serde(deserialize_with = "object")]
    pub host: Host,
}

/// No guest code has run at this point.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    pub exchange_id: u64,
    pub version: u32,
    #[serde(deserialize_with = "object")]
    pub runner: Identity,
    pub capabilities: Vec<String>,
}

/// Configured location, independent of any resolved repository revision.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub id: u32,
    pub location: RunPluginLocation,
    pub generation: u64,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerMetadata {
    pub binary: String,
    #[serde(deserialize_with = "nullable")]
    pub session: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub incarnation: Option<String>,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub name: String,
}

/// One per process. The runner payload is opaque to the protocol.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Initialize {
    pub exchange_id: u64,
    #[serde(deserialize_with = "object")]
    pub plugin: Plugin,
    pub role: Role,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(any(test, feature = "schema"), schemars(required))]
    pub entry: Option<PathBuf>,
    pub root: PathBuf,
    #[serde(deserialize_with = "object")]
    pub server: ServerMetadata,
    #[serde(deserialize_with = "literal::read")]
    pub runner: Json,
}

/// Session client with its optional canonical attachment UUID.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    pub id: u32,
    #[serde(deserialize_with = "nullable")]
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(schema_with = "crate::schema::generation")
    )]
    pub generation: Option<String>,
}

/// One logical delivery. Generation targets the initialized instance.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub exchange_id: u64,
    pub generation: u64,
    #[serde(deserialize_with = "actor")]
    pub actor: Option<Actor>,
    #[serde(default, skip_serializing_if = "Entry::is_enter")]
    #[cfg_attr(any(test, feature = "schema"), schemars(extend("const" = "restore")))]
    pub entry: Entry,
    #[serde(default, skip_serializing_if = "Group::is_start")]
    #[cfg_attr(any(test, feature = "schema"), schemars(extend("const" = "continue")))]
    pub group: Group,
    pub operation: Operation,
}

/// Missing actor means bare scope, null means detached.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(any(test, feature = "schema"), schemars(rename = "HostCall"))]
pub struct HostCall<T = Json> {
    pub exchange_id: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "scope"
    )]
    pub actor: Option<Option<Actor>>,
    #[serde(deserialize_with = "nullable")]
    pub permission_id: Option<String>,
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(with = "yinz_types::data::PluginCommand")
    )]
    pub command: T,
}

/// Echo the consumed grant and issue its exact successor.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(any(test, feature = "schema"), schemars(rename = "HostReply"))]
pub struct HostReply<T = Json> {
    pub exchange_id: u64,
    pub next_id: u64,
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(with = "Result<crate::schema::replies::GrantedSuccess, String>")
    )]
    pub reply: Result<T, String>,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Load {
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(with = "std::collections::BTreeMap<String, String>")
    )]
    #[serde(deserialize_with = "literal::read")]
    pub configuration: Json,
    pub initial_render: bool,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(with = "std::collections::BTreeMap<String, String>")
    )]
    #[serde(deserialize_with = "literal::read")]
    pub configuration: Json,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(any(test, feature = "schema"), schemars(rename = "EventDelivery"))]
pub struct Event {
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(with = "yinz_types::data::Event")
    )]
    #[serde(deserialize_with = "literal::read")]
    pub event: Json,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    #[serde(deserialize_with = "literal::read")]
    pub message: Json,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    #[serde(deserialize_with = "literal::read")]
    pub request: Json,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Render {
    pub rows: usize,
    pub columns: usize,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retire {
    #[serde(deserialize_with = "object")]
    pub client: Actor,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permission {
    pub id: String,
    pub outcome: Result<PermissionStatus, String>,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub name: String,
    pub payload: String,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub finished: bool,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub written: usize,
    pub keep: usize,
    pub suffix: Suffix,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub output: Port,
    pub diagnostics: Port,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerInit {
    pub phase: Phase,
    #[serde(deserialize_with = "object")]
    pub eval: Capture,
}

/// Terminal response. Display, diagnostics and rendered content have separate owners.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finished {
    pub exchange_id: u64,
    pub value: Result<Value, String>,
    pub render_requested: bool,
    pub loaded: bool,
    pub output: Port,
    pub diagnostics: Port,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(any(test, feature = "schema"), schemars(required))]
    pub busy: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "record"
    )]
    #[cfg_attr(any(test, feature = "schema"), schemars(required))]
    pub worker_init: Option<WorkerInit>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(any(test, feature = "schema"), schemars(required))]
    pub error_detail: Option<ErrorDetail>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "record"
    )]
    #[cfg_attr(any(test, feature = "schema"), schemars(required))]
    pub edit: Option<Edit>,
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum HostMessage {
    Hello(#[serde(deserialize_with = "object")] Hello),
    Initialize(#[serde(deserialize_with = "object")] Initialize),
    Call(#[serde(deserialize_with = "object")] Call),
    HostReply(#[serde(deserialize_with = "literal::reply")] HostReply),
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RunnerMessage {
    Ready(#[serde(deserialize_with = "object")] Ready),
    HostCall(#[serde(deserialize_with = "literal::call")] HostCall),
    Finished(#[serde(deserialize_with = "object")] Finished),
}

#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Parent,
    Worker(Worker),
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    #[default]
    Enter,
    Restore,
}
impl Entry {
    fn is_enter(&self) -> bool {
        *self == Self::Enter
    }
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    #[default]
    Start,
    Continue,
}
impl Group {
    fn is_start(&self) -> bool {
        *self == Self::Start
    }
}

/// Parent lifecycle, optional deliveries, pure discovery and named worker deliveries.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Operation {
    Load(Load),
    Update(Event),
    Tick,
    RetireClient(Retire),
    PermissionResult(Permission),
    Unload,
    UnloadStatus,
    Cancel,
    Render(Render),
    Pipe(Delivery),
    Palette(Delivery),
    Web(Web),
    Describe(Configuration),
    DescribeNames,
    Message(Message),
    Event(Event),
    // Native forms of the same operations. JSON readers keep the existing
    // representations above, including the timing of guest payload validation.
    #[serde(rename = "Update")]
    #[cfg_attr(any(test, feature = "schema"), schemars(skip))]
    ParentUpdate {
        #[serde(serialize_with = "guest_event")]
        event: Box<yinz_types::data::Event>,
    },
    #[serde(rename = "Event")]
    #[cfg_attr(any(test, feature = "schema"), schemars(skip))]
    WorkerEvent {
        #[serde(serialize_with = "guest_event")]
        event: Box<yinz_types::data::Event>,
    },
    #[serde(rename = "Load")]
    #[cfg_attr(any(test, feature = "schema"), schemars(skip))]
    ConfiguredLoad {
        configuration: std::collections::BTreeMap<String, String>,
        initial_render: bool,
    },
    #[serde(rename = "Describe")]
    #[cfg_attr(any(test, feature = "schema"), schemars(skip))]
    DescribeMap {
        configuration: std::collections::BTreeMap<String, String>,
    },
    #[serde(rename = "Pipe")]
    #[cfg_attr(any(test, feature = "schema"), schemars(skip))]
    PipeMessage {
        message: yinz_types::data::PipeMessage,
    },
}
fn guest_event<S: serde::Serializer>(
    event: &yinz_types::data::Event,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    crate::encode_event(event)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

/// A frame can be empty. Unchanged keeps the prior recipient asset.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Value {
    Unit,
    Frame(String),
    Unchanged,
    Status(Status),
    Pane(Json),
    Names(Json),
    #[serde(rename = "Names")]
    #[cfg_attr(any(test, feature = "schema"), schemars(skip))]
    WorkerNames(Vec<String>),
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ErrorDetail {
    Entry,
    EvalLimit,
    Setup(Vec<String>),
    InitErrorLimit(Origin),
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Setup,
    Eval,
    Bind,
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Eval,
    Bind,
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Suffix {
    Replace(String),
    Unchanged,
}

impl Eq for Actor {}
impl Actor {
    /// Bare SDK client identity. An unattached client uses its numeric ID.
    pub fn into_sdk(self) -> Json {
        match self.generation {
            Some(generation) => json!({"id":self.id,"generation":generation}),
            None => Json::from(self.id),
        }
    }
}

// The derived enum reader also accepts {"Tick": null} and positional records.
// Dispatch directly on the JSON shape without materializing opaque arguments
// or losing duplicate keys to an intermediate serde_json::Value.
#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Named<T>(#[serde(deserialize_with = "object")] T);

macro_rules! tagged {
    (@raw Pane, $map:ident) => { $map.next_value::<literal::Literal>()?.0 };
    (@raw Names, $map:ident) => { $map.next_value::<literal::Literal>()?.0 };
    (@raw $variant:ident, $map:ident) => { $map.next_value()? };
    (@field $field:ident = $wire:literal) => {$wire};
    (@field $field:ident) => {stringify!($field)};
    ($ty:ident, [$($unit:ident = $name:literal),*], [$($field:ident $(= $wire:literal)?),*], [$($raw:ident),*]) => {
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D:Deserializer<'de>>(d:D)->Result<Self,D::Error>{
                struct Tag;
                impl<'de> de::Visitor<'de> for Tag {
                    type Value=$ty;
                    fn expecting(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{
                        f.write_str(concat!("a protocol 1 ",stringify!($ty)))
                    }
                    fn visit_str<E:de::Error>(self,s:&str)->Result<$ty,E>{
                        match s{
                            $($name=>Ok($ty::$unit),)*
                            _=>Err(E::custom(concat!("unknown ",stringify!($ty)," tag"))),
                        }
                    }
                    fn visit_map<A:de::MapAccess<'de>>(self,mut map:A)->Result<$ty,A::Error>{
                        use de::Error;
                        let key=map.next_key::<String>()?.ok_or_else(||A::Error::custom("missing variant"))?;
                        match key.as_str(){
                            $(tagged!(@field $field $(= $wire)?)=>{
                                let value=$ty::$field(map.next_value::<Named<_>>()?.0);
                                end_variant(map,value)
                            },)*
                            $(stringify!($raw)=>{
                                let value=$ty::$raw(tagged!(@raw $raw, map));
                                end_variant(map,value)
                            },)*
                            _=>Err(A::Error::custom(concat!("unexpected ",stringify!($ty)," variant"))),
                        }
                    }
                }
                d.deserialize_any(Tag)
            }
        }
    }
}
fn end_variant<'de, A: de::MapAccess<'de>, T>(mut map: A, value: T) -> Result<T, A::Error> {
    if map.next_key::<de::IgnoredAny>()?.is_some() {
        return Err(de::Error::custom("multiple protocol variants"));
    }
    Ok(value)
}
tagged!(Role, [Parent = "parent"], [Worker = "worker"], []);
tagged!(Entry, [Enter = "enter", Restore = "restore"], [], []);
tagged!(Group, [Start = "start", Continue = "continue"], [], []);
tagged!(
    Origin,
    [Setup = "setup", Eval = "eval", Bind = "bind"],
    [],
    []
);
tagged!(Phase, [Eval = "eval", Bind = "bind"], [], []);
tagged!(
    Operation,
    [
        Tick = "Tick",
        Unload = "Unload",
        UnloadStatus = "UnloadStatus",
        Cancel = "Cancel",
        DescribeNames = "DescribeNames"
    ],
    [
        Load,
        Update,
        RetireClient,
        PermissionResult,
        Render,
        Pipe,
        Palette,
        Web,
        Describe,
        Message,
        Event
    ],
    []
);
tagged!(
    Value,
    [Unit = "Unit", Unchanged = "Unchanged"],
    [Status],
    [Frame, Pane, Names]
);
tagged!(
    ErrorDetail,
    [Entry = "Entry", EvalLimit = "EvalLimit"],
    [],
    [Setup, InitErrorLimit]
);
tagged!(Suffix, [Unchanged = "Unchanged"], [], [Replace]);
