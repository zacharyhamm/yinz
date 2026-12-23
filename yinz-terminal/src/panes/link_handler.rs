use super::LinkAnchor;
use std::collections::{HashMap, HashSet};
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
    /// Whether more than the pane that detected this URL may link to it.
    #[serde(skip)]
    shared: bool,
    /// Whether this entry has been given to another URL.
    #[serde(skip)]
    reused: bool,
}

/// The table's entries for the URLs detected in one pane. A URL that is printed over several
/// renders is another one in each of them, so an entry the pane no longer shows takes a later URL.
///
/// Cells outside the viewport can keep an index whose entry was reused: they are only shown after
/// their links have been detected again.
#[derive(Debug, Default)]
pub(crate) struct DetectedLinks {
    /// Entries only this pane links to.
    owned: HashSet<u32>,
    /// Those no cell in the pane's viewport refers to.
    unused: Vec<u32>,
    searched: bool,
}

impl DetectedLinks {
    /// Look for unused entries again, at most once until the next call.
    pub(crate) fn start_render(&mut self) {
        self.searched = false;
    }

    /// Whether `index` belongs to this pane, which now uses it.
    fn use_again(&mut self, index: u32) -> bool {
        if let Some(at) = self.unused.iter().position(|unused| *unused == index) {
            self.unused.swap_remove(at);
            self.owned.insert(index);
        }
        self.owned.contains(&index)
    }

    fn find_unused(&mut self, shown: impl FnOnce() -> HashSet<u32>) {
        if self.unused.is_empty() && !self.owned.is_empty() && !self.searched {
            self.searched = true;
            let shown = shown();
            let unused = &mut self.unused;
            self.owned.retain(|index| {
                let is_shown = shown.contains(index);
                if !is_shown {
                    unused.push(*index);
                }
                is_shown
            });
        }
    }
}

impl Link {
    /// Whether this is a URL found in a pane's text, rather than a link a program set.
    fn is_detected(&self) -> bool {
        self.id.is_some() && !self.explicit_id
    }

    fn detected(index: usize, uri: String) -> Self {
        Self {
            id: Some(index.to_string()),
            uri,
            explicit_id: false,
            shared: false,
            reused: false,
        }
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
                LinkAnchor::Start(index) => {
                    merged.links[index as usize].shared = true;
                    indices.push(index)
                },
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
                    shared: false,
                    reused: false,
                })
            })
        } else {
            // there is no link, so consider it a link end
            Some(LinkAnchor::End)
        }
    }

    /// The link for a URL found in a pane's text.
    pub fn link_to_detected_url(&mut self, url: String) -> LinkAnchor {
        self.insert_link(Link::detected(self.links.len(), url))
    }

    /// Like [`Self::link_to_detected_url`], for the pane that keeps `detected`. An entry the pane
    /// has stopped showing is reused before one is added. `shown` returns every index that the
    /// pane's viewport refers to, or is about to.
    pub(crate) fn link_to_url_in_pane(
        &mut self,
        url: String,
        detected: &mut DetectedLinks,
        shown: impl FnOnce() -> HashSet<u32>,
    ) -> LinkAnchor {
        let known = self.links.len();
        let link = Link::detected(known, url);
        if let Some(index) = self.index_of(&link) {
            if !detected.use_again(index) {
                self.links[index as usize].shared = true;
            }
            return LinkAnchor::Start(index);
        }
        detected.find_unused(shown);
        // Another pane may have linked to an unused entry, which then has to stay as it is.
        detected
            .unused
            .retain(|index| !self.links[*index as usize].shared);
        if let Some(&index) = detected.unused.last() {
            if !self.reuse(index, link.uri) {
                return LinkAnchor::End;
            }
            detected.unused.pop();
            detected.owned.insert(index);
            return LinkAnchor::Start(index);
        }
        let anchor = self.insert_link(link);
        if let LinkAnchor::Start(index) = anchor {
            detected.owned.insert(index);
        }
        anchor
    }

    /// Give the entry of a detected URL to another one, if the table has room for it.
    fn reuse(&mut self, index: u32, mut url: String) -> bool {
        url.shrink_to_fit();
        let link = &self.links[index as usize];
        let link_bytes = self.link_bytes - link.uri.capacity() + url.capacity();
        if link_bytes > MAX_LINK_BYTES {
            return false;
        }
        let hash = self.hasher.hash_one(link.key());
        if self.by_hash.get(&hash) == Some(&index) {
            self.by_hash.remove(&hash);
        }
        let link = &mut self.links[index as usize];
        link.uri = url;
        link.reused = true;
        self.link_bytes = link_bytes;
        self.by_hash.insert(self.hasher.hash_one(link.key()), index);
        true
    }

    /// Whether a cell that was not shown since may refer to an earlier URL of the entry at `index`.
    pub(crate) fn is_reused(&self, index: u32) -> bool {
        self.links
            .get(index as usize)
            .is_some_and(|link| link.reused)
    }

    /// Whether the link at `index` is a URL found in a pane's text.
    pub(crate) fn is_detected(&self, index: u32) -> bool {
        self.links
            .get(index as usize)
            .is_some_and(Link::is_detected)
    }

    /// Tell the links a program set from detected URLs in a table whose server did not record it.
    /// `shown` is the text of the cells that refer to each index.
    pub(crate) fn restore_explicit_ids(
        &mut self,
        unmarked: &[usize],
        shown: &HashMap<u32, String>,
        is_open: impl Fn(u32) -> bool,
    ) {
        for &index in unmarked {
            let Some(link) = self.links.get_mut(index) else {
                continue;
            };
            let Some(id) = link.id.as_deref() else {
                continue;
            };
            // Such a server numbered detected URLs. The number was the index until the table
            // was merged into another one.
            let is_numbered = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
            let is_detected = is_numbered
                && !is_open(index as u32)
                && shown.get(&(index as u32)).is_none_or(|text| {
                    *text == link.uri
                        || (id == index.to_string() && shows_part_of_url(text, &link.uri))
                });
            link.explicit_id = !is_detected;
        }
    }

    fn index_of(&self, link: &Link) -> Option<u32> {
        let index = *self.by_hash.get(&self.hasher.hash_one(link.key()))?;
        let known = self.links.get(index as usize)?;
        (known.key() == link.key()).then_some(index)
    }

    /// The table's entry for `link`, adding it if there is none.
    fn insert_link(&mut self, mut link: Link) -> LinkAnchor {
        if let Some(index) = self.index_of(&link) {
            return LinkAnchor::Start(index);
        }
        let hash = self.hasher.hash_one(link.key());
        link.uri.shrink_to_fit();
        let link_bytes = link.uri.capacity() + link.id.as_ref().map_or(0, String::capacity);
        // ponytail: stop adding links at either cap; reclaim through cell ownership if needed.
        // Only a detected URL's index is ever reused, by the one pane that refers to it. Another
        // pane or a scrollback cell may still reference any other.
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

/// Whether `text` is what an overwritten URL can leave of itself: its scheme and, in order, some
/// of the characters after it.
fn shows_part_of_url(text: &str, url: &str) -> bool {
    let mut rest = url.chars();
    url.find(':')
        .is_some_and(|colon| text.starts_with(&url[..=colon]))
        && text.chars().all(|c| rest.any(|r| r == c))
}

impl Default for LinkHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "unit/link_handler_tests.rs"]
mod tests;
