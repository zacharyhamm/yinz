//! Frozen payloads. Only the primitives here go through a general deserializer.
//! In particular no untrusted sequence length reaches Serde's Vec visitor.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize, Serializer};
use std::fmt::Write;

use crate::v1::MAX_FRAME;

pub const MAX_ITEMS: usize = 65_536;
pub const MAX_DEPTH: usize = 32;
pub const MAX_JSON: usize = 4 << 20;
pub const MAX_ALLOCATION: usize = 8 << 20;

#[derive(Default)]
pub(super) struct Budget {
    pub(super) command: bool,
    items: usize,
    allocation: usize,
    json: usize,
    bytes: usize,
    event_bytes: usize,
}

impl Budget {
    pub(super) fn for_message(id: u16) -> Self {
        Self {
            command: id == 2 || (1000..2000).contains(&id),
            ..Default::default()
        }
    }

    fn sequence<T>(&mut self, n: usize, depth: usize) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "Postcard nesting limit");
        ensure!(n <= MAX_ITEMS - self.items, "Postcard item limit");
        self.items += n;
        let size = n
            .checked_mul(size_of::<T>())
            .context("sequence size overflow")?;
        ensure!(
            size <= MAX_ALLOCATION - self.allocation,
            "Postcard allocation limit"
        );
        self.allocation += size;
        Ok(())
    }

    fn bytes(&mut self, n: usize) -> Result<()> {
        ensure!(n <= MAX_FRAME - self.bytes, "Postcard byte limit");
        self.bytes += n;
        Ok(())
    }

    pub(super) fn json(&mut self, text: &str, mut depth: usize) -> Result<()> {
        ensure!(text.len() <= MAX_JSON - self.json, "opaque JSON byte limit");
        self.json += text.len();
        // Bound container nesting and elements before syntax validation. IgnoredAny
        // skips numbers without converting them and never builds a JSON tree.
        let mut quoted = false;
        let mut escaped = false;
        for b in text.bytes() {
            if escaped {
                escaped = false;
            } else if quoted && b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = !quoted;
            } else if !quoted {
                match b {
                    b'[' | b'{' => {
                        depth += 1;
                        ensure!(depth <= MAX_DEPTH, "opaque JSON nesting limit");
                    },
                    b']' | b'}' => depth = depth.saturating_sub(1),
                    _ => (),
                }
                if matches!(b, b'[' | b'{' | b',') {
                    ensure!(self.items < MAX_ITEMS, "opaque JSON item limit");
                    self.items += 1;
                }
            }
        }
        serde_json::from_str::<serde::de::IgnoredAny>(text).context("invalid opaque JSON")?;
        Ok(())
    }
}

pub(super) struct Reader<'a> {
    pub bytes: &'a [u8],
    pub budget: Budget,
}

impl<'a> Reader<'a> {
    fn slice(&mut self) -> Result<&'a [u8]> {
        let n = self.take::<u32>()? as usize;
        let (bytes, rest) = self
            .bytes
            .split_at_checked(n)
            .context("truncated Postcard bytes")?;
        self.bytes = rest;
        Ok(bytes)
    }

    fn text(&mut self) -> Result<&'a str> {
        std::str::from_utf8(self.slice()?).context("invalid Postcard UTF-8")
    }

    fn take<T: Deserialize<'a>>(&mut self) -> Result<T> {
        let (value, rest) =
            ::postcard::take_from_bytes(self.bytes).context("read Postcard primitive")?;
        // Only unit, bool and integer varints use this primitive reader.
        // Reject redundant high zero groups accepted by Postcard.
        let n = self.bytes.len() - rest.len();
        ensure!(
            n < 2 || self.bytes[n - 1] != 0,
            "noncanonical Postcard varint"
        );
        self.bytes = rest;
        Ok(value)
    }
}

// The same field list determines Serde serialization, bounded reads, checks
// before serialization and the transitive layout used for the identity.
pub(super) trait Wire<'a>: Serialize + Sized {
    fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self>;
    fn check(&self, budget: &mut Budget, depth: usize) -> Result<()>;
    // Write nested types into the enclosing layout. Building and joining a
    // String per field and variant leaves many small allocations in each runner.
    fn write_layout(out: &mut String);
    fn layout() -> String {
        let mut out = String::new();
        Self::write_layout(&mut out);
        out
    }
}

macro_rules! scalar {
    ($ty:ty, $name:literal) => {
        impl<'a> Wire<'a> for $ty {
            fn read(input: &mut Reader<'a>, _: usize) -> Result<Self> {
                input.take()
            }
            fn check(&self, _: &mut Budget, _: usize) -> Result<()> {
                Ok(())
            }
            fn write_layout(out: &mut String) {
                out.push_str($name);
            }
        }
    };
}
scalar!((), "unit");
scalar!(bool, "bool:0/1");
scalar!(i32, "zigzag-i32");
scalar!(i64, "zigzag-i64");
scalar!(u16, "var-u16");
scalar!(u32, "var-u32");
scalar!(u64, "var-u64");

impl<'a> Wire<'a> for &'a str {
    fn read(input: &mut Reader<'a>, _: usize) -> Result<Self> {
        input.text()
    }
    fn check(&self, b: &mut Budget, _: usize) -> Result<()> {
        b.bytes(self.len())
    }
    fn write_layout(out: &mut String) {
        out.push_str("len+utf8");
    }
}

/// A borrowed binary field, never interpreted as JSON or base64.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bytes<'a>(pub &'a [u8]);

impl Serialize for Bytes<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(self.0)
    }
}

impl<'a> Wire<'a> for Bytes<'a> {
    fn read(input: &mut Reader<'a>, _: usize) -> Result<Self> {
        Ok(Self(input.slice()?))
    }
    fn check(&self, b: &mut Budget, _: usize) -> Result<()> {
        b.bytes(self.0.len())
    }
    fn write_layout(out: &mut String) {
        out.push_str("len+raw-bytes");
    }
}

/// One complete UTF-8 JSON value. The original spelling survives both directions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Json<'a>(pub &'a str);

impl<'a> Wire<'a> for Json<'a> {
    fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self> {
        let text = input.text()?;
        input.budget.json(text, depth)?;
        Ok(Self(text))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        b.json(self.0, depth)
    }
    fn write_layout(out: &mut String) {
        write!(out, "len+opaque-json-utf8(raw,max={MAX_JSON})").expect("write to string");
    }
}

impl<'a, T: Wire<'a>> Wire<'a> for Option<T> {
    fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self> {
        input
            .take::<bool>()?
            .then(|| T::read(input, depth))
            .transpose()
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        if let Some(v) = self {
            v.check(b, depth)?;
        }
        Ok(())
    }
    fn write_layout(out: &mut String) {
        out.push_str("option(0:none,1:");
        T::write_layout(out);
        out.push(')');
    }
}

// Reserve only if the remaining payload can hold even the smallest
// possible encoding of every element, including tags and length prefixes.
trait SequenceItem {
    const MIN_SIZE: usize;
}
impl SequenceItem for &str {
    const MIN_SIZE: usize = 1;
}
impl SequenceItem for Child<'_> {
    const MIN_SIZE: usize = 2; // Data tag plus length or count
}
impl SequenceItem for Field<'_> {
    const MIN_SIZE: usize = 1 + Child::MIN_SIZE; // name length plus value
}

impl<'a, T: Wire<'a> + SequenceItem> Wire<'a> for Vec<T> {
    fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self> {
        let n = input.take::<u32>()? as usize;
        ensure!(
            n <= input.bytes.len() / T::MIN_SIZE,
            "truncated Postcard sequence"
        );
        input.budget.sequence::<T>(n, depth)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(n)
            .context("reserve Postcard sequence")?;
        for _ in 0..n {
            values.push(T::read(input, depth + 1)?);
        }
        Ok(values)
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        b.sequence::<T>(self.len(), depth)?;
        for v in self {
            v.check(b, depth + 1)?;
        }
        Ok(())
    }
    fn write_layout(out: &mut String) {
        out.push_str("len*[");
        T::write_layout(out);
        out.push(']');
    }
}

macro_rules! record_layout {
    ($out:ident, $name:ident { $first:ident : $head:ty $(, $field:ident : $ty:ty)* }) => {{
        $out.push_str(concat!(stringify!($name), "{", stringify!($first), ":"));
        <$head>::write_layout($out);
        $(
            $out.push_str(concat!(",", stringify!($field), ":"));
            <$ty>::write_layout($out);
        )*
        $out.push('}');
    }};
}

macro_rules! record {
    ($name:ident { $($field:ident : $ty:ty),+ $(,)? }) => {
        record!(@impl $name<'a> { $($field: $ty),+ });
    };
    (@impl $name:ident $(<$life:lifetime>)? { $($field:ident : $ty:ty),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Serialize)]
        pub struct $name $(<$life>)? { $(pub $field: $ty),+ }

        impl<'a> Wire<'a> for $name $(<$life>)? {
            fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self> {
                Ok(Self { $($field: <$ty>::read(input, depth)?),+ })
            }
            fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
                $(self.$field.check(b, depth)?;)+
                Ok(())
            }
            fn write_layout(out: &mut String) {
                record_layout!(out, $name { $($field: $ty),+ });
            }
        }
    };
}

mod tags;

type VariantLayout = (u32, fn(&mut String));

fn variant_layout(out: &mut String, name: &str, variants: &mut [VariantLayout]) {
    variants.sort_unstable_by_key(|(tag, _)| *tag);
    out.push_str(name);
    out.push('<');
    for (i, (tag, write_body)) in variants.iter().enumerate() {
        if i != 0 {
            out.push(',');
        }
        write!(out, "{tag}=").expect("write to string");
        write_body(out);
    }
    out.push('>');
}

// Individual messages commit to the selected branch alone. Nested sums
// still include every possible branch, ordered by their fixed tag numbers.
pub(super) trait Cases {
    fn case(&self) -> &'static str;
    fn branch(name: &str, out: &mut String);
    fn enclosing(name: &str, out: &mut String, body: impl FnOnce(&mut String));
}
macro_rules! variants {
    ($name:ident $(<$life:lifetime>)? { $($variant:ident($ty:ty)),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum $name $(<$life>)? { $($variant($ty)),+ }

        impl $(<$life>)? Serialize for $name $(<$life>)? {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                match self { $(Self::$variant(v) =>
                    (tags::$name::$variant as u32, v).serialize(s)),+ }
            }
        }

        impl $(<$life>)? Cases for $name $(<$life>)? {
            fn case(&self) -> &'static str {
                match self { $(Self::$variant(_) => stringify!($variant)),+ }
            }
            fn enclosing(name: &str, out: &mut String, body: impl FnOnce(&mut String)) {
                let tag = match name {
                    $(stringify!($variant) => tags::$name::$variant as u32,)+
                    _ => panic!("unknown {} branch {name}", stringify!($name)),
                };
                write!(out, "{}<{tag}={name}:", stringify!($name)).expect("write to string");
                body(out);
                out.push('>');
            }
            fn branch(name: &str, out: &mut String) {
                let write: fn(&mut String) = match name {
                    $(stringify!($variant) => <$ty>::write_layout,)+
                    _ => panic!("unknown {} branch {name}", stringify!($name)),
                };
                Self::enclosing(name, out, write);
            }
        }

        impl<'a> Wire<'a> for $name $(<$life>)? {
            fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self> {
                match input.take::<u32>()? {
                    $(tag if tag == tags::$name::$variant as u32 =>
                        Ok(Self::$variant(<$ty>::read(input, depth)?)),)+
                    _ => anyhow::bail!("unknown Postcard variant"),
                }
            }
            fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
                match self { $(Self::$variant(v) => v.check(b, depth)),+ }
            }
            fn write_layout(out: &mut String) {
                variant_layout(out, stringify!($name), &mut [$(
                    (tags::$name::$variant as u32, |out| {
                        out.push_str(concat!(stringify!($variant), ":"));
                        <$ty>::write_layout(out);
                    }),
                )+]);
            }
        }
    };
}

// A named back-reference keeps recursive layout descriptions finite.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Child<'a>(pub Data<'a>);
impl<'a> Wire<'a> for Child<'a> {
    fn read(input: &mut Reader<'a>, depth: usize) -> Result<Self> {
        Ok(Self(Data::read(input, depth)?))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        self.0.check(b, depth)
    }
    fn write_layout(out: &mut String) {
        out.push_str("@Data");
    }
}
record!(Field { name: &'a str, value: Child<'a> });
variants!(Data<'a> {
    Json(Json<'a>),
    Bytes(Bytes<'a>),
    Array(Vec<Child<'a>>),
    Object(Vec<Field<'a>>),
});

variants!(Role<'a> { Parent(()), Worker(&'a str) });
record!(Initialize {
    exchange_id: u64, plugin_id: u32, location: Json<'a>, generation: u64,
    role: Role<'a>, entry: Option<&'a str>, root: &'a str,
    binary: &'a str, session: Option<&'a str>, incarnation: Option<&'a str>, runner: Json<'a>,
});
record!(Actor { id: u32, generation: Option<&'a str> });
record!(Call {
    exchange_id: u64, generation: u64, actor: Option<Actor<'a>>, restore: bool, continued: bool,
});
record!(Load { call: Call<'a>, configuration: Json<'a>, initial_render: bool });
record!(Delivery { call: Call<'a>, payload: Data<'a> });
record!(RetireClient { call: Call<'a>, client: Actor<'a> });
variants!(Permission<'a> { Granted(()), Denied(()), Error(&'a str) });
record!(PermissionResult { call: Call<'a>, id: &'a str, outcome: Permission<'a> });
record!(Render { call: Call<'a>, rows: u32, columns: u32 });
record!(Message { call: Call<'a>, name: &'a str, payload: &'a str });

record!(HostCall {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    command: Data<'a>,
});
variants!(Reply<'a> { Ok(Data<'a>), Err(&'a str) });
record!(HostReply { exchange_id: u64, next_id: u64, reply: Reply<'a> });

// Stable wire tags, independent of the order of the Rust reply model enum.
// Legacy delegates to the command-specific v1 codec for other families.
variants!(Model {
    Legacy(()), Unit(()), String(()), NullableString(()), StringMap(()),
    NullableSigned(()), Plugins(()), PluginIds(()), PluginInfo(()), PluginCheck(()),
    CellPixelSize(()), Notifications(()),
});
record!(BoundCall {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    model: Model, command: Json<'a>,
});
record!(Success { model: Model, value: Json<'a> });
variants!(Answer<'a> { Ok(Success<'a>), Err(&'a str) });
record!(BoundReply { exchange_id: u64, next_id: u64, reply: Answer<'a> });

variants!(Completion<'a> {
    Unit(()), Frame(&'a str), Unchanged(()), Status(bool), Pane(Json<'a>), Names(Json<'a>), Error(&'a str),
});
record!(WorkerInit { bind: bool, output: &'a str, diagnostics: &'a str });
variants!(ErrorDetail<'a> { Entry(()), EvalLimit(()), Setup(Vec<&'a str>), InitErrorLimit(Origin) });
variants!(Origin { Setup(()), Eval(()), Bind(()) });
record!(Edit { written: u64, keep: u64, replace: Option<&'a str> });
record!(Finished {
    exchange_id: u64, value: Completion<'a>, render_requested: bool, loaded: bool,
    output: &'a str, diagnostics: &'a str, busy: Option<bool>, worker_init: Option<WorkerInit<'a>>,
    error_detail: Option<ErrorDetail<'a>>, edit: Option<Edit<'a>>,
});

// Revision 2. String maps have unique keys. Event bodies and guest projections
// stay separate from lifecycle metadata so they can evolve independently.
record!(Pair { key: &'a str, value: &'a str });
impl SequenceItem for Pair<'_> {
    const MIN_SIZE: usize = 2;
}
record!(ConfiguredLoad { call: Call<'a>, configuration: Vec<Pair<'a>>, initial_render: bool });
record!(Describe { call: Call<'a>, configuration: Vec<Pair<'a>> });
variants!(EventBody<'a> { Unit(&'a str), Tagged(Tagged<'a>), Opaque(Json<'a>) });
record!(Tagged { name: &'a str, body: Data<'a> });
record!(EventDelivery { call: Call<'a>, event: EventBody<'a> });
variants!(Source<'a> { Cli(&'a str), Plugin(u32), Keybind(()) });
variants!(Pane { Terminal(u32), Plugin(u32) });
record!(Pipe {
    call: Call<'a>, source: Source<'a>, name: &'a str, payload: Option<&'a str>,
    args: Vec<Pair<'a>>, private: bool, pane: Option<Pane>, reply: Option<&'a str>,
});
record!(Palette { call: Call<'a>, message: Json<'a> });
record!(Web { call: Call<'a>, request: Json<'a> });

variants!(Outcome<'a> {
    Unit(()), Frame(&'a str), Unchanged(()), Status(bool), Pane(bool), Names(Vec<&'a str>), Error(&'a str),
});
record!(Terminal {
    exchange_id: u64, value: Outcome<'a>, render_requested: bool, loaded: bool,
    output: &'a str, diagnostics: &'a str, busy: Option<bool>, worker_init: Option<WorkerInit<'a>>,
    error_detail: Option<ErrorDetail<'a>>, edit: Option<Edit<'a>>,
});

#[macro_use]
mod events;
pub(super) use events::Project;
pub use events::*;
pub mod controls;
pub(super) use controls::{control_json, validate_target};
pub use controls::{Control, ControlCall, ControlModel, ControlSuccess, ControlValue};

use controls::{Direct, DirectValue};
variants!(RequestBody<'a> {
    Direct(Box<Direct<'a>>), Configuration(Box<ConfigCommand<'a>>),
    Control(Box<Control<'a>>), Service(Box<ServiceCommand<'a>>)
});
variants!(SuccessBody<'a> {
    Direct(Box<DirectValue<'a>>), Configuration(Box<ConfigSuccess<'a>>),
    Control(Box<ControlValue<'a>>), Service(Box<ServiceSuccess<'a>>)
});
record!(RequestHeader {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    success: (u16, u16), error: (u16, u16), completions: Vec<(u16,u16)>
});
record!(@impl ReplyHeader { exchange_id: u64, next_id: u64, command: u16 });
