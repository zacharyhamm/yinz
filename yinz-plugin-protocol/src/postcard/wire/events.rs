//! Guest projections shared by typed events and controls. A field's
//! wire type determines both directions. Domain Serde derives never determine
//! a positional layout, including for fields omitted from guest views.
use super::*;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    time::Duration,
};
use yinz_types::{
    agent::{self, provider},
    compact_bytes::MAX_BYTES,
    data::{self as d, Event},
    internal_ids as ids, keys, multipane, notifications as notify, pane_tabs as tabs,
    position as pos, program_status as status, units,
};

pub(in crate::postcard) trait Project<'a, T>: Sized {
    fn project(value: &'a T) -> Result<Self>;
    fn guest(self) -> Result<T>;
}

macro_rules! scalar_projection {
    ($($ty:ty),+) => {$(
        impl Project<'_, $ty> for $ty {
            fn project(v: &$ty) -> Result<Self> { Ok(*v) }
            fn guest(self) -> Result<$ty> { Ok(self) }
        }
    )+};
}
scalar_projection!(bool, u16, u32, u64, i32, i64);

macro_rules! identity {
    ($scalar:ty, $($ty:ty),+) => {$(
        impl Project<'_, $ty> for $scalar {
            fn project(v: &$ty) -> Result<Self> { Ok(v.get() as $scalar) }
            fn guest(self) -> Result<$ty> {
                Ok(<$ty>::new(self.try_into().context("event identity out of range")?))
            }
        }
    )+};
}
identity!(
    u32,
    ids::ProcessId,
    ids::ClientId,
    ids::TerminalId,
    ids::PluginId
);
identity!(
    u64,
    ids::NotificationId,
    ids::ContextMenuRequestId,
    ids::ContextMenuItemId,
    units::UnixMillis,
    units::UnixSeconds,
    units::ElapsedMillis,
    ids::TabPosition,
    ids::TabId,
    pos::Column,
    pos::Row,
    pos::ColumnCount,
    pos::RowCount
);
identity!(i64, pos::Line);

macro_rules! integer {
    ($wire:ty, $ty:ty) => {
        impl Project<'_, $ty> for $wire {
            fn project(v: &$ty) -> Result<Self> {
                Ok(*v as $wire)
            }
            fn guest(self) -> Result<$ty> {
                self.try_into().context("event integer out of range")
            }
        }
    };
}
integer!(u64, usize);
integer!(i64, isize);
integer!(u32, u8);

impl Project<'_, units::FractionalSeconds> for u64 {
    fn project(v: &units::FractionalSeconds) -> Result<Self> {
        ensure!(v.get().is_finite(), "nonfinite timer");
        Ok(v.get().to_bits())
    }
    fn guest(self) -> Result<units::FractionalSeconds> {
        let seconds = f64::from_bits(self);
        ensure!(seconds.is_finite(), "nonfinite timer");
        Ok(units::FractionalSeconds::new(seconds))
    }
}
// Both the live session creation time and the saved session age use this pair.
pub(in crate::postcard) const DURATION_ADAPTER: &str =
    "duration:(seconds,subsec-nanoseconds<1000000000)";

impl Project<'_, Duration> for (u64, u32) {
    fn project(v: &Duration) -> Result<Self> {
        Ok((v.as_secs(), v.subsec_nanos()))
    }
    fn guest(self) -> Result<Duration> {
        ensure!(self.1 < 1_000_000_000, "invalid duration");
        Ok(Duration::new(self.0, self.1))
    }
}
impl<'a> Project<'a, String> for &'a str {
    fn project(v: &'a String) -> Result<Self> {
        Ok(v)
    }
    fn guest(self) -> Result<String> {
        Ok(self.into())
    }
}
impl<'a> Project<'a, ids::SessionName> for &'a str {
    fn project(v: &'a ids::SessionName) -> Result<Self> {
        Ok(v.as_str())
    }
    fn guest(self) -> Result<ids::SessionName> {
        Ok(self.into())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GuestPath<'a>(Cow<'a, str>);
impl<'a> Wire<'a> for GuestPath<'a> {
    fn read(r: &mut Reader<'a>, _: usize) -> Result<Self> {
        Ok(Self(r.text()?.into()))
    }
    fn check(&self, b: &mut Budget, _: usize) -> Result<()> {
        b.bytes(self.0.len())
    }
    fn write_layout(out: &mut String) {
        out.push_str("len+lossy-utf8-path");
    }
}
impl<'a> Project<'a, PathBuf> for GuestPath<'a> {
    fn project(v: &'a PathBuf) -> Result<Self> {
        Ok(Self(v.to_string_lossy()))
    }
    fn guest(self) -> Result<PathBuf> {
        Ok(self.0.into_owned().into())
    }
}

/// Only these fields count against the per-event binary allowance. Check
/// borrowed slices before copying either half of a command result.
#[derive(Debug, Clone, PartialEq)]
pub struct EventBytes<'a>(pub &'a [u8]);
impl Serialize for EventBytes<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(self.0)
    }
}
impl<'a> Wire<'a> for EventBytes<'a> {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        let value = Self(r.slice()?);
        value.check(&mut r.budget, depth)?;
        Ok(value)
    }
    fn check(&self, b: &mut Budget, _: usize) -> Result<()> {
        let n = self.0.len();
        ensure!(
            n <= MAX_BYTES - b.event_bytes,
            "event binary limit exceeded"
        );
        b.event_bytes += n;
        b.bytes(n)
    }
    fn write_layout(out: &mut String) {
        write!(out, "len+raw-bytes(event-total={MAX_BYTES})").expect("write to string");
    }
}
impl<'a> Project<'a, Vec<u8>> for EventBytes<'a> {
    fn project(v: &'a Vec<u8>) -> Result<Self> {
        Ok(Self(v))
    }
    fn guest(self) -> Result<Vec<u8>> {
        Ok(self.0.to_vec())
    }
}

impl<'a, T, W: Project<'a, T>> Project<'a, Option<T>> for Option<W> {
    fn project(v: &'a Option<T>) -> Result<Self> {
        v.as_ref().map(W::project).transpose()
    }
    fn guest(self) -> Result<Option<T>> {
        self.map(W::guest).transpose()
    }
}
impl<'a, T, W: Project<'a, T>> Project<'a, Box<T>> for Box<W> {
    fn project(v: &'a Box<T>) -> Result<Self> {
        Ok(Box::new(W::project(v)?))
    }
    fn guest(self) -> Result<Box<T>> {
        Ok(Box::new((*self).guest()?))
    }
}
impl<'a, T: Wire<'a>> Wire<'a> for Box<T> {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        Ok(Box::new(T::read(r, depth)?))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        (**self).check(b, depth)
    }
    fn write_layout(out: &mut String) {
        T::write_layout(out);
    }
}
impl<'a, A: Wire<'a>, B: Wire<'a>> Wire<'a> for (A, B) {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        Ok((A::read(r, depth)?, B::read(r, depth)?))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        self.0.check(b, depth)?;
        self.1.check(b, depth)
    }
    fn write_layout(out: &mut String) {
        out.push('(');
        A::write_layout(out);
        out.push(',');
        B::write_layout(out);
        out.push(')');
    }
}
impl<'a, A, B, X: Project<'a, A>, Y: Project<'a, B>> Project<'a, (A, B)> for (X, Y) {
    fn project(v: &'a (A, B)) -> Result<Self> {
        Ok((X::project(&v.0)?, Y::project(&v.1)?))
    }
    fn guest(self) -> Result<(A, B)> {
        Ok((self.0.guest()?, self.1.guest()?))
    }
}

fn project_list<W>(items: impl ExactSizeIterator<Item = Result<W>>) -> Result<Vec<W>> {
    Budget::default().sequence::<W>(items.len(), 0)?;
    collect_list(items)
}

// Collecting Result<Vec<_>> loses the lower size hint. For a keymap that can
// reserve four large actions for each single-action binding. Both directions
// know the count and have checked the wire sequence budget before reserving.
fn collect_list<T>(items: impl ExactSizeIterator<Item = Result<T>>) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(items.len())
        .context("reserve projected sequence")?;
    for item in items {
        values.push(item?);
    }
    Ok(values)
}

impl<'a, T, W: Project<'a, T>> Project<'a, Vec<T>> for Vec<W> {
    fn project(v: &'a Vec<T>) -> Result<Self> {
        project_list(v.iter().map(W::project))
    }
    fn guest(self) -> Result<Vec<T>> {
        let items = self.into_iter().map(W::guest);
        if size_of::<T>() > size_of::<W>() {
            collect_list(items)
        } else {
            // The iterator can reuse the wire vector's allocation in place.
            items.collect()
        }
    }
}
impl<'a, T: Ord, W: Project<'a, T>> Project<'a, BTreeSet<T>> for Vec<W> {
    fn project(v: &'a BTreeSet<T>) -> Result<Self> {
        project_list(v.iter().map(W::project))
    }
    fn guest(self) -> Result<BTreeSet<T>> {
        let mut out = BTreeSet::new();
        for v in self {
            ensure!(out.insert(v.guest()?), "duplicate event set item");
        }
        Ok(out)
    }
}
impl<'a, K: Ord, V, A: Project<'a, K>, B: Project<'a, V>> Project<'a, BTreeMap<K, V>>
    for Vec<(A, B)>
{
    fn project(v: &'a BTreeMap<K, V>) -> Result<Self> {
        project_list(v.iter().map(|(k, v)| Ok((A::project(k)?, B::project(v)?))))
    }
    fn guest(self) -> Result<BTreeMap<K, V>> {
        let mut out = BTreeMap::new();
        for (k, v) in self {
            ensure!(
                out.insert(k.guest()?, v.guest()?).is_none(),
                "duplicate event map key"
            );
        }
        Ok(out)
    }
}
impl<'a, K: Ord + std::hash::Hash, V, A: Project<'a, K>, B: Project<'a, V>>
    Project<'a, HashMap<K, V>> for Vec<(A, B)>
{
    fn project(v: &'a HashMap<K, V>) -> Result<Self> {
        let mut items = project_list(v.iter().map(Ok))?;
        items.sort_unstable_by_key(|(k, _)| *k);
        project_list(
            items
                .into_iter()
                .map(|(k, v)| Ok((A::project(k)?, B::project(v)?))),
        )
    }
    fn guest(self) -> Result<HashMap<K, V>> {
        let map: BTreeMap<K, V> = self.guest()?;
        Ok(map.into_iter().collect())
    }
}
impl<A, B> SequenceItem for (A, B) {
    const MIN_SIZE: usize = 2;
}
impl<T> SequenceItem for Vec<T> {
    const MIN_SIZE: usize = 1;
}
impl<T> SequenceItem for Option<T> {
    const MIN_SIZE: usize = 1;
}
impl SequenceItem for u32 {
    const MIN_SIZE: usize = 1;
}
impl SequenceItem for u64 {
    const MIN_SIZE: usize = 1;
}
impl SequenceItem for Pane {
    const MIN_SIZE: usize = 2;
}

impl Project<'_, d::PaneId> for Pane {
    fn project(id: &d::PaneId) -> Result<Self> {
        Ok(match id {
            d::PaneId::Terminal(id) => Self::Terminal(id.get()),
            d::PaneId::Plugin(id) => Self::Plugin(id.get()),
        })
    }
    fn guest(self) -> Result<d::PaneId> {
        Ok(match self {
            Self::Terminal(id) => d::PaneId::Terminal(ids::TerminalId::new(id)),
            Self::Plugin(id) => d::PaneId::Plugin(ids::PluginId::new(id)),
        })
    }
}

pub(super) type Strings<'a> = Vec<(&'a str, &'a str)>;

// Each projection constructs the domain value exhaustively. Private fields
// must be named explicitly and are never part of the serialized record.
macro_rules! view {
    ($name:ident $(<$life:lifetime>)? => $domain:path {
        $($field:ident: $ty:ty),+ $(,)?
    } $(private { $($hidden:ident),+ })?) => {
        record!(@impl $name $(<$life>)? { $($field: $ty),+ });
        impl $(<$life>)? SequenceItem for $name $(<$life>)? {
            const MIN_SIZE: usize = [$(stringify!($field)),+].len();
        }
        impl<'a> Project<'a, $domain> for $name $(<$life>)? {
            fn project(v: &'a $domain) -> Result<Self> {
                Ok(Self { $($field: <$ty>::project(&v.$field)?),+ })
            }
            fn guest(self) -> Result<$domain> {
                use $domain as Domain;
                Ok(Domain { $($field: self.$field.guest()?,)+ $($($hidden: Default::default(),)+)? })
            }
        }
    };
}
macro_rules! choices {
    ($name:ident => $domain:path { $($variant:ident),+ }) => {
        variants!($name { $($variant(())),+ });
        impl Project<'_, $domain> for $name {
            fn project(v: &$domain) -> Result<Self> {
                use $domain as Domain;
                Ok(match v { $(Domain::$variant => Self::$variant(())),+ })
            }
            fn guest(self) -> Result<$domain> {
                use $domain as Domain;
                Ok(match self { $(Self::$variant(()) => Domain::$variant),+ })
            }
        }
    };
}

// Metadata is plugin-defined JSON. Its contents, including marker-shaped
// objects, never participate in the event byte codec.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Metadata<'a>(Cow<'a, str>);
impl<'a> Wire<'a> for Metadata<'a> {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        Ok(Self(Json::read(r, depth)?.0.into()))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        b.json(&self.0, depth)
    }
    fn write_layout(out: &mut String) {
        out.push_str("metadata:");
        Json::write_layout(out);
    }
}
impl Project<'_, serde_json::Value> for Metadata<'_> {
    fn project(value: &serde_json::Value) -> Result<Self> {
        Ok(Self(super::super::lifecycle::opaque(value)?.into()))
    }
    fn guest(self) -> Result<serde_json::Value> {
        crate::v1::literal::parse(&self.0).context("read pane metadata")
    }
}
type Annotations<'a> = Vec<(&'a str, Metadata<'a>)>;

choices!(AgentState => agent::AgentState { Busy, Waiting, Idle, Exited });
choices!(AgentSource => agent::AgentSource { Spawned, Registered, Reported, Detected });
choices!(WaitReason => agent::AgentWaitReason { Question, Permission, Other });
view!(Agent<'a> => agent::AgentInfo {
    kind: &'a str, state: AgentState, source: AgentSource, detail: Option<&'a str>,
    waiting_on: Option<&'a str>, wait_reason: Option<WaitReason>, wait_needs_a_person: bool,
    cwd: Option<&'a str>, session_id: Option<&'a str>, run_id: Option<&'a str>
});
view!(Settings<'a> => agent::AgentSettings { model: Option<&'a str>, effort: Option<&'a str> });
choices!(ProgramState => status::ProgramState { Idle, Working, Done, Blocked, Error });
choices!(Blocked => status::BlockedKind { Permission, Question, Auth });
view!(Program<'a> => status::ProgramStatusRecord {
    id: Option<&'a str>, state: Option<ProgramState>, kind: Option<Blocked>, progress: Option<u32>,
    app: Option<&'a str>, title: Option<&'a str>, msg: Option<&'a str>, updated_ms: u64
});
view!(Programs<'a> => status::ProgramStatusView {
    records: Vec<Program<'a>>, current: Option<Program<'a>>
});

mod panes;
pub use panes::*;

mod reports;
pub use reports::*;

macro_rules! delivery {
    ($delivery:ident, $body:ident, $manifest:ident) => {
        variants!($body<'a> {
            PaneUpdate($manifest<'a>), Report(Box<Report<'a>>), Legacy(Json<'a>)
        });
        record!($delivery { call: Call<'a>, event: $body<'a> });
        impl<'a> $body<'a> {
            pub(in crate::postcard) fn project(event: &'a Event) -> Result<Self> {
                match event {
                    Event::PaneUpdate(m) => Ok(Self::PaneUpdate($manifest::project(m)?)),
                    _ => Ok(Self::Report(Box::new(Report::project(event)?))),
                }
            }
            pub(in crate::postcard) fn guest(self, worker: bool) -> Result<crate::v1::Operation> {
                use crate::v1::{self as v, Operation as Op};
                let event = Box::new(match self {
                    Self::PaneUpdate(m) => Event::PaneUpdate(m.guest()?),
                    Self::Report(r) => r.guest()?,
                    Self::Legacy(json) => {
                        let event = v::literal::parse(json.0).context("read legacy event")?;
                        ensure!(legacy_event(&event), "unexpected legacy event");
                        let delivery = v::Event { event };
                        return Ok(if worker { Op::Event(delivery) } else { Op::Update(delivery) });
                    }
                });
                Ok(if worker { Op::WorkerEvent { event } } else { Op::ParentUpdate { event } })
            }
        }
    };
}
delivery!(DeliveryV3, EventV3, ManifestV1);
delivery!(DeliveryV4, EventV4, ManifestV2);

pub(in crate::postcard) fn legacy_event(value: &serde_json::Value) -> bool {
    let Some(fields) = value.as_object().filter(|m| m.len() == 1) else {
        return false;
    };
    matches!(
        fields.keys().next().map(String::as_str),
        Some(
            "UserAction"
                | "ActionComplete"
                | "ModeUpdate"
                | "InitialKeybinds"
                | "PluginDataChanged"
        )
    )
}

// A recursive edge always passes through a bounded sequence. Its containing
// record supplies the full layout exactly once.
macro_rules! recursive_child {
    ($child:ident, $record:ident, $domain:path) => {
        #[derive(Debug, Clone, PartialEq, Serialize)]
        pub struct $child<'a>($record<'a>);
        impl SequenceItem for $child<'_> {
            const MIN_SIZE: usize = $record::MIN_SIZE;
        }
        impl<'a> Wire<'a> for $child<'a> {
            fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
                Ok(Self($record::read(r, depth)?))
            }
            fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
                self.0.check(b, depth)
            }
            fn write_layout(out: &mut String) {
                out.push_str(concat!("@", stringify!($record)));
            }
        }
        impl<'a> Project<'a, $domain> for $child<'a> {
            fn project(v: &'a $domain) -> Result<Self> {
                Ok(Self($record::project(v)?))
            }
            fn guest(self) -> Result<$domain> {
                self.0.guest()
            }
        }
    };
}

mod actions;
pub use actions::*;

mod configuration;
pub use configuration::*;

mod store;
pub use store::*;
mod providers;
mod services;
pub use providers::*;
pub(in crate::postcard) use services::LOST_ENVIRONMENT;
pub use services::{AnswerV4, CallV4, ReplyV4, RequestV4, ServiceCommand, ServiceSuccess};
