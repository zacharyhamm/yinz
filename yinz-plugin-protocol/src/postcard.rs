//! Optional Postcard transport after a v1 Ready. No process or session state
//! lives here. Validate grants, capabilities and operation semantics separately.
mod callback;
mod callback_shape;
pub use callback::*;
mod lifecycle;
pub use lifecycle::*;
mod messages;
mod negotiation;
mod wire;

use crate::frame::{FrameCodec, HEADER_LEN};
use crate::v1::CODEC;
use anyhow::{ensure, Context, Result};
pub use messages::{Individual, MESSAGES};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use wire::{Budget, Cases, Reader, Wire};

pub use negotiation::*;
pub use wire::*;

pub const ENVELOPE: u8 = 1;
const ENVELOPE_LEN: usize = 6;
const BODY: usize = HEADER_LEN + ENVELOPE_LEN;

/// Never assign a reserved number, even in the opposite direction.
pub const RETIRED_IDS: &[u16] = &[
    0,
    // Simulate a withdrawn message in unit tests without consuming a wire ID.
    #[cfg(test)]
    u16::MAX,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    HostToRunner = 1,
    RunnerToHost = 2,
}

/// Expanded registry entry for inspection, including the full transitive layout.
#[non_exhaustive]
pub struct Entry {
    pub id: u16,
    pub name: &'static str,
    pub direction: Direction,
    pub required: bool,
    pub revision: u16,
    pub layout: String,
    pub identity: String,
}

// A runner needs the identities during negotiation and the routes during dispatch.
// Keep the multi-megabyte layout strings out of both tables. In particular, the
// individual message offer never needs to expand the old family revisions.
struct Definition {
    id: u16,
    name: &'static str,
    direction: Direction,
    required: bool,
    revision: u16,
    layout: fn(&Self, &mut String),
    decode: for<'a> fn(&Self, &mut Reader<'a>) -> Result<Packet<'a>>,
    route: Option<messages::Route>,
}

impl Definition {
    fn identity(&self, layout: &mut String) -> String {
        layout.clear();
        (self.layout)(self, layout);
        identity(self.id, self.name, self.direction, self.revision, layout)
    }

    fn expand(&self) -> Entry {
        let mut layout = String::new();
        Entry {
            id: self.id,
            name: self.name,
            direction: self.direction,
            required: self.required,
            revision: self.revision,
            identity: self.identity(&mut layout),
            layout,
        }
    }
}

fn identity(id: u16, name: &str, direction: Direction, revision: u16, layout: &str) -> String {
    let prefix = format!(
        "postcard/1;dir={};id={id};name={name};revision={revision};len=var-u32;tag=var-u32;items={MAX_ITEMS};depth={MAX_DEPTH};allocation={MAX_ALLOCATION};",
        direction as u8
    );
    let mut digest = Sha256::new();
    digest.update(prefix);
    digest.update(layout);
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(hex, "{byte:02x}").expect("format into string");
    }
    hex
}

fn check_ids(ids: &[u16]) -> Result<()> {
    let mut used = std::collections::BTreeSet::from_iter(RETIRED_IDS.iter().copied());
    for &id in ids {
        ensure!(used.insert(id), "reused Postcard message ID {id}");
    }
    Ok(())
}

macro_rules! registry {
    ($($id:literal $dir:ident $required:literal $name:ident {
        $($revision:literal => $variant:ident($ty:ident)),+ $(,)?
    })+) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum Packet<'a> {
            Individual(Box<Individual<'a>>),
            $($($variant($ty<'a>)),+,)+
        }

        static DEFINITIONS: LazyLock<Vec<Definition>> = LazyLock::new(|| {
            let mut entries = Vec::new();
            check_ids(&[$($id),+]).expect("unique Postcard IDs");
            $(
                let mut revisions = std::collections::BTreeSet::new();
                $(
                    assert!($revision != 0 && revisions.insert($revision), "reused revision");
                    entries.push(Definition {
                        id: $id, name: stringify!($name), direction: Direction::$dir, required: $required,
                        revision: $revision,
                        layout: |_, out| $ty::write_layout(out),
                        route: None, decode: |_, r| Ok(Packet::$variant($ty::read(r, 0)?)),
                    });
                )+
            )+
            entries.sort_unstable_by_key(|e| (e.id,e.revision));
            entries
        });

        impl Packet<'_> {
            pub fn key(&self) -> (u16, u16) {
                match self { Self::Individual(m) => m.key, $($(Self::$variant(_) => ($id, $revision)),+,)+ }
            }
            fn encode(&self, entry: &Definition) -> Result<Vec<u8>> {
                match self { Self::Individual(m) => m.encode(entry), $($(Self::$variant(body) => encode_body(entry, body)),+,)+ }
            }
        }
    }
}

pub static REGISTRY: LazyLock<Vec<Entry>> =
    LazyLock::new(|| DEFINITIONS.iter().map(Definition::expand).collect());

registry! {
    1 HostToRunner true Initialize { 1 => Initialize(Initialize) }
    2 RunnerToHost true HostCall { 1 => HostCall(HostCall), 2 => HostCallV2(BoundCall), 3 => HostCallV3(CallV3), 4 => HostCallV4(CallV4), 5 => HostCallV5(CallV5) }
    3 HostToRunner true HostReply { 1 => HostReply(HostReply), 2 => HostReplyV2(BoundReply), 3 => HostReplyV3(ReplyV3), 4 => HostReplyV4(ReplyV4), 5 => HostReplyV5(ReplyV5) }
    4 RunnerToHost true Finished { 1 => Finished(Finished), 2 => FinishedV2(Terminal) }
    5 HostToRunner true Load { 1 => Load(Load), 2 => LoadV2(ConfiguredLoad) }
    6 HostToRunner true Update { 1 => Update(Delivery), 2 => UpdateV2(EventDelivery),
        3 => UpdateV3(DeliveryV3), 4 => UpdateV4(DeliveryV4), 5 => UpdateV5(DeliveryV5), 6 => UpdateV6(DeliveryV6),
        7 => UpdateV7(DeliveryV7) }
    7 HostToRunner true Tick { 1 => Tick(Call) }
    8 HostToRunner true RetireClient { 1 => RetireClient(RetireClient) }
    9 HostToRunner true PermissionResult { 1 => PermissionResult(PermissionResult) }
    10 HostToRunner true Unload { 1 => Unload(Call) }
    11 HostToRunner true UnloadStatus { 1 => UnloadStatus(Call) }
    12 HostToRunner true Cancel { 1 => Cancel(Call) }
    13 HostToRunner false Render { 1 => Render(Render) }
    14 HostToRunner false Pipe { 1 => Pipe(Delivery), 2 => PipeV2(Pipe) }
    15 HostToRunner false Palette { 1 => Palette(Delivery), 2 => PaletteV2(Palette) }
    16 HostToRunner false Web { 1 => Web(Delivery), 2 => WebV2(Web) }
    17 HostToRunner false Describe { 1 => Describe(Delivery), 2 => DescribeV2(Describe) }
    18 HostToRunner false DescribeNames { 1 => DescribeNames(Call) }
    19 HostToRunner false Message { 1 => Message(Message) }
    20 HostToRunner false Event { 1 => Event(Delivery), 2 => EventV2(EventDelivery),
        3 => EventV3(DeliveryV3), 4 => EventV4(DeliveryV4), 5 => EventV5(DeliveryV5), 6 => EventV6(DeliveryV6),
        7 => EventV7(DeliveryV7) }
    21 RunnerToHost false ControlCall { 1 => ControlCall(ControlCall) }
    22 HostToRunner false ControlSuccess { 1 => ControlSuccess(ControlSuccess) }
}

fn encode_body<'a>(entry: &Definition, body: &impl Wire<'a>) -> Result<Vec<u8>> {
    body.check(&mut Budget::for_message(entry.id), 0)
        .context("check Postcard value")?;
    encode_checked(entry, body)
}

fn encode_checked(entry: &Definition, body: &impl serde::Serialize) -> Result<Vec<u8>> {
    let n = ::postcard::experimental::serialized_size(body).context("measure Postcard body")?;
    let size = CODEC
        .checked_size(ENVELOPE_LEN + n)
        .context("size Postcard frame")?;
    let mut frame = Vec::new();
    frame
        .try_reserve_exact(size.frame_len())
        .context("reserve Postcard frame")?;
    frame.extend(size.header());
    frame.extend([ENVELOPE, entry.direction as u8]);
    frame.extend(entry.id.to_be_bytes());
    frame.extend(entry.revision.to_be_bytes());
    frame.resize(size.frame_len(), 0);
    ::postcard::to_slice(body, &mut frame[BODY..]).context("write Postcard body")?;
    Ok(frame)
}

fn payload(codec: FrameCodec, frame: &[u8]) -> Result<&[u8]> {
    let (header, payload) = frame
        .split_first_chunk::<HEADER_LEN>()
        .context("missing frame header")?;
    let size = codec.decode_header(*header).context("check frame size")?;
    ensure!(
        payload.len() == size.payload_len(),
        "incorrect frame length"
    );
    Ok(payload)
}

impl Negotiated {
    fn entry(&self, direction: Direction, key: (u16, u16)) -> Result<&'static Definition> {
        ensure!(self.has(key.0, key.1), "unnegotiated message or revision");
        let entries = if key.0 < 30 {
            &DEFINITIONS
        } else {
            &messages::DEFINITIONS
        };
        let index = entries
            .binary_search_by_key(&key, |e| (e.id, e.revision))
            .ok()
            .context("unknown message")?;
        let entry = &entries[index];
        ensure!(entry.direction == direction, "wrong message direction");
        if direction == Direction::HostToRunner && entry.id < 1000 {
            self.check_terminal(entry.id)?;
        }
        Ok(entry)
    }

    /// Stage a complete frame including the length prefix.
    pub fn encode(&self, direction: Direction, packet: &Packet<'_>) -> Result<Vec<u8>> {
        let entry = self.entry(direction, packet.key())?;
        self.check_paths(packet)?;
        packet.encode(entry).context("encode negotiated packet")
    }

    /// Accept exactly one frame from the expected sender.
    pub fn decode<'a>(&self, direction: Direction, frame: &'a [u8]) -> Result<Packet<'a>> {
        self.decode_payload(direction, payload(CODEC, frame)?)
    }

    fn decode_payload<'a>(&self, direction: Direction, bytes: &'a [u8]) -> Result<Packet<'a>> {
        CODEC
            .checked_size(bytes.len())
            .context("check Postcard payload")?;
        let (header, bytes) = bytes
            .split_first_chunk::<ENVELOPE_LEN>()
            .context("short envelope")?;
        let &[version, sender, a, b, c, d] = header;
        ensure!(version == ENVELOPE, "unsupported Postcard envelope");
        ensure!(sender == direction as u8, "unexpected Postcard sender");
        let entry = self.entry(
            direction,
            (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])),
        )?;
        let mut input = Reader {
            bytes,
            budget: Budget::for_message(entry.id),
        };
        let packet = (entry.decode)(entry, &mut input).context("decode negotiated packet")?;
        ensure!(input.bytes.is_empty(), "trailing Postcard bytes");
        self.check_paths(&packet)?;
        Ok(packet)
    }
}

#[cfg(test)]
#[path = "unit/postcard.rs"]
pub(crate) mod tests;
