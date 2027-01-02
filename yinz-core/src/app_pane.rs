//! Apps that run on a client's computer and have a pane in a session.
//!
//! The session has only the name of such an app and of its program. Both come from a window, so they
//! are untrusted text: nothing here says how to start the app, and nothing may be derived from it.

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

const PREFIX: &str = "app-";
const DIGITS: usize = 16;
/// The longest program name that a pane shows, in characters.
const MAX_PROGRAM: usize = 80;
/// How many apps one window can ask about at a time.
pub const MAX_APPS: usize = 256;

/// The random ID of an app, which the window that started it made up. It is written as `app-` and
/// 16 hexadecimal digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AppPaneId(u64);

impl AppPaneId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for AppPaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}{:0DIGITS$x}", self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not the ID of an app")]
pub struct InvalidAppPaneId;

impl FromStr for AppPaneId {
    type Err = InvalidAppPaneId;

    fn from_str(name: &str) -> Result<Self, InvalidAppPaneId> {
        let digits = name.strip_prefix(PREFIX).ok_or(InvalidAppPaneId)?;
        // `from_str_radix` also takes a sign and upper case, which would give an app two names.
        let valid = digits.len() == DIGITS
            && digits
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        valid
            .then(|| u64::from_str_radix(digits, 16).ok())
            .flatten()
            .map(Self)
            .ok_or(InvalidAppPaneId)
    }
}

impl TryFrom<String> for AppPaneId {
    type Error = InvalidAppPaneId;

    fn try_from(name: String) -> Result<Self, InvalidAppPaneId> {
        name.parse()
    }
}

impl From<AppPaneId> for String {
    fn from(app: AppPaneId) -> Self {
        app.to_string()
    }
}

/// An app and the name of its program, as its pane has them.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(from = "UncheckedAppPane")]
pub struct AppPane {
    app: AppPaneId,
    program: String,
}

#[derive(Deserialize)]
struct UncheckedAppPane {
    app: AppPaneId,
    program: String,
}

impl From<UncheckedAppPane> for AppPane {
    fn from(unchecked: UncheckedAppPane) -> Self {
        Self::new(unchecked.app, &unchecked.program)
    }
}

impl AppPane {
    /// The name is cut to a length that a pane can show. Characters that could change other text
    /// around it are left out.
    pub fn new(app: AppPaneId, program: &str) -> Self {
        let program: String = program
            .chars()
            .filter(|c| !c.is_control() && !is_format_control(*c))
            .take(MAX_PROGRAM)
            .collect();
        let program = match program.trim() {
            "" => "app".to_owned(),
            name => name.to_owned(),
        };
        Self { app, program }
    }

    pub fn app(&self) -> AppPaneId {
        self.app
    }

    pub fn program(&self) -> &str {
        &self.program
    }
}

/// Line separators and the marks that reorder the text around them.
fn is_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// What a window wants of the panes of its apps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppPaneRequest {
    /// Open a pane for an app that the window has just started. If the session already has one for
    /// it, that pane stays the only one.
    Open(AppPane),
    /// Say in every frame where the panes of these apps are. It replaces the previous question and
    /// never opens a pane. The frames repeat the number of the newest question.
    Find { question: u64, apps: Vec<AppPaneId> },
    /// Close the pane of an app that has ended.
    Close(AppPaneId),
}

#[cfg(test)]
#[path = "unit/app_pane_tests.rs"]
mod tests;
