//! A spec is consumed once, on the owning thread. Commands cannot carry a Steel image.
use super::*;
use crate::steel;
use std::{ffi::OsString, path::PathBuf};
use yinz_steel::runner_client::{Initialization, Payload};

pub(crate) type ReservedPipe = fn(
    &mut PluginProcess,
    &PipeMessage,
    Option<&crate::pipes::ReplDelivery>,
) -> Result<Option<bool>>;

pub(crate) struct RunnerSpec {
    pub path: PathBuf,
    pub label: String,
    pub reserved_pipe: Option<ReservedPipe>,
    pub required: &'static [&'static str],
    pub recipe: Recipe,
}

pub(crate) enum Recipe {
    Steel(steel::Spec),
    Command {
        server_environment: fn() -> std::env::VarsOs,
        env: BTreeMap<String, String>,
        program: PathBuf,
        args: Vec<OsString>,
        payload: Payload,
    },
}

pub(super) enum Module {
    Steel(steel::Module),
    Command(Payload),
}
pub(super) enum Launch {
    Steel(steel::Launch),
    Command {
        server_environment: fn() -> std::env::VarsOs,
        env: BTreeMap<String, String>,
        program: PathBuf,
        args: Vec<OsString>,
        root: PathBuf,
    },
}

impl Recipe {
    pub(super) fn prepare(
        self,
        path: &Path,
        env: &PluginEnv,
        worker: Option<&str>,
    ) -> Result<(Module, Launch, v::Role)> {
        let role = worker.map_or(v::Role::Parent, |name| {
            v::Role::Worker(v::Worker { name: name.into() })
        });
        let (module, launch) = match self {
            Self::Steel(spec) => {
                let module = spec.prepare(path, env)?;
                (
                    Module::Steel(module),
                    Launch::Steel(steel::Launch::resolve(env)?),
                )
            },
            Self::Command {
                server_environment,
                env: overlay,
                program,
                args,
                payload,
            } => {
                anyhow::ensure!(
                    payload.root.is_absolute()
                        && payload.entry.as_ref().is_none_or(|p| p.is_absolute()),
                    "expected absolute runner paths"
                );
                let root = payload.root.clone();
                (
                    Module::Command(payload),
                    Launch::Command {
                        server_environment,
                        env: overlay,
                        program,
                        args,
                        root,
                    },
                )
            },
        };
        Ok((module, launch, role))
    }
}
impl Launch {
    pub(super) fn start(
        self,
        label: &str,
        id: String,
        cancel: [Arc<AtomicBool>; 2],
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        report: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Client> {
        match self {
            Self::Steel(launch) => launch.start(cancel, host, report),
            Self::Command {
                server_environment,
                env: overlay,
                program,
                args,
                root,
            } => Client::command(
                yinz_steel::runner_client::CommandLaunch {
                    program: &program,
                    args: &args,
                    root: &root,
                    label,
                    id,
                    overlay,
                    inherited: server_environment().collect(),
                },
                cancel,
                host,
                report,
            ),
        }
    }
}
impl Module {
    pub(super) fn initialize(
        self,
        worker: &mut Group<'_>,
        identity: Initialization,
    ) -> Result<Outcome<(), EvalError>> {
        match self {
            Self::Steel(module) => module.initialize(worker, identity),
            Self::Command(payload) => worker.initialize(identity, payload),
        }
    }
}

#[cfg(test)]
impl RunnerSpec {
    pub(crate) fn inspect_steel(
        self,
        env: &PluginEnv,
        worker: Option<&str>,
        pin: &Arc<crate::plugin_authoring::worker::PinnedExecutable>,
    ) -> v::Role {
        let (_, Launch::Steel(launch), role) =
            self.recipe.prepare(&self.path, env, worker).unwrap()
        else {
            panic!("expected Steel")
        };
        crate::steel::launch_tests::check(&launch, Some(pin));
        role
    }
}
