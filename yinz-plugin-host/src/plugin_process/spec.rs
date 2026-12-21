//! A spec is consumed once, on the owning thread. Command recipes use public v1.
use super::*;
#[cfg(test)]
use crate::steel;
use std::{ffi::OsString, path::PathBuf};
use yinz_runtime::{builtins::BUILTIN_SDK_RUNNER_ARG, own_binary::VerifiedImage};
use yinz_steel::runner_client::{Initialization, Payload};

pub(crate) struct RunnerSpec {
    pub path: PathBuf,
    pub label: String,
    pub required: &'static [&'static str],
    pub recipe: Recipe,
}

pub(crate) enum Recipe {
    #[cfg(test)]
    Steel(steel::Spec),
    BuiltinSdk {
        tag: &'static str,
        server_environment: fn() -> std::env::VarsOs,
    },
    Command {
        server_environment: fn() -> std::env::VarsOs,
        env: BTreeMap<String, String>,
        program: PathBuf,
        args: Vec<OsString>,
        payload: Payload,
    },
}

pub(super) enum Module {
    #[cfg(test)]
    Steel(steel::Module),
    Command(Payload),
}
pub(super) enum Launch {
    #[cfg(test)]
    Steel(steel::Launch),
    Command {
        server_environment: fn() -> std::env::VarsOs,
        env: BTreeMap<String, String>,
        program: PathBuf,
        args: Vec<OsString>,
        root: PathBuf,
        image: Option<Arc<VerifiedImage>>,
    },
}

impl Recipe {
    pub(super) fn prepare(
        self,
        _path: &Path,
        env: &PluginEnv,
        worker: Option<&str>,
    ) -> Result<(Module, Launch, v::Role)> {
        let role = worker.map_or(v::Role::Parent, |name| {
            v::Role::Worker(v::Worker { name: name.into() })
        });
        let (module, launch) = match self {
            #[cfg(test)]
            Self::Steel(spec) => {
                let module = spec.prepare(_path, env)?;
                (
                    Module::Steel(module),
                    Launch::Steel(steel::Launch::resolve(env)?),
                )
            },
            Self::BuiltinSdk {
                tag,
                server_environment,
            } => {
                anyhow::ensure!(worker.is_none(), "builtin yinz:{tag} has no named workers");
                let verified =
                    || format!("builtin yinz:{tag} requires a verified server executable");
                let pin = env.worker_image.as_ref().with_context(verified)?;
                anyhow::ensure!(
                    pin.verified_image().with_context(verified)? || pin.is_test_companion(),
                    "{}",
                    verified()
                );
                let image = pin.image();
                let program = match &image {
                    Some(image) => image.checked_path().with_context(verified)?,
                    None => pin.path(),
                };
                Self::Command {
                    server_environment,
                    env: Default::default(),
                    program: program.to_owned(),
                    args: [BUILTIN_SDK_RUNNER_ARG.into(), tag.into()].into(),
                    payload: Payload {
                        root: env.plugin_own_data_dir.clone(),
                        entry: None,
                        runner: Value::String(v::BUILTIN_PERMISSION_CANCELLATION.into()),
                    },
                }
                .prepare_command(image)?
            },
            command @ Self::Command { .. } => command.prepare_command(None)?,
        };
        Ok((module, launch, role))
    }
    fn prepare_command(self, image: Option<Arc<VerifiedImage>>) -> Result<(Module, Launch)> {
        match self {
            #[cfg(test)]
            Self::Steel(_) => bail!("expected ordinary runner"),
            Self::BuiltinSdk { .. } => bail!("expected ordinary runner"),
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
                Ok((
                    Module::Command(payload),
                    Launch::Command {
                        server_environment,
                        env: overlay,
                        program,
                        args,
                        root,
                        image,
                    },
                ))
            },
        }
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
            #[cfg(test)]
            Self::Steel(launch) => launch.start(cancel, host, report),
            Self::Command {
                server_environment,
                env: overlay,
                program,
                args,
                root,
                image,
            } => {
                if let Some(image) = &image {
                    image
                        .checked_path()
                        .context("validate retained SDK executable")?;
                }
                Client::command(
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
                )
            },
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
            #[cfg(test)]
            Self::Steel(module) => module.initialize(worker, identity),
            Self::Command(payload) => worker.initialize(identity, payload),
        }
    }
}

/// Offline parent only. The client and its process group retire on every return.
pub fn probe_manifest(
    launch: yinz_plugin_authoring::manifest::Launch,
    runners: &yinz_config::config::PluginRunners,
    location: yinz_types::input::layout::RunPluginLocation,
    configuration: &BTreeMap<String, String>,
    cancel: Arc<AtomicBool>,
    report: &mut yinz_types::authoring::PluginCheckReport,
) -> Result<()> {
    use crate::runner_registry::{Input, RunnerRegistry};
    use yinz_config::plugin_manifest::ManifestLaunch;
    use yinz_plugin_authoring::manifest::{program, runner};
    let name = runner(&launch.manifest);
    let root = launch.root;
    let path = root.join("plugin.kdl");
    let input = match &launch.manifest.launch {
        ManifestLaunch::Exec(cmd) => Input::Exec {
            program: program(cmd).into(),
            args: cmd.args.iter().map(OsString::from).collect(),
            root,
            runner: serde_json::Value::Null,
        },
        ManifestLaunch::Configured { entrypoint, .. } => Input::Configured {
            entry: root.join(entrypoint),
            root,
            runner: serde_json::Value::Null,
        },
    };
    let spec =
        RunnerRegistry(runners.clone(), std::env::vars_os).resolve(name, &path, input, &[])?;
    let (module, command) = spec.recipe.prepare_command(None)?;
    #[cfg(not(test))]
    let Module::Command(payload) = module;
    #[cfg(test)]
    let payload = match module {
        Module::Command(payload) => payload,
        Module::Steel(_) => bail!("expected command payload"),
    };
    let identity = Initialization {
        plugin: v::Plugin {
            id: 1,
            location,
            generation: 1,
        },
        role: v::Role::Parent,
        server: v::ServerMetadata {
            binary: yinz_runtime::own_binary::server_binary()
                .context("resolve server binary")?
                .to_string_lossy()
                .into_owned(),
            session: None,
            incarnation: None,
        },
    };
    let cancellation = [cancel.clone(), cancel];
    let client = command.start(
        name,
        "1".into(),
        cancellation.clone(),
        |_, _, _| bail!("host commands are unavailable during handshake"),
        |_| Ok(()),
    )?;
    let ready = client.ready().context("missing Ready")?;
    let line = report
        .outline
        .first_mut()
        .context("missing runner declaration")?;
    line.text.push_str(&format!(
        " (protocol v{}, runner {:?}, version {:?}, capabilities {:?})",
        ready.version, ready.runner.name, ready.runner.version, ready.capabilities
    ));
    let expected = launch.manifest.pane.applies(configuration);
    for (required, capability) in [
        (expected, "render"),
        (!launch.manifest.workers.is_empty(), "workers"),
    ] {
        if required && !ready.capabilities.iter().any(|value| value == capability) {
            report
                .diagnostics
                .push(format!("manifest requires missing {capability} capability"));
        }
    }
    let pane = client.probe(
        identity,
        payload,
        serde_json::to_value(configuration)?,
        cancellation,
    )?;
    anyhow::ensure!(
        pane == expected,
        "Describe pane {pane} disagrees with manifest pane {expected}"
    );
    Ok(())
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

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "unit/builtin_sdk_launch.rs"]
mod builtin_sdk_launch_tests;
