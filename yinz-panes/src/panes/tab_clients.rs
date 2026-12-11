//! The clients connected to one tab, shared between the tab that owns the set and the pane
//! collections that read it.
//!
//! The tab adds and removes clients ([`TabClientSet`]); the tiled, floating and overlay
//! collections consult the set from their focus, insertion and render paths
//! ([`TabClientsView`]). Handing the collections the set as a parameter on every call would
//! change most of their public methods, so they hold a view instead. A view has no way to write,
//! and no method on either type returns a borrow or runs caller code while the set is borrowed,
//! so a borrow is never outstanding when the tab writes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use yinz_types::internal_ids::ClientId;

/// The tab's own handle on its connected clients: the only one that can change them.
pub struct TabClientSet {
    clients: Rc<RefCell<HashSet<ClientId>>>,
}

impl TabClientSet {
    pub fn new(initial: Option<ClientId>) -> Self {
        TabClientSet {
            clients: Rc::new(RefCell::new(initial.into_iter().collect())),
        }
    }

    /// A read-only handle on the same set, for a pane collection.
    pub fn view(&self) -> TabClientsView {
        TabClientsView {
            clients: self.clients.clone(),
        }
    }

    /// Returns whether the client was newly added.
    pub fn insert(&mut self, client_id: ClientId) -> bool {
        self.clients.borrow_mut().insert(client_id)
    }

    /// Returns whether the client was connected.
    pub fn remove(&mut self, client_id: &ClientId) -> bool {
        self.clients.borrow_mut().remove(client_id)
    }

    pub fn contains(&self, client_id: &ClientId) -> bool {
        self.clients.borrow().contains(client_id)
    }

    pub fn is_empty(&self) -> bool {
        self.clients.borrow().is_empty()
    }

    pub fn len(&self) -> usize {
        self.clients.borrow().len()
    }

    /// The client the set's iteration yields first; see [`TabClientsView::first`].
    pub fn first(&self) -> Option<ClientId> {
        self.clients.borrow().iter().next().copied()
    }

    /// The clients in the set's iteration order.
    pub fn to_vec(&self) -> Vec<ClientId> {
        self.clients.borrow().iter().copied().collect()
    }

    pub fn to_set(&self) -> HashSet<ClientId> {
        self.clients.borrow().clone()
    }
}

/// A pane collection's read-only handle on its tab's connected clients. Only the tab's
/// [`TabClientSet`] writes the set; this sees each change as soon as it is made. A clone is
/// another view of the same set, as every manager's copy of its `PaneManagerContext` holds.
#[derive(Clone)]
pub struct TabClientsView {
    clients: Rc<RefCell<HashSet<ClientId>>>,
}

impl TabClientsView {
    pub fn contains(&self, client_id: &ClientId) -> bool {
        self.clients.borrow().contains(client_id)
    }

    pub fn is_empty(&self) -> bool {
        self.clients.borrow().is_empty()
    }

    /// The client the set's iteration yields first. Which client that is carries no meaning
    /// beyond being the same one [`TabClientsView::to_vec`] would put first.
    pub fn first(&self) -> Option<ClientId> {
        self.clients.borrow().iter().next().copied()
    }

    /// The clients in the set's iteration order.
    pub fn to_vec(&self) -> Vec<ClientId> {
        self.clients.borrow().iter().copied().collect()
    }

    pub fn to_set(&self) -> HashSet<ClientId> {
        self.clients.borrow().clone()
    }

    /// A view of a private copy of the current clients, which no tab writes. For a scratch
    /// collection that tries out a layout without touching the real one.
    pub fn detached(&self) -> TabClientsView {
        TabClientsView {
            clients: Rc::new(RefCell::new(self.to_set())),
        }
    }

    /// A view of its own set, standing in for a tab in yinz-panes' tests.
    #[cfg(test)]
    pub(crate) fn for_test(clients: HashSet<ClientId>) -> TabClientsView {
        TabClientsView {
            clients: Rc::new(RefCell::new(clients)),
        }
    }

    /// Write the set directly, as the tab would, in yinz-panes' own tests. Not compiled outside
    /// them, so neither the tab nor production code can reach it.
    #[cfg(test)]
    pub(crate) fn write_for_test(&self) -> std::cell::RefMut<'_, HashSet<ClientId>> {
        self.clients.borrow_mut()
    }
}
