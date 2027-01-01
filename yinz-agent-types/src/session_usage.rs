//! A cumulative replacement for one provider's root session. Missing snapshots are no-ops.
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct SessionUsage {
    pub total_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Already included in input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// Already included in output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<SessionCost>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCost {
    /// Millionths of the named currency.
    pub micros: u64,
    pub currency: String,
    pub estimated: bool,
}

#[derive(Deserialize)]
struct Counts {
    total_tokens: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

// Parse separately so duplicate cost keys invalidate only the price.
#[derive(Deserialize)]
struct Pricing<'a> {
    #[serde(borrow)]
    cost: Option<&'a RawValue>,
}

impl<'de> Deserialize<'de> for SessionUsage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Self::parse(&value.to_string())
            .ok_or_else(|| serde::de::Error::custom("invalid session usage"))
    }
}

impl SessionUsage {
    /// Ignore invalid optional snapshots without rejecting the containing record.
    pub fn deserialize_optional<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Self>, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Ok(Self::parse(raw.get()))
    }

    pub fn parse(json: &str) -> Option<Self> {
        if !json.trim_start().starts_with('{') {
            return None;
        }
        let Counts {
            total_tokens,
            input_tokens,
            output_tokens,
            cached_input_tokens,
            reasoning_tokens,
        } = serde_json::from_str(json).ok()?;
        let total_tokens = match (input_tokens, output_tokens, total_tokens) {
            (Some(input), Some(output), total) => {
                let sum = input.checked_add(output)?;
                if total.is_some_and(|t| t != sum) {
                    return None;
                }
                sum
            },
            (None, None, Some(total)) => total,
            _ => return None,
        };
        if cached_input_tokens > input_tokens || reasoning_tokens > output_tokens {
            return None;
        }
        let cost = serde_json::from_str::<Pricing>(json)
            .ok()
            .and_then(|pricing| pricing.cost)
            .filter(|raw| raw.get().starts_with('{'))
            .and_then(|raw| serde_json::from_str::<SessionCost>(raw.get()).ok())
            .filter(|c| {
                c.currency.len() == 3 && c.currency.bytes().all(|b| b.is_ascii_uppercase())
            });
        Some(Self {
            total_tokens,
            input_tokens,
            output_tokens,
            cached_input_tokens,
            reasoning_tokens,
            cost,
        })
    }
}
