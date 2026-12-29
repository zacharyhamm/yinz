//! A named listing belongs to the active reader, independently of inventory scans.
//! Only a local key after presentation can leave Prompt for Query. A retired worker
//! can publish only to its own channel, even if the server reuses the request ID.
use super::*;
use crate::window::{keyboard, Key, ModifiersState, NamedKey, Notice};
use std::sync::mpsc;
use yinz_cli::{session_picker::Destination as Pick, sessions::SessionListing};
use yinz_client::remote_sessions;

pub(super) struct Listing {
    pub(super) id: String,
    host: String,
    state: State,
}

enum State {
    Prompt { fits: bool, presented: bool },
    Query(mpsc::Receiver<Outcome>),
    Answer(Outcome),
}

impl Listing {
    fn loading(&self) -> Outcome {
        Self::reply(
            self.id.clone(),
            self.host.clone(),
            vec![Entry {
                destination: Destination::Remote(self.host.clone()),
                name: None,
                status: LOADING.into(),
                current: false,
                saved: false,
            }],
        )
        .map_err(|error| error.to_string())
    }

    fn reply(id: String, host: String, entries: Vec<Entry>) -> Result<ClientReply> {
        let reply = ClientReply::RemoteSessions { id, host, entries };
        serde_json::to_writer(Budget(LIMIT), &reply).context(TOO_LARGE)?;
        Ok(reply)
    }

    fn discover(
        id: String,
        host: String,
        cancelled: &AtomicBool,
        env: &EnvironmentVariables,
    ) -> Result<ClientReply> {
        let rows =
            remote_sessions::discover(&host, cancelled, env).context("List remote sessions")?;
        let mut entries = Vec::new();
        for row in rows {
            if row.listing == SessionListing::Running
                && let Some(Pick::Remote { host, name }) = row.destination
            {
                entries.push(Entry {
                    destination: Destination::Remote(host),
                    name: Some(name.to_string()),
                    status: "Running".into(),
                    current: false,
                    saved: false,
                });
            }
        }
        Self::reply(id, host, entries)
    }

    fn start(&mut self, shutdown: Arc<Shutdown>, env: Arc<EnvironmentVariables>) -> Result<()> {
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut state = lock(&shutdown.state);
            ensure!(!state.sealed, "Window is shutting down");
            state.listing = Some(cancelled.clone());
        }
        let (send, receive) = mpsc::channel();
        let id = self.id.clone();
        let host = self.host.clone();
        std::thread::Builder::new()
            .name("native-remote-listing".into())
            .spawn(move || {
                let result =
                    shutdown.run_ssh(&cancelled, || Self::discover(id, host, &cancelled, &env));
                let _ = send.send(result.map_err(|error| format!("{error:#}")));
            })
            .context("Start remote listing")?;
        self.state = State::Query(receive);
        Ok(())
    }
}

impl Requests {
    pub(super) fn cancel_listing(&mut self) {
        self.listing = None;
        if let Some(flag) = lock(&self.shutdown.state).listing.take() {
            flag.store(true, Ordering::Release);
            self.shutdown.drained.notify_all();
        }
    }

    pub(super) fn list_remote(&mut self, id: String, host: String) -> Outcome {
        if let Some(listing) = &mut self.listing
            && listing.id == id
            && listing.host == host
        {
            if let State::Query(receiver) = &listing.state {
                listing.state = State::Answer(match receiver.try_recv() {
                    Ok(reply) => reply,
                    Err(mpsc::TryRecvError::Empty) => return listing.loading(),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("Remote listing worker stopped".into())
                    },
                });
            }
            return match &listing.state {
                State::Answer(reply) => reply.clone(),
                _ => listing.loading(),
            };
        }
        self.cancel_listing();
        remote_sessions::validate_host(&host).map_err(|error| error.to_string())?;
        let listing = Listing {
            id,
            host,
            state: State::Prompt {
                fits: false,
                presented: false,
            },
        };
        let loading = listing.loading()?;
        self.listing = Some(listing);
        Ok(loading)
    }

    pub(super) fn listed(&self, host: &str, name: &str) -> bool {
        let Some(Listing {
            host: approved,
            state: State::Answer(reply),
            ..
        }) = &self.listing
        else {
            return false;
        };
        approved == host
            && matches!(reply, Ok(ClientReply::RemoteSessions { entries, .. })
            if entries.iter().any(|entry| entry.name.as_deref() == Some(name)))
    }

    pub(super) fn prompting(&self) -> bool {
        matches!(
            self.listing.as_ref().map(|l| &l.state),
            Some(State::Prompt { .. })
        )
    }

    pub(in crate::window) fn reset_prompt_frame(&mut self) {
        if let Some(Listing {
            state: State::Prompt { fits, .. },
            ..
        }) = &mut self.listing
        {
            *fits = false;
        }
    }

    pub(in crate::window) fn ssh_prompt(&mut self) -> Option<Notice<'_>> {
        let Listing {
            host,
            state: State::Prompt { fits, .. },
            ..
        } = self.listing.as_mut()?
        else {
            return None;
        };
        Some(Notice::Ssh(host, fits))
    }

    pub(in crate::window) fn prompt_presented(&mut self, visible: bool) {
        if let Some(Listing {
            state: State::Prompt { fits, presented },
            ..
        }) = &mut self.listing
        {
            *presented = visible && *fits;
        }
    }
}

impl App {
    pub(in crate::window) fn ssh_prompt_key(
        &mut self,
        press: &keyboard::Press,
        repeat: bool,
        now: std::time::Instant,
    ) -> bool {
        if !self.pane_ready() || self.awaiting_transition() || self.lost.borrow().is_some() {
            return false;
        }
        let approve = press.logical == Key::Named(NamedKey::Enter)
            && press.modifiers == (ModifiersState::CONTROL | ModifiersState::SHIFT);
        if !approve && press.logical != Key::Named(NamedKey::Escape) {
            return false;
        }
        // The contact warning takes precedence over the prompt, including Esc.
        if self.drawn_contact.is_some() || self.contact_overlay(now).is_some() {
            return false;
        }
        let Some(
            listing @ Listing {
                state: State::Prompt { .. },
                ..
            },
        ) = &mut self.requests.listing
        else {
            return false;
        };
        if repeat || !self.focused {
            return true;
        }
        if approve {
            if !matches!(
                listing.state,
                State::Prompt {
                    presented: true,
                    ..
                }
            ) {
                return true;
            }
            if let Err(error) =
                listing.start(self.requests.shutdown.clone(), self.inventory_env.clone())
            {
                listing.state = State::Answer(Err(format!("{error:#}")));
            }
        } else {
            listing.state = State::Answer(Err("SSH connection refused in this window".into()));
        }
        self.pacer.schedule();
        true
    }
}
