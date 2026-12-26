//! The `web { }` config block: the session's mobile web interface.
//!
//! ```kdl
//! web {
//!     enabled true
//!     // address "127.0.0.1"
//!     // port 7419
//!     // plugin "web"
//!     // allowed_hosts "box.tail1234.ts.net"
//!     // allowed_origins "https://box.tail1234.ts.net:7443"
//!     // tailscale_users "me@github"
//!     // session_days 30
//!     // https_port_hint 7443
//! }
//! ```
//!
//! A field of `Config`, not of `Options`, so it never crosses the client-server protobuf. It
//! takes effect when a session starts; a password file is a serving condition, not a start
//! condition.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Serialize};

pub const DEFAULT_WEB_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
pub const DEFAULT_WEB_PORT: u16 = 7419;
pub const DEFAULT_WEB_PLUGIN: &str = "web";
pub const DEFAULT_WEB_SESSION_DAYS: u32 = 30;
pub const WEB_SESSION_DAYS_RANGE: std::ops::RangeInclusive<u32> = 1..=90;
pub const DEFAULT_WEB_HTTPS_PORT_HINT: u16 = 7443;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebConfig {
    /// Default false.
    pub enabled: Option<bool>,
    /// The listen IP address; default `127.0.0.1`. Named `address` rather than `bind`, which
    /// the configuration editor keys as a keybinding.
    pub address: Option<String>,
    /// Default 7419; 0 binds an ephemeral port.
    pub port: Option<u16>,
    /// Required for a non-loopback `address`.
    pub allow_non_loopback: Option<bool>,
    /// Alias or URL of the route plugin; default alias `web`.
    pub plugin: Option<String>,
    /// Extra exact hosts, added to loopback and `*.ts.net`.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Extra exact origins, `scheme://host:port`.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Tailscale logins allowed in addition to the password; empty turns the check off.
    #[serde(default)]
    pub tailscale_users: Vec<String>,
    /// Absolute session lifetime, 1..=90 days; default 30.
    pub session_days: Option<u32>,
    /// The `tailscale serve --https` port printed in help text; default 7443.
    pub https_port_hint: Option<u16>,
}

/// The IP address that a listen address names. An IPv6 address can have brackets, but only both.
pub fn listen_address(text: &str) -> Option<IpAddr> {
    let text = text.trim();
    let inner = text.strip_prefix('[');
    let inner = inner.and_then(|inner| inner.strip_suffix(']'));
    inner.unwrap_or(text).parse().ok()
}

/// An origin as the web app compares it: `http` or `https`, a host and maybe a port. Nothing for
/// any other text, such as an address with a path.
pub fn origin(text: &str) -> Option<String> {
    let (scheme, authority) = text.split_once("://")?;
    let is_port =
        |port: &str| port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok();
    let is_label = |label: &str| {
        let mut bytes = label.bytes();
        let ends = label.starts_with('-') || label.ends_with('-');
        !label.is_empty() && !ends && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let valid = match authority.strip_prefix('[') {
        Some(rest) => {
            let (host, end) = rest.split_once(']')?;
            let port = end.strip_prefix(':');
            host.parse::<Ipv6Addr>().is_ok() && (end.is_empty() || port.is_some_and(is_port))
        },
        None => {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            host.split('.').all(is_label) && port.is_none_or(is_port)
        },
    };
    let authority = authority.to_ascii_lowercase();
    (valid && ["http", "https"].contains(&scheme)).then(|| format!("{scheme}://{authority}"))
}

impl WebConfig {
    /// Field by field, `other`'s `Some` (or non-empty list) wins.
    pub fn merge(self, other: Self) -> Self {
        fn list(mine: Vec<String>, theirs: Vec<String>) -> Vec<String> {
            if theirs.is_empty() {
                mine
            } else {
                theirs
            }
        }
        WebConfig {
            enabled: other.enabled.or(self.enabled),
            address: other.address.or(self.address),
            port: other.port.or(self.port),
            allow_non_loopback: other.allow_non_loopback.or(self.allow_non_loopback),
            plugin: other.plugin.or(self.plugin),
            allowed_hosts: list(self.allowed_hosts, other.allowed_hosts),
            allowed_origins: list(self.allowed_origins, other.allowed_origins),
            tailscale_users: list(self.tailscale_users, other.tailscale_users),
            session_days: other.session_days.or(self.session_days),
            https_port_hint: other.https_port_hint.or(self.https_port_hint),
        }
    }

    /// Whether the config asks for the server; `bind_addr` must also succeed for it to start.
    pub fn enabled(&self) -> bool {
        self.enabled == Some(true)
    }

    /// The listen address. A non-loopback address requires `allow_non_loopback true`.
    pub fn bind_addr(&self) -> Result<SocketAddr, String> {
        let ip = match self.address.as_deref().map(str::trim) {
            None => DEFAULT_WEB_ADDRESS,
            Some(text) => listen_address(text)
                .ok_or_else(|| format!("web address '{text}' is not an IP address"))?,
        };
        if !ip.is_loopback() && self.allow_non_loopback != Some(true) {
            return Err(format!(
                "other computers can reach the web address '{ip}'; turn on network access \
                 (`allow_non_loopback true`) first"
            ));
        }
        Ok(SocketAddr::new(ip, self.port.unwrap_or(DEFAULT_WEB_PORT)))
    }

    pub fn plugin_or_default(&self) -> String {
        self.plugin
            .as_deref()
            .map(str::trim)
            .filter(|plugin| !plugin.is_empty())
            .unwrap_or(DEFAULT_WEB_PLUGIN)
            .to_owned()
    }

    pub fn session_days_or_default(&self) -> u32 {
        self.session_days.unwrap_or(DEFAULT_WEB_SESSION_DAYS)
    }

    pub fn https_port_hint_or_default(&self) -> u16 {
        self.https_port_hint.unwrap_or(DEFAULT_WEB_HTTPS_PORT_HINT)
    }

    /// Every rule a config file is held to: the listen address and the session lifetime.
    pub fn validate(&self) -> Result<(), String> {
        self.bind_addr()?;
        if let Some(days) = self.session_days
            && !WEB_SESSION_DAYS_RANGE.contains(&days)
        {
            return Err(format!(
                "web session_days {days} is outside {}..={}",
                WEB_SESSION_DAYS_RANGE.start(),
                WEB_SESSION_DAYS_RANGE.end()
            ));
        }
        Ok(())
    }
}
