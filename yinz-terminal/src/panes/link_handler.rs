use super::LinkAnchor;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

const TERMINATOR: &str = "\u{1b}\\";
const MAX_LINKS: usize = 64 * 1024;
const MAX_LINK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LinkHandler {
    links: Vec<Link>,
    link_bytes: usize,
    /// Indices into `links` by the hash of [`Link::key`]. Applications send the same links again
    /// with every repaint, which must not use up the table.
    #[serde(skip)]
    by_hash: HashMap<u64, u32>,
    #[serde(skip)]
    hasher: RandomState,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Link {
    pub id: Option<String>,
    pub uri: String,
    /// The program supplied `id` through OSC 8's `id=` parameter, rather than it being a
    /// synthetic id given to a detected URL. Older migrated tables read as synthetic.
    #[serde(default)]
    pub explicit_id: bool,
}

impl Link {
    /// Whether this is a URL found in a pane's text, rather than a link a program set.
    fn is_detected(&self) -> bool {
        self.id.is_some() && !self.explicit_id
    }

    /// Links with equal keys are one entry of the table. The synthetic id of a detected URL is
    /// left out, because it only names its entry.
    fn key(&self) -> (bool, Option<&str>, &str) {
        (
            self.is_detected(),
            self.id.as_deref().filter(|_| self.explicit_id),
            &self.uri,
        )
    }
}

/// What makes two hyperlinks the same link for native viewers: the program's explicit OSC 8
/// `id=` together with the URI, or the URI alone when the program gave no id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LinkIdentity<'a> {
    pub id: Option<&'a str>,
    pub uri: &'a str,
}

impl LinkHandler {
    /// Merge source indices into the destination's shared link table, preserving existing panes.
    pub(crate) fn merge_migration(&mut self, source: &Self) -> Result<Vec<u32>, String> {
        let mut merged = self.clone();
        let mut indices = Vec::with_capacity(source.links.len());
        for link in &source.links {
            match merged.insert_link(link.clone()) {
                LinkAnchor::Start(index) => indices.push(index),
                LinkAnchor::End => {
                    return Err("terminal hyperlink table cannot fit the migrating session".into())
                },
            }
        }
        *self = merged;
        Ok(indices)
    }

    pub fn new() -> Self {
        Self {
            links: Vec::new(),
            link_bytes: 0,
            by_hash: HashMap::new(),
            hasher: RandomState::new(),
        }
    }

    pub fn dispatch_osc8(&mut self, params: &[&[u8]]) -> Option<LinkAnchor> {
        let (Some(&link_params), Some(uri)) = (params.get(1), params.get(2..)) else {
            return None;
        };
        // The parser splits at every semicolon, but only the first two are separators.
        let uri = uri.join(&b';');
        log::debug!(
            "dispatching osc8, params: {:?}, uri: {:?}",
            std::str::from_utf8(link_params),
            std::str::from_utf8(&uri)
        );

        if !uri.is_empty() {
            // Retain a stable index while any scrollback cell can reference the link.
            String::from_utf8(uri).ok().map(|uri| {
                let id = link_params
                    .split(|&b| b == b':')
                    .find(|kv| kv.starts_with(b"id="))
                    .and_then(|kv| String::from_utf8(kv[3..].to_vec()).ok());
                let explicit_id = id.is_some();
                self.insert_link(Link {
                    id,
                    uri,
                    explicit_id,
                })
            })
        } else {
            // there is no link, so consider it a link end
            Some(LinkAnchor::End)
        }
    }

    /// The link for a URL found in a pane's text.
    pub fn link_to_detected_url(&mut self, url: String) -> LinkAnchor {
        self.insert_link(Link {
            id: Some(self.links.len().to_string()),
            uri: url,
            explicit_id: false,
        })
    }

    /// Whether the link at `index` is a URL found in a pane's text.
    pub(crate) fn is_detected(&self, index: u32) -> bool {
        self.links
            .get(index as usize)
            .is_some_and(Link::is_detected)
    }

    /// The table's entry for `link`, adding it if there is none.
    fn insert_link(&mut self, link: Link) -> LinkAnchor {
        let hash = self.hasher.hash_one(link.key());
        if let Some(&index) = self.by_hash.get(&hash)
            && self
                .links
                .get(index as usize)
                .is_some_and(|known| known.key() == link.key())
        {
            return LinkAnchor::Start(index);
        }
        let link_bytes = link.uri.capacity() + link.id.as_ref().map_or(0, String::capacity);
        // ponytail: stop adding links at either cap; reclaim through cell ownership if needed.
        // Never reuse an index: another pane or a scrollback cell may still reference it.
        if self.links.len() >= MAX_LINKS || link_bytes > MAX_LINK_BYTES - self.link_bytes {
            return LinkAnchor::End;
        }
        let index = self.links.len() as u32;
        self.link_bytes += link_bytes;
        self.links.push(link);
        self.by_hash.insert(hash, index);
        LinkAnchor::Start(index)
    }

    pub fn uri(&self, anchor: Option<LinkAnchor>) -> Option<&str> {
        match anchor? {
            LinkAnchor::Start(index) => {
                self.links.get(index as usize).map(|link| link.uri.as_str())
            },
            LinkAnchor::End => None,
        }
    }

    /// The identity native viewers key their hyperlink IDs by. See [`LinkIdentity`].
    pub fn identity(&self, anchor: Option<LinkAnchor>) -> Option<LinkIdentity<'_>> {
        match anchor? {
            LinkAnchor::Start(index) => self.links.get(index as usize).map(|link| LinkIdentity {
                id: link.id.as_deref().filter(|_| link.explicit_id),
                uri: link.uri.as_str(),
            }),
            LinkAnchor::End => None,
        }
    }

    pub fn output_osc8(&self, link_anchor: Option<LinkAnchor>) -> Option<String> {
        link_anchor.and_then(|link| match link {
            LinkAnchor::Start(index) => {
                let link = self.links.get(index as usize);

                let output = link.map(|link| {
                    let id = link
                        .id
                        .as_ref()
                        .map_or("".to_string(), |id| format!("id={}", id));
                    format!("\u{1b}]8;{};{}{}", id, link.uri, TERMINATOR)
                });

                if output.is_none() {
                    log::warn!(
                        "attempted to output osc8 link start, but id: {} was not found!",
                        index
                    );
                }

                output
            },
            LinkAnchor::End => Some(format!("\u{1b}]8;;{}", TERMINATOR)),
        })
    }

    #[cfg(test)]
    pub fn links(&self) -> &[Link] {
        &self.links
    }
}

impl Default for LinkHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "unit/link_handler_tests.rs"]
mod tests;
