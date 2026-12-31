use super::{messages, payload, Definition, Entry, DEFINITIONS, ENVELOPE, REGISTRY};
use crate::{frame::FrameCodec, v1};
use anyhow::{bail, ensure, Context, Result};
use serde::{de, Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

pub const CAPABILITY: &str = "yinz-postcard/1";
pub const MESSAGE_CAPABILITY: &str = "yinz-postcard-messages/1";
const MESSAGE_CONTROL: usize = 256 << 10;
const MESSAGE_REVISIONS: usize = 1536;
pub const MAX_CONTROL: usize = 64 << 10;
pub const MAX_REVISIONS: usize = 128;
const CONTROL: FrameCodec = FrameCodec::new(MAX_CONTROL);

// One grant for the entire handshake. Initialize still receives grant 2.
const GRANT: u64 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    id: u16,
    revision: u16,
    required: bool,
    identity: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    exchange_id: u64,
    envelope: u8,
    #[serde(deserialize_with = "revisions")]
    revisions: Vec<Revision>,
}

impl Inventory {
    fn local() -> Self {
        Self::from_definitions(DEFINITIONS.iter())
    }

    fn messages() -> Self {
        Self::from_definitions(
            DEFINITIONS
                .iter()
                .filter(|e| !matches!(e.id, 2 | 3 | 4 | 6 | 20 | 21 | 22))
                .chain(messages::DEFINITIONS.iter()),
        )
    }

    fn from_definitions(definitions: impl Iterator<Item = &'static Definition>) -> Self {
        // Each identity commits to its complete layout, but we need only one at a time.
        let mut layout = String::new();
        Self {
            exchange_id: GRANT,
            envelope: ENVELOPE,
            revisions: definitions
                .map(|e| Revision {
                    id: e.id,
                    revision: e.revision,
                    required: e.required,
                    identity: e.identity(&mut layout),
                })
                .collect(),
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.exchange_id == GRANT && self.envelope != 0,
            "invalid Postcard handshake"
        );
        ensure!(
            !self.revisions.is_empty() && self.revisions.len() <= MESSAGE_REVISIONS,
            "invalid revision count"
        );
        let mut seen = BTreeSet::new();
        let mut required = BTreeMap::new();
        for r in &self.revisions {
            // A peer can still advertise a positive ID retired by this build.
            ensure!(r.id != 0 && r.revision != 0, "reserved message or revision");
            ensure!(
                seen.insert((r.id, r.revision)),
                "duplicate Postcard revision"
            );
            ensure!(
                required
                    .insert(r.id, r.required)
                    .is_none_or(|v| v == r.required),
                "inconsistent requirement"
            );
            ensure!(
                r.identity.len() == 64
                    && r.identity
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "invalid Postcard identity"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    #[serde(deserialize_with = "object")]
    runner: Inventory,
    #[serde(deserialize_with = "bounded")]
    selected: Vec<(u16, u16)>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Control {
    #[serde(rename = "PostcardMessages")]
    Messages(#[serde(deserialize_with = "object")] Inventory),
    #[serde(rename = "PostcardOffer")]
    Offer(#[serde(deserialize_with = "object")] Inventory),
    #[serde(rename = "PostcardSelection")]
    Selection(#[serde(deserialize_with = "object")] Selection),
    #[serde(rename = "PostcardDecline")]
    Decline(#[serde(deserialize_with = "object")] Inventory),
}

impl Control {
    fn inventory(&self) -> &Inventory {
        match self {
            Self::Messages(host) | Self::Offer(host) => host,
            Self::Selection(selection) => &selection.runner,
            Self::Decline(runner) => runner,
        }
    }

    fn read(frame: &[u8]) -> Result<Self> {
        // Bound even malformed strings, lists and unknown fields before Serde.
        let bytes = payload(FrameCodec::new(MESSAGE_CONTROL), frame)?;
        serde_json::from_slice(bytes).context("read Postcard negotiation")
    }
    fn frame(&self) -> Result<Vec<u8>> {
        FrameCodec::new(MESSAGE_CONTROL)
            .encode_json(self)
            .context("stage Postcard negotiation")
    }
}

// An inventory can describe revisions and IDs unknown to this build. Require
// both peers' mandatory paths and ignore unmatched optional revisions.
fn select(host: &Inventory, runner: &Inventory) -> Result<Option<Vec<(u16, u16)>>> {
    host.validate().context("invalid host inventory")?;
    runner.validate().context("invalid runner inventory")?;
    if host.envelope != runner.envelope {
        return Ok(None);
    }
    let peer: BTreeMap<_, _> = runner
        .revisions
        .iter()
        .map(|r| ((r.id, r.revision), &r.identity))
        .collect();
    let mut shared = BTreeMap::new();
    for h in &host.revisions {
        if peer.get(&(h.id, h.revision)).copied() == Some(&h.identity) {
            let revision = shared.entry(h.id).or_insert(0);
            *revision = h.revision.max(*revision);
        }
    }
    if host
        .revisions
        .iter()
        .chain(&runner.revisions)
        .any(|r| r.required && !shared.contains_key(&r.id))
    {
        return Ok(None);
    }
    Ok(Some(shared.into_iter().collect()))
}

/// Only constructed from the intersection with the local registry.
#[derive(Debug)]
pub struct Negotiated(Vec<(u16, u16)>);

impl Negotiated {
    /// Restrict Ready before either peer admits work. Tick and PermissionResult
    /// are mandatory, but workers also need both optional delivery paths.
    pub fn restrict_capabilities(&self, session: &mut v1::Session) {
        let selected = |id| self.0.binary_search_by_key(&id, |&(key, _)| key).is_ok();
        session.retain_capabilities(|cap| match cap {
            "render" => selected(13) && (!self.individual() || (selected(31) && selected(32))),
            "pipe" => selected(14),
            "palette" => selected(15),
            "web" => selected(16),
            "describe" => selected(17) && (!self.individual() || selected(34)),
            "describe-names" => selected(18) && (!self.individual() || selected(35)),
            "workers" => {
                selected(19)
                    && (selected(20) || self.0.iter().any(|(id, _)| (300..500).contains(id)))
            },
            _ => true,
        });
    }

    pub(super) fn revision(&self, id: u16) -> Option<u16> {
        self.0
            .binary_search_by_key(&id, |&(key, _)| key)
            .ok()
            .map(|i| self.0[i].1)
    }
    /// Later revisions of the original families keep everything an earlier one could do.
    pub(super) fn at_least(&self, id: u16, revision: u16) -> bool {
        self.revision(id)
            .is_some_and(|selected| selected >= revision)
    }
    pub(super) fn has(&self, id: u16, revision: u16) -> bool {
        self.0.binary_search(&(id, revision)).is_ok()
    }
    pub fn entries(&self) -> impl Iterator<Item = &'static Entry> + '_ {
        REGISTRY
            .iter()
            .chain(
                self.individual()
                    .then(|| super::MESSAGES.iter())
                    .into_iter()
                    .flatten(),
            )
            .filter(|e| self.0.binary_search(&(e.id, e.revision)).is_ok())
    }
}

/// Construct after v1 validates Ready. A missing capability leaves v1 unchanged.
pub struct Handshake {
    messages: bool,
}

impl Handshake {
    pub fn after_ready(ready: &v1::Ready) -> Option<Self> {
        (ready.exchange_id == GRANT
            && ready.version == v1::VERSION
            && ready.capabilities.iter().any(|s| s == CAPABILITY))
        .then(|| Self {
            messages: ready.capabilities.iter().any(|s| s == MESSAGE_CAPABILITY),
        })
    }

    pub fn limit(&self) -> usize {
        if self.messages {
            MESSAGE_CONTROL
        } else {
            MAX_CONTROL
        }
    }

    // Only the host negotiates with many peers. A runner needs the inventory
    // once, then keeps just the selected IDs and revisions for dispatch.
    fn host_offer(&self) -> &'static LazyLock<Control> {
        static FAMILIES: LazyLock<Control> = LazyLock::new(|| Control::Offer(Inventory::local()));
        static MESSAGES: LazyLock<Control> =
            LazyLock::new(|| Control::Messages(Inventory::messages()));
        if self.messages {
            &MESSAGES
        } else {
            &FAMILIES
        }
    }

    fn runner_inventory(&self) -> Inventory {
        // In-process peers can reuse a host's existing identities. Never
        // initialize the process-wide cache just to answer an offer.
        match LazyLock::get(self.host_offer()) {
            Some(offer) => offer.inventory().clone(),
            None if self.messages => Inventory::messages(),
            None => Inventory::local(),
        }
    }

    pub fn offer(&self) -> Result<Vec<u8>> {
        let offer = self.host_offer();
        offer.inventory().validate().context(if self.messages {
            "check individual message inventory"
        } else {
            "check local inventory"
        })?;
        offer.frame()
    }

    /// Runner side. Switch only after writing the entire response.
    pub fn respond(&self, frame: &[u8]) -> Result<(Vec<u8>, Option<Negotiated>)> {
        payload(FrameCodec::new(self.limit()), frame)?;
        let (host, runner) = match Control::read(frame)? {
            Control::Messages(host) if self.messages => (host, self.runner_inventory()),
            // An older host knows only the first Ready capability. Never
            // answer its offer with the expanded inventory.
            Control::Offer(host) => {
                payload(CONTROL, frame)?;
                ensure!(
                    host.revisions.len() <= MAX_REVISIONS,
                    "legacy inventory limit"
                );
                (host, Self { messages: false }.runner_inventory())
            },
            _ => bail!("expected Postcard offer"),
        };
        match select(&host, &runner)? {
            Some(selected) => {
                let frame = Control::Selection(Selection {
                    runner,
                    selected: selected.clone(),
                })
                .frame()?;
                Ok((frame, Some(Negotiated(selected))))
            },
            None => Ok((Control::Decline(runner).frame()?, None)),
        }
    }

    /// Host side. Only an evidenced incompatibility permits fallback to v1.
    pub fn accept(self, frame: &[u8]) -> Result<Option<Negotiated>> {
        let bytes = payload(FrameCodec::new(self.limit()), frame)?;
        self.accept_payload(bytes)
    }

    /// For an ordered transport that has already consumed the frame prefix.
    pub fn accept_payload(self, bytes: &[u8]) -> Result<Option<Negotiated>> {
        FrameCodec::new(self.limit())
            .checked_size(bytes.len())
            .context("selection length")?;
        let (runner, choice) =
            match serde_json::from_slice(bytes).context("read Postcard selection")? {
                Control::Selection(Selection { runner, selected }) => (runner, Some(selected)),
                Control::Decline(runner) => (runner, None),
                Control::Messages(_) | Control::Offer(_) => bail!("unexpected Postcard offer"),
            };
        if !self.messages {
            ensure!(
                runner.revisions.len() <= MAX_REVISIONS,
                "legacy inventory limit"
            );
        }
        let expected = select(self.host_offer().inventory(), &runner)?;
        ensure!(choice == expected, "invalid Postcard selection or decline");
        Ok(expected.map(Negotiated))
    }
}

// A derived Serde struct also accepts a positional array. Require names
// throughout the handshake so malformed records cannot authorize fallback.
fn object<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a named object")
        }
        fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(std::marker::PhantomData))
}

fn revisions<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Revision>, D::Error> {
    #[derive(Deserialize)]
    struct Named(#[serde(deserialize_with = "object")] Revision);
    Ok(bounded(d)?.into_iter().map(|Named(r)| r).collect())
}

fn bounded<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    struct List<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for List<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {MESSAGE_REVISIONS} entries")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut entries = Vec::new();
            while entries.len() < MESSAGE_REVISIONS {
                let Some(value) = seq.next_element()? else {
                    break;
                };
                entries.push(value);
            }
            // The JSON deserializer requires the closing bracket on return.
            Ok(entries)
        }
    }
    d.deserialize_seq(List(std::marker::PhantomData))
}

/// At grant 1 the runner may receive a control or a full-size legacy
/// Initialize. Keep the response staged until the caller flushes it.
pub enum Startup {
    Initialize(v1::Initialize),
    Response(Vec<u8>, Option<Negotiated>),
}

impl Startup {
    /// Only the offered capability authorizes the control exchange.
    pub fn read(input: &mut impl std::io::Read, handshake: Option<Handshake>) -> Result<Self> {
        use std::io::Read;
        let mut header = [0; 4];
        input
            .read_exact(&mut header)
            .context("read startup header")?;
        let size = v1::CODEC.decode_header(header).context("startup size")?;
        if size.payload_len() <= MAX_CONTROL {
            let mut frame = header.to_vec();
            frame.resize(size.frame_len(), 0);
            input
                .read_exact(&mut frame[4..])
                .context("read startup body")?;
            if let Ok(v1::HostMessage::Initialize(init)) = serde_json::from_slice(&frame[4..]) {
                return Ok(Startup::Initialize(init));
            }
            let handshake = handshake.context("unexpected control without capability")?;
            let (frame, selection) = handshake
                .respond(&frame)
                .context("validate Postcard offer")?;
            return Ok(Startup::Response(frame, selection));
        }

        // Authenticate the outer tag before reserving a large body. A JSON
        // encoder can escape each ASCII letter as six bytes.
        // Limit the underlying reader so whitespace and read-ahead both count.
        let mut body = std::io::BufReader::new(input.take(MAX_CONTROL as u64));
        let mut byte = [0];
        for expected in *b"{\"" {
            loop {
                body.read_exact(&mut byte).context("read startup tag")?;
                if !matches!(byte[0], b' ' | b'\n' | b'\r' | b'\t') {
                    ensure!(byte[0] == expected, "invalid startup object");
                    break;
                }
            }
        }
        let mut tag = [b'"'; 2 + 6 * "PostcardMessages".len()];
        let mut len = 1;
        while len < tag.len() {
            body.read_exact(&mut tag[len..=len])
                .context("read startup key")?;
            len += 1;
            if tag[len - 1] == b'"' {
                break;
            }
        }
        let key = serde_json::from_slice::<String>(&tag[..len]).context("startup key")?;
        let messages = key == "PostcardMessages"
            && handshake
                .as_ref()
                .is_some_and(|h| size.payload_len() <= h.limit());
        ensure!(messages || key == "Initialize", "oversized startup control");
        let mut bytes = if messages {
            br#"{"PostcardMessages""#.to_vec()
        } else {
            br#"{"Initialize""#.to_vec()
        };
        let fetched = MAX_CONTROL - body.get_ref().limit() as usize;
        let unread = size.payload_len() - fetched;
        body.get_mut().set_limit(unread as u64);
        let remaining = unread + body.buffer().len();
        bytes
            .try_reserve_exact(remaining)
            .context("reserve startup frame")?;
        let start = bytes.len();
        bytes.resize(start + remaining, 0);
        body.read_exact(&mut bytes[start..])
            .context("read startup frame")?;
        if messages {
            let mut frame = (bytes.len() as u32).to_be_bytes().to_vec();
            frame.extend(bytes);
            let (reply, selection) = handshake.context("missing upgrade")?.respond(&frame)?;
            return Ok(Startup::Response(reply, selection));
        }
        let v1::HostMessage::Initialize(init) =
            serde_json::from_slice(&bytes).context("decode Initialize")?
        else {
            bail!("expected Initialize")
        };
        Ok(Startup::Initialize(init))
    }
}

#[cfg(test)]
#[path = "../unit/postcard/negotiation.rs"]
pub(super) mod tests;
