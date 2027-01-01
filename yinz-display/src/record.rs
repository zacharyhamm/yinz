//! Which apps run in a process of their own, and which session shows each of them.
//!
//! A window finds such an app again through a private record beside the app's socket. It names
//! nothing that the app was started with.
use serde::{Deserialize, Serialize};
use std::fmt;

const PREFIX: &str = "app-";
const DIGITS: usize = 16;
const RECORD_SUFFIX: &str = ".json";
const DISPLAY_SUFFIX: &str = ".wayland";

/// The name of an app that runs outside any pane, and of its socket. No pane has such a
/// reference. It is short, because the path of a socket has to be.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AppId(String);

impl AppId {
    /// A name that nobody can guess.
    pub(crate) fn random() -> Result<Self, getrandom::Error> {
        Ok(Self(format!("{PREFIX}{:0DIGITS$x}", getrandom::u64()?)))
    }

    pub fn parse(name: &str) -> Option<Self> {
        let digits = name.strip_prefix(PREFIX)?;
        let valid = digits.len() == DIGITS
            && digits
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        valid.then(|| Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name of the file with the app's record.
    pub(crate) fn record(&self) -> String {
        format!("{self}{RECORD_SUFFIX}")
    }

    /// The name of the socket on which the app's display waits for the app.
    pub(crate) fn display(&self) -> String {
        format!("{self}{DISPLAY_SUFFIX}")
    }

    /// The app whose record this file is.
    pub(crate) fn of_record(file: &str) -> Option<Self> {
        Self::parse(file.strip_suffix(RECORD_SUFFIX)?)
    }

    /// The app that this file belongs to.
    pub(crate) fn of_file(file: &str) -> Option<Self> {
        Self::parse(file)
            .or_else(|| Self::of_record(file))
            .or_else(|| Self::parse(file.strip_suffix(DISPLAY_SUFFIX)?))
    }
}

impl fmt::Display for AppId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for AppId {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        Self::parse(&name).ok_or_else(|| format!("{name:?} is not the ID of an app"))
    }
}

impl From<AppId> for String {
    fn from(app: AppId) -> Self {
        app.0
    }
}

/// The session that shows an app. Sessions with the same name on two hosts are two sessions.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Owner {
    /// The SSH host of the session, as the window names it. None for this computer.
    pub host: Option<String>,
    pub session: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) app: AppId,
    /// The name of the program, without its directory and arguments.
    pub(crate) program: String,
    #[serde(flatten)]
    pub(crate) owner: Owner,
}

#[cfg(test)]
#[path = "unit/record.rs"]
mod tests;
