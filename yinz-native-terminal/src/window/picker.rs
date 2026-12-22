//! Unnamed CLI launches choose a destination before opening an attachment.
use super::*;
use crate::RemoteHooks;
use yinz_cli::session_picker::{Destination, Outcome, PickerKey, PickerRow, PickerState};
use yinz_cli::sessions::SessionListing;
use yinz_client::remote_failure::with_host_key_hint;
use yinz_client::remote_sessions::{self, Discovered, RemoteTarget};
use yinz_client::session_discovery::{self, Discovery};

/// Open an interactive CLI window, scoped to opts.remote or including remembered hosts.
pub fn run_session_picker(
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: TerminalArgs,
    opts: CliArgs,
    hosts: Vec<String>,
    hooks: RemoteHooks,
) -> Result<crate::Ended> {
    let validation = args
        .session_options()
        .map_or(Ok(()), |options| options.validate_native_overrides());
    run_with(
        paths,
        args,
        opts,
        None,
        Some(hooks.exit),
        Host::YinzCli,
        validation,
        Some((hosts, hooks)),
        |_| {},
    )
}

pub(super) enum Picker {
    ConnectingLocal(Receiver<Result<session::Connection>>),
    Loading {
        host: String,
        notice: String,
        results: Receiver<Result<Discovered>>,
        deadline: Instant,
        hooks: RemoteHooks,
    },
    Choosing {
        state: PickerState,
        mixed: Option<(Discovery, Vec<PickerRow>)>,
        hooks: RemoteHooks,
    },
}

impl Picker {
    pub(super) fn notice(&mut self) -> Notice<'_> {
        match self {
            Self::ConnectingLocal(_) => Notice::Text(
                "Connecting to a local session… Press Esc or close this window to cancel.",
            ),
            Self::Loading { notice, .. } => Notice::Text(notice),
            Self::Choosing { state, .. } => Notice::Picker(state),
        }
    }
}

impl App {
    pub(super) fn start_picker(&mut self, hosts: Vec<String>, hooks: RemoteHooks) -> Result<()> {
        let wake = self.wake_reader.clone();
        let env = self.inventory_env.clone();
        if let Some(host) = self.opts.remote.clone() {
            let attachment = self
                .attachment
                .clone()
                .context("remote discovery needs cancellation")?;
            let (tx, results) = mpsc::channel();
            let alias = host.clone();
            let deadline = Instant::now() + remote_sessions::CONNECT_BUDGET;
            self.picker_worker = Some(
                std::thread::Builder::new()
                    .name("native-session-discovery".into())
                    .spawn(move || {
                        let result = remote_sessions::discover(&alias, &attachment.cancelled, &env)
                            .map(remote_sessions::select_discovered)
                            .map_err(|error| with_host_key_hint(error, &alias));
                        if tx.send(result).is_ok() {
                            wake(REMOTE_WAKE);
                        }
                    })
                    .context("start native session discovery")?,
            );
            self.picker = Some(Picker::Loading {
                notice: format!("Connecting to {host}… Press Esc or close this window to cancel."),
                host,
                results,
                deadline,
                hooks,
            });
            return Ok(());
        }

        let mut local = session_discovery::local_rows(&self.paths)?;
        local.sort_by_key(|row| row.age);
        let mut running = local
            .iter()
            .filter(|row| row.listing == SessionListing::Running);
        let first = running.next();
        if hosts.is_empty() && running.next().is_none() {
            return self.pick_local(
                first
                    .and_then(|row| row.destination.clone())
                    .unwrap_or(Destination::StartFresh),
            );
        }
        if first.is_none() {
            local.insert(
                0,
                PickerRow {
                    label: "Local / Start a new session".into(),
                    destination: Some(Destination::StartFresh),
                    age: Duration::ZERO,
                    listing: SessionListing::Running,
                    current: false,
                    status: None,
                },
            );
        }
        let discovery = Discovery::start_notifying(
            hosts,
            move |host, cancelled| remote_sessions::discover(host, cancelled, &env),
            move || {
                wake(REMOTE_WAKE);
            },
        );
        self.picker = Some(Picker::Choosing {
            state: PickerState::new(discovery.rows(&local), "attach"),
            mixed: Some((discovery, local)),
            hooks,
        });
        Ok(())
    }

    pub(super) fn update_picker(&mut self) -> Result<()> {
        let Some(picker) = &mut self.picker else {
            return Ok(());
        };
        self.pacer.schedule();
        match picker {
            Picker::ConnectingLocal(results) => {
                // Mixed discovery may still have wakes queued.
                let connection = match results.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return Ok(()),
                    result => result.context("receive local session connection")??,
                };
                self.picker = None;
                if let Some(attachment) = &self.attachment
                    && !attachment.attach()
                {
                    self.cancelled = attachment.cancelled_status();
                    self.exit_requested = true;
                    return Ok(());
                }
                self.open_connection(Some(connection), Host::YinzCli)?;
                self.connection_geometry.first_frame_deadline =
                    Instant::now() + FIRST_FRAME_TIMEOUT;
                self.send(ClientToServerMsg::HostTerminalFocusChanged {
                    focused: self.focused,
                })?;
                if self.surfaces.is_some() {
                    self.publish_palette()?;
                }
                self.restore_title();
                Ok(())
            },
            Picker::Choosing { state, mixed, .. } => {
                if let Some((discovery, local)) = mixed
                    && discovery.update()
                {
                    state.replace_rows(discovery.rows(local));
                }
                Ok(())
            },
            Picker::Loading {
                host,
                results,
                deadline,
                hooks,
                ..
            } => {
                let (host, hooks, deadline) = (host.clone(), *hooks, *deadline);
                let result = results
                    .try_recv()
                    .context("receive remote session discovery")??;
                match result {
                    Discovered::Choose(rows) => {
                        self.picker = Some(Picker::Choosing {
                            state: PickerState::new(rows, "attach"),
                            mixed: None,
                            hooks,
                        });
                        Ok(())
                    },
                    Discovered::Only(name) => self.pick_remote(
                        host,
                        RemoteTarget::Attach(name.into_string()),
                        hooks,
                        deadline,
                    ),
                    Discovered::Empty => {
                        self.pick_remote(host, RemoteTarget::New(None), hooks, deadline)
                    },
                }
            },
        }
    }

    pub(super) fn picker_text(&mut self, text: &str) {
        if let Some(Picker::Choosing { state, .. }) = &mut self.picker {
            for c in text.chars().filter(|c| !c.is_control()) {
                state.handle(PickerKey::Char(c));
            }
            self.pacer.schedule();
        }
    }

    pub(super) fn picker_key(&mut self, key: &Key, exit: impl FnOnce()) -> Result<()> {
        let Some(Picker::Choosing { state, hooks, .. }) = &mut self.picker else {
            self.connecting_key(key, exit);
            return Ok(());
        };
        if let Key::Character(text) = key
            && !self.modifiers.control_key()
        {
            self.picker_text(text);
            return Ok(());
        }
        let Some(key) = picker_key(key, self.modifiers) else {
            return Ok(());
        };
        self.pacer.schedule();
        let hooks = *hooks;
        match state.handle(key) {
            Outcome::Continue => Ok(()),
            Outcome::Cancelled(_) | Outcome::Interrupted => {
                self.cancel_connecting(exit);
                Ok(())
            },
            Outcome::Picked(Destination::Remote { host, name }) => self.pick_remote(
                host,
                RemoteTarget::Attach(name.into_string()),
                hooks,
                Instant::now() + remote_sessions::CONNECT_BUDGET,
            ),
            Outcome::Picked(local) => self.pick_local(local),
        }
    }

    fn pick_local(&mut self, destination: Destination) -> Result<()> {
        let selected = match destination {
            Destination::Local(name) => Some((name, Duration::ZERO)),
            Destination::StartFresh => None,
            Destination::Remote { .. } => anyhow::bail!("expected a local session"),
        };
        let paths = self.paths.clone();
        let args = self.args.clone();
        let opts = self.opts.clone();
        let grid = self.switch_grid(None);
        let participation = self.local_participation(Host::YinzCli);
        let wake = self.wake_reader.clone();
        let attachment = self.attachment.clone();
        let previous = self.picker.take();
        let (tx, results) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("native-local-connect".into())
            .spawn(move || {
                // Dropping mixed discovery joins its workers.
                drop(previous);
                if attachment.is_some_and(|a| a.cancelled_status().is_some()) {
                    return;
                }
                let result = session::connect_listed(
                    &paths,
                    &args,
                    &opts,
                    grid,
                    None,
                    None,
                    participation,
                    selected.as_slice(),
                );
                if tx.send(result).is_ok() {
                    wake(REMOTE_WAKE);
                }
            })
            .context("start native local connection")?;
        self.picker_worker = Some(worker);
        self.picker = Some(Picker::ConnectingLocal(results));
        self.pacer.schedule();
        Ok(())
    }

    fn pick_remote(
        &mut self,
        host: String,
        target: RemoteTarget,
        hooks: RemoteHooks,
        deadline: Instant,
    ) -> Result<()> {
        self.picker = None;
        self.opts.remote = Some(host.clone());
        let attachment = self
            .attachment
            .clone()
            .context("remote connection needs cancellation")?;
        // A configuration reload replaces both of these together.
        let settings = crate::remote::RemoteSettings {
            env: (*self.inventory_env).clone(),
            transport: self.settings.remote_transport_or_default(),
        };
        let reattach = (hooks.reattach)(&self.paths, host.clone(), settings.clone());
        self.remote_updates = Some(Arc::new(std::sync::OnceLock::from(settings.clone())));
        let sockets = self.paths.socket_dir().to_owned();
        let alias = host.clone();
        let prepare = Box::new(move |cancelled: &std::sync::atomic::AtomicBool, _| {
            remote_sessions::prepare_remote(
                &sockets,
                &alias,
                target,
                &settings.env,
                deadline,
                cancelled,
            )
            .map_err(|error| with_host_key_hint(error, &alias))
        });
        self.picker_worker =
            Some(self.start_remote(host, prepare, attachment, None, Some(reattach))?);
        self.restore_title();
        Ok(())
    }
}

fn picker_key(key: &Key, modifiers: ModifiersState) -> Option<PickerKey> {
    Some(match key {
        Key::Named(NamedKey::ArrowUp) => PickerKey::Up,
        Key::Named(NamedKey::ArrowDown) => PickerKey::Down,
        Key::Named(NamedKey::PageUp) => PickerKey::PageUp,
        Key::Named(NamedKey::PageDown) => PickerKey::PageDown,
        Key::Named(NamedKey::Home) => PickerKey::Home,
        Key::Named(NamedKey::End) => PickerKey::End,
        Key::Named(NamedKey::Enter) => PickerKey::Enter,
        Key::Named(NamedKey::Backspace) => PickerKey::Backspace,
        Key::Named(NamedKey::Escape) => PickerKey::Escape,
        Key::Named(NamedKey::Tab) if modifiers.shift_key() => PickerKey::BackTab,
        Key::Named(NamedKey::Tab) => PickerKey::Tab,
        Key::Character(text) if modifiers.control_key() => match text.as_str() {
            "c" => PickerKey::Interrupt,
            "p" => PickerKey::Up,
            "n" => PickerKey::Down,
            _ => return None,
        },
        Key::Named(NamedKey::Space) => PickerKey::Char(' '),
        _ => return None,
    })
}
