//! Steel source resolution, executable provenance and optional extensions.
pub(crate) mod agent_provider;
pub(crate) mod authoring;
pub(crate) mod preparation;
pub(crate) mod repl;
mod workers;
use crate::plugin_map::PluginEnv;
use crate::plugin_process::{PluginProcess, Recipe, RunnerSpec};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use yinz_runtime::errors::prelude::*;
use yinz_steel::runner_client::{
    Actor, Client, EvalError, Group, Initialization, Outcome, SteelLaunch,
};
pub(crate) use yinz_steel::worker::confine_process;
use yinz_steel::worker::{Launch as Origin, SourceParams};

#[doc(hidden)]
pub fn dispatch_steel_worker() -> Option<Result<()>> {
    (std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(yinz_steel::worker::ARG)))
        .then(yinz_steel::worker::run_worker)
}

pub(crate) fn source_root(
    path: &Path,
    repository_root: Option<&Path>,
) -> Result<yinz_steel::modules::SourceRoot> {
    yinz_steel::modules::SourceRoot::file(path, repository_root)
}

#[cfg(test)]
impl PluginProcess {
    pub(crate) fn new(
        source: &str,
        path: &Path,
        env: PluginEnv,
        client_cancel: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::start(spec(source.into(), path), env, client_cancel)
    }
}

pub(crate) struct Spec {
    source: Arc<str>,
    #[cfg(test)]
    pub(crate) serial: Option<usize>,
}

#[cfg(test)]
impl Spec {
    pub(crate) fn observation(&self) -> (Option<usize>, std::sync::Weak<str>) {
        (self.serial, Arc::downgrade(&self.source))
    }
}

pub(crate) fn spec(source: Arc<str>, path: &Path) -> RunnerSpec {
    RunnerSpec {
        path: path.to_owned(),
        label: "steel".into(),
        required: &[],
        reserved_pipe: Some(PluginProcess::repl_pipe),
        recipe: Recipe::Steel(Spec {
            source,
            #[cfg(test)]
            serial: None,
        }),
    }
}

pub(crate) struct Module {
    source: Arc<str>,
    source_path: PathBuf,
    sources: SourceParams,
}

impl Spec {
    pub(crate) fn prepare(self, path: &Path, env: &PluginEnv) -> Result<Module> {
        let source_path = env
            .resolved_source_path
            .clone()
            .unwrap_or_else(|| path.to_owned());
        let mut location = env.plugin_config.location.clone();
        if let yinz_types::input::layout::RunPluginLocation::Git(repository) = &mut location
            && let Some(commit) = &env.plugin_config.installed_commit
            && !repository.is_local()
        {
            repository.revision = Some(yinz_types::input::git_plugin::GitRevision::Commit(
                commit.clone(),
            ));
        }
        // The session generation registry is local to the host process.
        let sources = SourceParams {
            entry: std::path::absolute(yinz_runtime::builtin_generation::source_path(
                &source_path,
            )?)
            .context("absolute plugin entry")?,
            repository_root: env
                .plugin_config
                .repository_root
                .as_deref()
                .map(yinz_runtime::builtin_generation::source_path)
                .transpose()?,
            location,
        };

        Ok(Module {
            source: self.source,
            source_path,
            sources,
        })
    }
}
impl Module {
    pub(crate) fn initialize(
        self,
        worker: &mut Group<'_>,
        identity: Initialization,
    ) -> Result<Outcome<(), EvalError>> {
        Ok(worker
            .steel()?
            .initialize(identity, &self.source, &self.source_path, self.sources)?
            .map(|_| ()))
    }
}

pub(crate) enum Launch {
    Server {
        binary: PathBuf,
        pin: Option<Arc<crate::plugin_authoring::worker::PinnedExecutable>>,
    },
    #[cfg(test)]
    Reduced,
    #[cfg(test)]
    Owned(PathBuf),
    #[cfg(test)]
    Historical(PathBuf),
}
impl Launch {
    pub(crate) fn resolve(env: &PluginEnv) -> Result<Self> {
        let resolve = || -> Result<std::path::PathBuf> {
            if let Some(pin) = &env.worker_image {
                return Ok(pin.path().to_owned());
            }
            crate::plugin_authoring::worker::server_executable()
        };
        #[cfg(test)]
        let binary = match env.steel_fixture.as_ref().or(env.strict_peer.as_ref()) {
            Some(path) => path.clone(),
            None => resolve()?,
        };
        #[cfg(not(test))]
        let binary = resolve()?;

        #[cfg(test)]
        {
            if env.reduced_steel {
                return Ok(Self::Reduced);
            }
            if env.owned_steel {
                return Ok(Self::Owned(binary));
            }
            if env.steel_fixture.is_some() {
                return Ok(Self::Historical(binary));
            }
            if env.strict_peer.is_some() {
                return Ok(Self::Server { binary, pin: None });
            }
        }
        Ok(Self::Server {
            binary,
            pin: env.worker_image.clone(),
        })
    }

    fn prepare(&self) -> Result<SteelLaunch> {
        let (binary, pin) = match self {
            Self::Server { binary, pin } => (binary, pin),
            #[cfg(test)]
            _ => bail!("expected a server launch"),
        };
        let origin = match pin.as_ref().and_then(|pin| pin.image()) {
            Some(image) => Origin::VerifiedImage(image),
            None => Origin::Strict(binary),
        };
        SteelLaunch::prepare(origin)
    }

    pub(crate) fn start(
        self,
        cancel: [Arc<AtomicBool>; 2],
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        report: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Client> {
        #[cfg(test)]
        use yinz_steel::worker::WorkerRuntime;
        let runtime = match self {
            #[cfg(test)]
            Self::Reduced => WorkerRuntime::reduced_test(true, host, report),
            #[cfg(test)]
            Self::Owned(binary) => WorkerRuntime::owned_test(&binary, host, report),
            #[cfg(test)]
            Self::Historical(binary) => {
                WorkerRuntime::historical_with_stderr(&binary, host, report)
            },
            Self::Server { .. } => self.prepare()?.start(cancel, host, report),
        }?;
        Ok(Client::steel(runtime))
    }
}

#[cfg(test)]
#[path = "unit/launch.rs"]
pub(crate) mod launch_tests;
