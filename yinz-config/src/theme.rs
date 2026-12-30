use serde::{
    de::{Error, Visitor},
    Deserialize, Deserializer, Serialize, Serializer,
};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::Arc,
};

use yinz_types::style::Styling;

#[derive(Debug, Default, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct UiConfig {
    pub pane_frames: FrameConfig,
}

impl UiConfig {
    pub fn merge(&self, other: UiConfig) -> Self {
        let mut merged = *self;
        merged.pane_frames = merged.pane_frames.merge(other.pane_frames);
        merged
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct FrameConfig {
    pub rounded_corners: bool,
    pub hide_session_name: bool,
    /// The flags above that are off because a file says so, not because it leaves them out.
    #[serde(default)]
    pub(crate) turned_off: FrameFlags,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub(crate) struct FrameFlags {
    rounded_corners: bool,
    hide_session_name: bool,
}

impl FrameConfig {
    pub(crate) fn new(rounded_corners: Option<bool>, hide_session_name: Option<bool>) -> Self {
        Self {
            rounded_corners: rounded_corners == Some(true),
            hide_session_name: hide_session_name == Some(true),
            turned_off: FrameFlags {
                rounded_corners: rounded_corners == Some(false),
                hide_session_name: hide_session_name == Some(false),
            },
        }
    }

    /// `rounded_corners` and `hide_session_name` as configured, `None` where a flag is unset.
    pub(crate) fn configured(&self) -> (Option<bool>, Option<bool>) {
        let flag = |on: bool, off: bool| (on || off).then_some(on);
        (
            flag(self.rounded_corners, self.turned_off.rounded_corners),
            flag(self.hide_session_name, self.turned_off.hide_session_name),
        )
    }

    /// `other` changes only the flags it sets.
    pub fn merge(&self, other: FrameConfig) -> Self {
        let (rounded_corners, hide_session_name) = self.configured();
        let (other_corners, other_name) = other.configured();
        Self::new(
            other_corners.or(rounded_corners),
            other_name.or(hide_session_name),
        )
    }
}

#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Themes(Arc<HashMap<String, Theme>>);

impl fmt::Debug for Themes {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut stable_sorted = BTreeMap::new();
        for (theme_name, theme) in self.0.iter() {
            stable_sorted.insert(theme_name, theme);
        }
        write!(f, "{:#?}", stable_sorted)
    }
}

impl Themes {
    pub fn from_data(theme_data: HashMap<String, Theme>) -> Self {
        Themes(Arc::new(theme_data))
    }
    pub fn insert(&mut self, theme_name: String, theme: Theme) {
        Arc::make_mut(&mut self.0).insert(theme_name, theme);
    }
    pub(crate) fn extend(&mut self, other: Themes) {
        for (name, theme) in Arc::unwrap_or_clone(other.0) {
            self.insert(name, theme);
        }
    }
    pub fn merge(&self, other: Themes) -> Self {
        let mut merged = self.clone();
        merged.extend(other);
        merged
    }
    pub fn get_theme(&self, theme_name: &str) -> Option<&Theme> {
        self.0.get(theme_name)
    }
    pub fn inner(&self) -> &HashMap<String, Theme> {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Hash, Deserialize, Serialize)]
pub struct Theme {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<yinz_types::style::TerminalTheme>,
    pub sourced_from_external_file: bool,
    #[serde(flatten)]
    pub palette: Styling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HexColor(u8, u8, u8);

impl From<HexColor> for (u8, u8, u8) {
    fn from(e: HexColor) -> (u8, u8, u8) {
        let HexColor(r, g, b) = e;
        (r, g, b)
    }
}

pub struct HexColorVisitor();

impl<'de> Visitor<'de> for HexColorVisitor {
    type Value = HexColor;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "a hex color in the format #RGB or #RRGGBB")
    }

    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E>
    where
        E: Error,
    {
        yinz_types::colors::parse_hex_rgb(s)
            .map(|(r, g, b)| HexColor(r, g, b))
            .ok_or_else(|| Error::custom("Hex color must be of form \"#RGB\" or \"#RRGGBB\""))
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(HexColorVisitor())
    }
}
impl Serialize for HexColor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(format!("{:02X}{:02X}{:02X}", self.0, self.1, self.2).as_str())
    }
}

#[cfg(test)]
#[path = "./unit/theme_test.rs"]
mod theme_test;
