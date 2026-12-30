//! With serde_json's raw_value feature, Value::deserialize treats a private
//! first map key as an instruction to parse its value again. Guest JSON has
//! no reserved keys. Read every map key as a string, including nested maps.
use super::{de, fmt, object, Deserialize, Deserializer, HostCall, HostReply, Json};

pub(super) struct Literal(pub Json);

impl<'de> Deserialize<'de> for Literal {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        read(d).map(Self)
    }
}

pub(super) fn read<'de, D: Deserializer<'de>>(d: D) -> Result<Json, D::Error> {
    struct Visitor;
    impl<'de> de::Visitor<'de> for Visitor {
        type Value = Json;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON value")
        }
        fn visit_unit<E>(self) -> Result<Json, E> {
            Ok(Json::Null)
        }
        fn visit_bool<E>(self, value: bool) -> Result<Json, E> {
            Ok(value.into())
        }
        fn visit_i64<E>(self, value: i64) -> Result<Json, E> {
            Ok(value.into())
        }
        fn visit_u64<E>(self, value: u64) -> Result<Json, E> {
            Ok(value.into())
        }
        fn visit_f64<E>(self, value: f64) -> Result<Json, E> {
            Ok(value.into())
        }
        fn visit_str<E>(self, value: &str) -> Result<Json, E> {
            Ok(value.into())
        }
        fn visit_string<E>(self, value: String) -> Result<Json, E> {
            Ok(value.into())
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
            let mut values = Vec::new();
            while let Some(Literal(value)) = seq.next_element()? {
                values.push(value);
            }
            Ok(Json::Array(values))
        }
        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
            let mut values = serde_json::Map::new();
            while let Some((key, Literal(value))) = map.next_entry()? {
                values.insert(key, value);
            }
            Ok(Json::Object(values))
        }
    }
    d.deserialize_any(Visitor)
}

pub(crate) fn parse(text: &str) -> serde_json::Result<Json> {
    serde_json::from_str::<Literal>(text).map(|v| v.0)
}

pub(super) fn call<'de, D: Deserializer<'de>>(d: D) -> Result<HostCall, D::Error> {
    let call: HostCall<Literal> = object(d)?;
    Ok(HostCall {
        exchange_id: call.exchange_id,
        actor: call.actor,
        permission_id: call.permission_id,
        command: call.command.0,
    })
}

pub(super) fn reply<'de, D: Deserializer<'de>>(d: D) -> Result<HostReply, D::Error> {
    let reply: HostReply<Literal> = object(d)?;
    Ok(HostReply {
        exchange_id: reply.exchange_id,
        next_id: reply.next_id,
        reply: reply.reply.map(|v| v.0),
    })
}
