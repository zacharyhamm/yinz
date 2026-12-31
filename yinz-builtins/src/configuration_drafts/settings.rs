//! Catalog settings: their input, and the edit that writes one. A setting is written as
//! one node, so it needs none of the comparisons that a section does.

use super::{inspection::Records, *};
use crate::file_finder::{check_listing, check_openers};
use yinz_plugin_sdk::types::{
    data::KeyWithModifier,
    geometry::PercentOrFixed,
    input::web::{listen_address, origin},
};

/// The largest whole number that every JSON reader keeps exact.
const SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// How a form's text becomes a value.
pub enum Scalar<'a> {
    Boolean,
    Text,
    Choice(&'a [String]),
    Integer {
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
    Decimal(Option<[f64; 2]>),
    /// Enabled, Disabled or a whole number in range.
    Depth(Option<[f64; 2]>),
}

impl Scalar<'_> {
    /// An error says only what is wrong. The form says what the field takes.
    pub fn parse(&self, input: &str) -> Result<Value> {
        match self {
            Self::Boolean => {
                switch(input).with_context(|| format!("Choose {ENABLED} or {DISABLED}"))
            },
            Self::Text => Ok(Value::from(input)),
            Self::Choice(choices) if choices.iter().any(|choice| choice == input) => {
                Ok(Value::from(input))
            },
            Self::Choice(_) => bail!("Choose one of the listed values"),
            Self::Integer { minimum, maximum } => whole_number(input, *minimum, *maximum),
            Self::Decimal(range) => decimal(input, *range),
            Self::Depth(range) => match switch(input) {
                Some(value) => Ok(value),
                None => {
                    let (minimum, maximum) = whole_range(*range);
                    whole_number(input, minimum, maximum)
                },
            },
        }
    }
}

pub(super) const ENABLED: &str = "Enabled";
pub(super) const DISABLED: &str = "Disabled";

fn switch(input: &str) -> Option<Value> {
    match input {
        ENABLED | "true" => Some(Value::Bool(true)),
        DISABLED | "false" => Some(Value::Bool(false)),
        _ => None,
    }
}

/// Refuse a number outside its limits.
fn check_limits<T: PartialOrd>(input: &str, value: T, low: T, high: T) -> Result<()> {
    if value < low {
        bail!("{input} is too small");
    }
    if value > high {
        bail!("{input} is too large");
    }
    Ok(())
}

fn whole_number(input: &str, minimum: Option<i64>, maximum: Option<i64>) -> Result<Value> {
    let digits = input.strip_prefix('-').unwrap_or(input);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("{input:?} is not a whole number");
    }
    // Only a number with too many digits fails here, and it is outside every limit.
    let huge = if digits.len() < input.len() {
        i64::MIN
    } else {
        i64::MAX
    };
    let value = input.parse().unwrap_or(huge);
    let low = minimum.unwrap_or(-SAFE_INTEGER).max(-SAFE_INTEGER);
    let high = maximum.unwrap_or(SAFE_INTEGER).min(SAFE_INTEGER);
    check_limits(input, value, low, high)?;
    Ok(Value::from(value))
}

/// The host keeps decimals with 32 bits and writes the shortest text that reads back as the same
/// number, without a fraction where there is none. A saved value is compared with this one.
fn decimal(input: &str, range: Option<[f64; 2]>) -> Result<Value> {
    let number = |input: &str| {
        // The parser also takes exponents, signs and words such as `inf`.
        let digits = input.strip_prefix('-').unwrap_or(input);
        if !digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        let value: f32 = input.parse().ok()?;
        value.to_string().parse::<f64>().ok()
    };
    let value = number(input).with_context(|| format!("{input:?} is not a number"))?;
    let [low, high] = range.unwrap_or([f64::MIN, f64::MAX]);
    check_limits(input, value, low, high)?;
    if value.fract() == 0.0 && value.abs() <= SAFE_INTEGER as f64 {
        return Ok(Value::from(value as i64));
    }
    Ok(Value::from(value))
}

fn whole_range(range: Option<[f64; 2]>) -> (Option<i64>, Option<i64>) {
    let bound = |index: usize| range.map(|range| range[index] as i64);
    (bound(0), bound(1))
}

/// Where the web app listens, and whether other computers may reach it there.
const ADDRESS: &str = "web.address";
const ACCESS: &str = "web.allow_non_loopback";
/// The web app shows its own name in place of a longer title.
const TITLE_CHARS: usize = 64;

/// The stored form of a text setting. Its plugin would ignore a text of the wrong form without a
/// word, so refuse that here.
fn check_text<'a>(name: &str, input: &'a str) -> Result<&'a str> {
    let text = input.trim();
    match name.strip_prefix("plugins.").unwrap_or_default() {
        "file-finder.width" | "file-finder.height" => {
            let size = text.parse::<PercentOrFixed>();
            if !size.is_ok_and(|size| !size.is_zero()) {
                bail!("{text:?} is not a size. Use a number such as 80, or up to 100%.");
            }
            Ok(text)
        },
        "file-finder.x" | "file-finder.y" => {
            if text.parse::<PercentOrFixed>().is_err() {
                bail!("{text:?} is not a distance. Use a number such as 5, or up to 100%.");
            }
            Ok(text)
        },
        "file-finder.openers_json" => {
            check_json(text, check_openers)?;
            Ok(text)
        },
        "file-finder.listing_json" => {
            check_json(text, check_listing)?;
            Ok(text)
        },
        "compact-bar.tooltip" => {
            if text.parse::<KeyWithModifier>().is_err() {
                bail!("{text:?} is not a key. Use one such as F1 or Ctrl h.");
            }
            Ok(text)
        },
        "web.title" => {
            let count = text.chars().count();
            if count > TITLE_CHARS {
                bail!("This title has {count} characters. Use at most {TITLE_CHARS}.");
            }
            if text.contains(char::is_control) {
                bail!("A title cannot have tabs or other control characters");
            }
            Ok(text)
        },
        _ => Ok(input),
    }
}

fn check_json(text: &str, check: fn(&str) -> Result<()>) -> Result<()> {
    if let Err(error) = serde_json::from_str::<Value>(text) {
        bail!("This is not JSON: {error}");
    }
    if let Err(error) = check(text) {
        bail!("The file finder cannot use this: {error:#}");
    }
    Ok(())
}

/// The themes that a client can choose from.
pub fn theme_names(snapshot: &ConfigurationSnapshot, client: &str) -> Vec<String> {
    let nodes = effective(snapshot, client);
    let themes = nodes.iter().filter(|node| node.name == "themes");
    themes
        .flat_map(|themes| &themes.children)
        .map(|theme| theme.name.clone())
        .collect()
}

/// Keep each value on one line. Quoting lets the field preserve paths that contain a
/// newline or have significant spaces at the ends.
fn mapping_children(input: &str) -> Result<Vec<DraftNode>> {
    let mut entries = BTreeMap::new();
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let (name, value) = line
            .split_once('=')
            .filter(|(name, _)| !name.trim().is_empty())
            .context("Use name=value on each line")?;
        let name = name.trim();
        let value = value.trim();
        let text = if value.starts_with('"') {
            serde_json::from_str::<String>(value)
                .with_context(|| format!("Check the quoted value for {name:?}"))?
        } else {
            value.to_owned()
        };
        let mut entry = empty_node(name);
        entry.arguments.push(text.into());
        if entries.insert(name, DraftNode::new(entry)).is_some() {
            bail!("Use {name:?} only once");
        }
    }
    Ok(entries.into_values().collect())
}

impl Draft {
    /// Set a catalog setting from the text of its form field. Lists also accept commas
    /// between entries. Mappings use whole lines since a value can contain commas.
    pub fn set_scalar(&mut self, input: &str) -> Result<()> {
        let setting = self.setting().context("Select a catalog setting")?;
        let current = self.live.fields.arguments.first().and_then(Value::as_str);
        // These have a text field, which keeps the spaces around a number.
        let number = input.trim();
        let value = match setting.kind.as_str() {
            "mapping" => {
                self.live.children = mapping_children(input)?;
                self.set_arguments(vec![]);
                return Ok(());
            },
            "list" => {
                let entries = input.split(['\n', ',']).map(str::trim);
                let entries: Vec<_> = entries.filter(|entry| !entry.is_empty()).collect();
                // The web app skips any other text without a word.
                let mut wrong = entries.iter().filter(|entry| origin(entry).is_none());
                if setting.name == "web.allowed_origins"
                    && let Some(wrong) = wrong.next()
                {
                    bail!("{wrong:?} is not an address such as https://my-host:7443");
                }
                return self.set_list(&entries);
            },
            "boolean" => Scalar::Boolean.parse(input)?,
            "number" => {
                let bound = |limit: u64| i64::try_from(limit).unwrap_or(i64::MAX);
                Scalar::Integer {
                    minimum: setting.minimum.map(bound),
                    maximum: setting.maximum.map(bound),
                }
                .parse(input)?
            },
            "integer" => {
                let (minimum, maximum) = whole_range(setting.range);
                Scalar::Integer { minimum, maximum }.parse(number)?
            },
            "decimal" => Scalar::Decimal(setting.range).parse(number)?,
            "depth" => Scalar::Depth(setting.range).parse(number)?,
            // A configuration can hold a value that the catalog does not offer.
            _ if current == Some(input) => Value::from(input),
            "theme" => {
                let names = theme_names(&self.snapshot, &self.client);
                if names.is_empty() {
                    Value::from(input)
                } else {
                    Scalar::Choice(&names).parse(input)?
                }
            },
            _ if !setting.choices.is_empty() => Scalar::Choice(&setting.choices).parse(input)?,
            _ if setting.name == ADDRESS => Value::from(input.trim()),
            _ => Value::from(check_text(&setting.name, input)?),
        };
        self.check_listening(Some(&value))?;
        self.set_arguments(vec![value]);
        Ok(())
    }

    /// Why the setting cannot go without a value, if the pages know that.
    pub fn check_unset(&self) -> Result<()> {
        self.check_listening(None)
    }

    /// Refuse a listen address of the web app that is none, or that needs network access while
    /// that is off. `value` is the new value of either setting. The host refuses this too, but in
    /// the words of a file.
    fn check_listening(&self, value: Option<&Value>) -> Result<()> {
        let setting = |name: &str| {
            let mut settings = self.snapshot.catalog.iter();
            settings.find(|setting| setting.name == name)
        };
        let saved = |name: &str| {
            let node = leaf(&self.snapshot.saved, &setting(name)?.full_path());
            node.ok()??.arguments.first()
        };
        let sets_address = self.name == ADDRESS;
        let (address, access) = match self.name.as_str() {
            ADDRESS => (value, saved(ACCESS)),
            ACCESS => (saved(ADDRESS), value),
            _ => return Ok(()),
        };
        let Some(text) = address.and_then(Value::as_str) else {
            return Ok(());
        };
        let address = match listen_address(text) {
            Some(address) => address,
            None if sets_address => bail!("{text:?} is not an IP address"),
            None => return Ok(()),
        };
        if address.is_loopback() || access == Some(&Value::Bool(true)) {
            return Ok(());
        }
        let label = |name| setting(name).map_or(name, |setting| &setting.label);
        let first = if sets_address {
            format!("Turn on {} first", label(ACCESS))
        } else {
            format!("Change {} first", label(ADDRESS))
        };
        bail!("{first}: other computers can reach {address}")
    }

    /// Set all entries of a `list` setting.
    pub fn set_list(&mut self, entries: &[&str]) -> Result<()> {
        if self.setting().is_none_or(|setting| setting.kind != "list") {
            bail!("Select a list setting");
        }
        // The host does not store an empty web list, so that is the same as no value.
        if entries.is_empty() && self.full_path[0] == "web" {
            return self.unset();
        }
        self.set_arguments(entries.iter().map(|entry| Value::from(*entry)).collect());
        Ok(())
    }

    /// Remove the configured value of a catalog setting, so that its default applies.
    pub fn unset(&mut self) -> Result<()> {
        if self.setting().is_none() {
            bail!("Select a catalog setting");
        }
        self.check_listening(None)?;
        self.unset = true;
        Ok(())
    }

    fn set_arguments(&mut self, mut arguments: Vec<Value>) {
        // The host writes a plugin option as a switch where its text is one, and as text otherwise.
        if self.full_path[0] == "plugins" {
            for value in &mut arguments {
                match value {
                    Value::String(text) if text == "true" => *value = true.into(),
                    Value::String(text) if text == "false" => *value = false.into(),
                    Value::Number(number) => *value = number.to_string().into(),
                    _ => {},
                }
            }
        }
        self.live.fields.arguments = arguments;
        self.unset = false;
        self.explicit.insert(self.live.id);
    }

    pub(super) fn check_destination(&self, destination: &Destination) -> Result<()> {
        if *destination == Destination::Session && self.permanent_only() {
            bail!("This configuration setting can only be saved permanently");
        }
        Ok(())
    }

    /// The edit that writes or resets this setting, or `None` if every written layer already
    /// holds the drafted value.
    pub(super) fn setting_edit(&self, destination: Destination) -> Result<Option<Edit>> {
        if !self.unset && self.resets.is_empty() && !self.sets_value() {
            return Ok(None);
        }
        self.check_destination(&destination)?;
        let permanent = destination == Destination::Permanent;
        let path = &self.full_path;
        let saved = self.project(&self.snapshot.saved)?;
        let clients = self.snapshot.clients.values();
        let clients = clients
            .map(|nodes| self.project(nodes))
            .collect::<Result<Vec<_>>>()?;
        let overridden = Records::overrides(&self.snapshot).hold(path);
        let after = self.current();
        let writes = if self.unset {
            overridden || saved.is_some() || clients.iter().any(Option::is_some)
        } else {
            self.sets_value()
                && (self.original != after
                    || permanent && (saved != after || overridden)
                    || !permanent && clients.iter().any(|client| *client != after))
        };
        if writes && !self.resets.is_empty() {
            bail!("Configuration edits overlap at {path:?}");
        }
        if writes {
            self.check_alias(permanent)?;
        }
        if let Some(node) = &after {
            validate_payload(node, path.len() - 1)?;
        }
        let patch = writes.then(|| Patch {
            path: path.clone(),
            node: after,
            reset: false,
        });
        let reset = (!self.resets.is_empty()).then(|| path.clone());
        Ok((patch.is_some() || reset.is_some()).then(|| Edit {
            revision: self.snapshot.revision.clone(),
            destination,
            patches: patch.into_iter().collect(),
            reset: reset.into_iter().collect(),
            preview: false,
        }))
    }

    /// The host would create a missing plugin alias without its location.
    fn check_alias(&self, permanent: bool) -> Result<()> {
        let [root, alias, _, ..] = &self.full_path[..] else {
            return Ok(());
        };
        if root != "plugins" {
            return Ok(());
        }
        let saved = permanent.then_some(&self.snapshot.saved);
        for nodes in saved.into_iter().chain(self.snapshot.clients.values()) {
            if leaf(nodes, &self.full_path[..2])?.is_none() {
                bail!(
                    "The plugin list has no {alias:?}. Add it there before you change its options."
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../unit/configuration_settings.rs"]
pub(super) mod tests;
