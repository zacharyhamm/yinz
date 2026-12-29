use anyhow::{Context, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex,
};
use yinz_cli::{session_picker::PickerRow, sessions::SessionListing};
use yinz_runtime::RuntimePaths;
use yinz_types::session_destination::{Destination, Entry, Inventory, LOADING, NO_SESSIONS};

pub const MAX_CONCURRENT_HOSTS: usize = 4;

pub fn source_alias(host: &str) -> Option<Destination> {
    yinz_process::ssh::validate_ssh_host(host)
        .ok()
        .map(|()| Destination::Remote(host.to_owned()))
}

pub fn remembered_hosts(paths: &RuntimePaths, machine: &Destination) -> Vec<String> {
    let mut hosts = yinz_runtime::remote_hosts::load(paths.cache_dir()).unwrap_or_else(|error| {
        log::warn!("read remembered SSH hosts: {error:#}");
        Vec::new()
    });
    if let Destination::Remote(host) = machine {
        hosts.push(host.clone());
    }
    hosts.retain(|host| yinz_process::ssh::validate_ssh_host(host).is_ok());
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Recheck the client's own host list when acting on a choice sent by a server.
pub fn check_remote(paths: &RuntimePaths, current: &Destination, host: &str) -> Result<()> {
    anyhow::ensure!(
        remembered_hosts(paths, current)
            .iter()
            .any(|known| known == host),
        "SSH host {host:?} is not remembered by this client"
    );
    Ok(())
}

pub fn local_rows(paths: &RuntimePaths) -> Result<Vec<PickerRow>> {
    Ok(yinz_cli::sessions::collect_sessions(paths, false)
        .map_err(|kind| {
            anyhow::Error::from(std::io::Error::from(kind)).context(
                yinz_cli::sessions::session_listing_error_message(paths, kind),
            )
        })?
        .into_iter()
        .map(|(name, age, listing)| PickerRow {
            label: format!("Local / {name}"),
            destination: Some(yinz_cli::session_picker::Destination::Local(name)),
            age,
            listing,
            current: false,
            status: None,
        })
        .collect())
}

pub struct Discovery {
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    workers: Vec<std::thread::JoinHandle<()>>,
    replies: std::sync::mpsc::Receiver<(usize, Vec<PickerRow>)>,
    hosts: Vec<Vec<PickerRow>>,
}

fn host_status(host: &str, status: &str) -> Vec<PickerRow> {
    vec![PickerRow {
        label: host.to_owned(),
        destination: None,
        status: Some(status.to_owned()),
        age: std::time::Duration::ZERO,
        listing: yinz_cli::sessions::SessionListing::Denied,
        current: false,
    }]
}

impl Discovery {
    /// Discover over the same SSH environment the attach that follows will use.
    pub fn start(hosts: Vec<String>, env: yinz_types::envs::EnvironmentVariables) -> Self {
        Self::start_with(hosts, move |host, cancelled| {
            crate::remote_sessions::discover(host, cancelled, &env)
        })
    }

    pub fn start_with(
        hosts: Vec<String>,
        query: impl Fn(&str, &std::sync::atomic::AtomicBool) -> anyhow::Result<Vec<PickerRow>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self::start_notifying(hosts, query, || {})
    }

    /// Wake a graphical picker after each host publishes its result.
    pub fn start_notifying(
        hosts: Vec<String>,
        query: impl Fn(&str, &AtomicBool) -> Result<Vec<PickerRow>> + Send + Sync + 'static,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let mut discovery = Self::empty(&hosts, Default::default());
        if let Err(error) = discovery.spawn(hosts, query, |_| Ok(()), notify) {
            log::error!("start session discovery: {error:#}");
            discovery.stop();
            discovery.replies = mpsc::channel().1;
            for rows in &mut discovery.hosts {
                rows[0].status = Some("discovery failed to start".into());
            }
        }
        discovery
    }

    fn empty(hosts: &[String], cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cancelled,
            workers: Vec::with_capacity(hosts.len().min(MAX_CONCURRENT_HOSTS)),
            replies: mpsc::channel().1,
            hosts: hosts
                .iter()
                .map(|host| host_status(host, LOADING))
                .collect(),
        }
    }

    /// Inventory uses the same bounded fan-out as the picker, but only offers running sessions.
    pub fn inventory_with(
        paths: &RuntimePaths,
        machine: &Destination,
        cancelled: Arc<AtomicBool>,
        query: impl Fn(&str, &AtomicBool) -> Result<Vec<PickerRow>> + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::inventory_start(paths, machine, cancelled, query, |_| Ok(()))
    }

    #[cfg(feature = "attachment-test-support")]
    pub fn inventory_with_start_hook(
        paths: &RuntimePaths,
        machine: &Destination,
        cancelled: Arc<AtomicBool>,
        query: impl Fn(&str, &AtomicBool) -> Result<Vec<PickerRow>> + Send + Sync + 'static,
        before_spawn: impl Fn(usize) -> std::io::Result<()>,
    ) -> Result<Self> {
        Self::inventory_start(paths, machine, cancelled, query, before_spawn)
    }

    fn inventory_start(
        paths: &RuntimePaths,
        machine: &Destination,
        cancelled: Arc<AtomicBool>,
        query: impl Fn(&str, &AtomicBool) -> Result<Vec<PickerRow>> + Send + Sync + 'static,
        before_spawn: impl Fn(usize) -> std::io::Result<()>,
    ) -> Result<Self> {
        let mut hosts = remembered_hosts(paths, machine);
        hosts.insert(0, String::new());
        let mut discovery = Self::empty(&hosts, cancelled);
        discovery.spawn(
            hosts,
            move |host, stop| {
                let mut rows = query(host, stop)?;
                let unavailable = rows.iter().any(|row| {
                    matches!(
                        row.listing,
                        SessionListing::Unresponsive | SessionListing::Denied
                    )
                });
                rows.retain(|row| row.listing == SessionListing::Running);
                if rows.is_empty() && unavailable {
                    Ok(host_status(
                        host,
                        "sessions are unresponsive or inaccessible",
                    ))
                } else {
                    Ok(rows)
                }
            },
            before_spawn,
            || {},
        )?;
        Ok(discovery)
    }

    fn spawn(
        &mut self,
        hosts: Vec<String>,
        query: impl Fn(&str, &AtomicBool) -> Result<Vec<PickerRow>> + Send + Sync + 'static,
        before_spawn: impl Fn(usize) -> std::io::Result<()>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<()> {
        let notify = Arc::new(notify);
        let query = Arc::new(query);
        let (send, replies) = mpsc::channel();
        self.replies = replies;
        let count = hosts.len().min(MAX_CONCURRENT_HOSTS);
        let pending = Arc::new(Mutex::new(hosts.into_iter().enumerate()));
        for index in 0..count {
            before_spawn(index).context("start discovery worker")?;
            let query = query.clone();
            let notify = notify.clone();
            let pending = pending.clone();
            let cancelled = self.cancelled.clone();
            let send = send.clone();
            let worker = std::thread::Builder::new()
                .name("session-discovery".into())
                .spawn(move || loop {
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let next = pending.lock().unwrap_or_else(|e| e.into_inner()).next();
                    let Some((index, host)) = next else {
                        break;
                    };
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        query(&host, &cancelled)
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("discovery query panicked")));
                    let rows = match result {
                        Ok(rows) if rows.is_empty() => host_status(&host, NO_SESSIONS),
                        Ok(rows) => rows,
                        Err(error) if host.is_empty() => {
                            log::warn!("local session discovery: {error:#}");
                            host_status(
                                &host,
                                &format!(
                                    "could not scan local session sockets: {}",
                                    error.root_cause()
                                ),
                            )
                        },
                        Err(error) => {
                            log::warn!("remote session discovery on {host}: {error:#}");
                            if let Some(limit) =
                                error.downcast_ref::<yinz_process::ssh::ResponseTooLarge>()
                            {
                                host_status(&host, &limit.to_string())
                            } else {
                                host_status(&host, "discovery failed; check SSH and Yinz versions")
                            }
                        },
                    };
                    if send.send((index, rows)).is_err() {
                        break;
                    }
                    notify();
                })
                .context("spawn session discovery worker")?;
            self.workers.push(worker);
        }
        Ok(())
    }

    /// Wait on a coordinator thread until more rows arrive or all workers finish.
    pub fn wait_update(&mut self) -> bool {
        let Ok((index, rows)) = self.replies.recv() else {
            return false;
        };
        self.hosts[index] = rows;
        self.update();
        true
    }

    pub fn inventory(&self, current_machine: Destination) -> Inventory {
        use yinz_cli::session_picker::Destination as Pick;
        let entries = self
            .hosts
            .iter()
            .flatten()
            .filter_map(|row| {
                let (destination, name) = match &row.destination {
                    Some(Pick::StartFresh) => return None,
                    Some(Pick::Local(name)) => (Destination::Local, Some(name.to_string())),
                    Some(Pick::Remote { host, name }) => {
                        (Destination::Remote(host.clone()), Some(name.to_string()))
                    },
                    None if row.label.is_empty() => (Destination::Local, None),
                    None => (Destination::Remote(row.label.clone()), None),
                };
                Some(Entry {
                    destination,
                    name,
                    current: false,
                    saved: false,
                    status: row.status.clone().unwrap_or_else(|| "Running".into()),
                })
            })
            .collect();
        Inventory {
            current_machine,
            bookmarks: Vec::new(),
            current_server_only: false,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
            entries,
        }
    }

    pub fn update(&mut self) -> bool {
        let mut changed = false;
        for (index, rows) in self.replies.try_iter() {
            self.hosts[index] = rows;
            changed = true;
        }
        changed
    }

    pub fn rows(&self, local: &[PickerRow]) -> Vec<PickerRow> {
        local
            .iter()
            .chain(self.hosts.iter().flatten())
            .cloned()
            .collect()
    }
}

impl Discovery {
    fn stop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        for worker in self.workers.drain(..) {
            if worker.join().is_err() {
                log::error!("remote discovery worker panicked");
            }
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop();
    }
}
