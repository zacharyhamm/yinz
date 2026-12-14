//! Offline manifest selection and analysis. No runner or build is executed here.
use crate::authoring::{is_script_plugin, resolve_plugin_file};
use anyhow::{bail, Context, Result};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};
use yinz_config::{config::PluginRunners, plugin_manifest::*, plugins::ManifestSelection};
use yinz_types::{
    authoring::{OutlineEntry, OutlineKind, PluginCheckReport},
    input::plugins::{plugin_entry, PluginEntry, PluginsConfigError, MANIFEST_NAME},
};

pub fn explicit(path: &Path) -> bool {
    plugin_entry(path) == PluginEntry::Manifest
}

/// Only absence permits implicit Scheme fallback. Do not follow the final leaf.
pub fn managed(dir: &Path, name: &str, guard_links: bool) -> Result<PathBuf> {
    let scheme = resolve_plugin_file(dir, name).map_err(anyhow::Error::msg)?;
    let target = dir.join(name.trim());
    if is_script_plugin(&target) {
        return Ok(scheme);
    }
    let candidate = if explicit(&target) {
        file(&target)?
    } else {
        let candidate = target.join(MANIFEST_NAME);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => candidate,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(scheme)
            },
            Err(e) => return Err(e).with_context(|| format!("inspect {}", candidate.display())),
        }
    };
    // Only selected manifests need the ancestor guard. Scheme operations
    // retain their own checks on the source and its immediate parent.
    if guard_links {
        let parent = candidate.parent().context("missing manifest parent")?;
        let mut folders = parent
            .ancestors()
            .take_while(|folder| folder.starts_with(dir))
            .collect::<Vec<_>>();
        while let Some(folder) = folders.pop() {
            if folder.is_symlink() {
                bail!(
                    "{} is a symlink; refusing to check or write through it",
                    folder.display()
                )
            }
        }
    }
    Ok(candidate)
}

pub fn file(path: &Path) -> Result<PathBuf> {
    // Classify the declared leaf before directory expansion, just like file: URLs.
    let kind = plugin_entry(path);
    if kind == PluginEntry::Lua {
        bail!(PluginsConfigError::UnsupportedLuaPlugin(
            path.display().to_string()
        ));
    }
    // A directory can itself be called plugin.kdl. Never follow a link
    // with that name to decide whether it is a directory.
    let directory = if kind == PluginEntry::Manifest {
        fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
    } else {
        path.is_dir()
    };
    Ok(if directory {
        path.join(MANIFEST_NAME)
    } else {
        path.to_owned()
    })
}

pub fn runner(manifest: &PluginManifest) -> &str {
    match &manifest.launch {
        ManifestLaunch::Exec(_) => "exec",
        ManifestLaunch::Configured { runner, .. } => runner,
    }
}

pub fn declaration(path: &Path, pin: Option<&Path>) -> Result<String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let (file, _) = inspect_manifest(path, pin, None, false, |_, _| {})
            .with_context(|| format!("read {}", path.display()))?;
        Ok(runner(&file.manifest).into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (path, pin);
        bail!("manifest plugins are unsupported on this platform")
    }
}

/// File errors already display the selection and the complete nested diagnostic.
pub fn file_diagnostic(error: &anyhow::Error) -> Option<String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        error
            .downcast_ref::<ManifestFileError>()
            .map(ToString::to_string)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = error;
        None
    }
}

fn refusal(operation: &str, name: &str, alias: Option<&str>) -> String {
    let alternative = match operation {
        "format" => "use the runner's formatter",
        "test" => "use the runner's unit test command",
        _ => "edit the plugin source or plugin.kdl directly",
    };
    let guidance = match alias {
        Some(alias) => format!(
            " in a local development checkout, then run yinz plugins check {alias:?} with the same configuration to verify the configured revision"
        ),
        None => ", then run yinz plugins check --file ./plugin.kdl from the plugin directory".into(),
    };
    format!("{operation} is Scheme-only. For manifest runner {name:?}, {alternative}{guidance}")
}

pub fn require_scheme(path: &Path, git: Option<(&Path, &str)>, operation: &str) -> Result<()> {
    if explicit(path) {
        let (pin, alias) = git.unzip();
        bail!("{}", refusal(operation, &declaration(path, pin)?, alias))
    }
    Ok(())
}

fn declarations(manifest: &PluginManifest, lines: DeclarationLines) -> PluginCheckReport {
    let define = |line, text| OutlineEntry {
        line,
        kind: OutlineKind::Define,
        text,
    };
    let mut outline = vec![define(lines.runner, format!("runner {}", runner(manifest)))];
    outline.extend(
        lines
            .workers
            .into_iter()
            .zip(&manifest.workers)
            .map(|(line, name)| define(line, format!("worker {name}"))),
    );
    let pane = match &manifest.pane {
        PaneDeclaration::None => "none".into(),
        PaneDeclaration::Always => "always".into(),
        PaneDeclaration::Unless { key, value } => format!("unless {key}={value}"),
    };
    PluginCheckReport {
        permissions: manifest.permissions.clone(),
        pane: Some(pane),
        outline,
        ..Default::default()
    }
}

pub fn failure(error: impl std::fmt::Display) -> PluginCheckReport {
    PluginCheckReport {
        diagnostics: vec![error.to_string()],
        ..Default::default()
    }
}

pub fn syntax(path: &Path, source: &str) -> PluginCheckReport {
    match parse_with_lines(path, source) {
        Ok((manifest, lines)) => declarations(&manifest, lines),
        Err(error) => failure(error),
    }
}

pub fn format_refusal(path: &Path, source: &str) -> PluginCheckReport {
    match parse_with_lines(path, source) {
        Ok((manifest, lines)) => {
            let mut report = declarations(&manifest, lines);
            report
                .diagnostics
                .push(refusal("format", runner(&manifest), None));
            report
        },
        Err(error) => failure(error),
    }
}

pub struct Launch {
    pub manifest: PluginManifest,
    pub root: PathBuf,
}

pub fn check(
    selection: &ManifestSelection,
    pin: Option<&Path>,
    source: Option<&str>,
    runners: &PluginRunners,
    path: Option<&OsStr>,
) -> (PluginCheckReport, Option<Launch>) {
    let mut report = PluginCheckReport::default();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = (|| -> Result<Option<Launch>> {
        let (file, pending) =
            inspect_manifest(&selection.selected, pin, source, true, |manifest, lines| {
                report = declarations(manifest, lines)
            })
            .context("inspect manifest")?;
        anyhow::ensure!(
            file.manifest_dir == selection.root,
            "manifest directory changed during selection"
        );
        let root = file.manifest_dir;
        let manifest = file.manifest;
        if pending {
            report
                .warnings
                .push("launch file is missing. Run the declared build before --handshake".into());
        }
        if let Some(cmd) = &manifest.build {
            executable(&root, program(cmd), path).context("build command")?;
        }
        match &manifest.launch {
            ManifestLaunch::Exec(cmd) if !pending => {
                executable(&root, program(cmd), path).context("exec command")?
            },
            ManifestLaunch::Configured { runner, .. } => {
                let cmd = runners
                    .get(runner)
                    .with_context(|| {
                        let names = runners.keys().collect::<Vec<_>>();
                        format!("unknown plugin runner {runner:?}. Check plugin_runners in your configuration. Configured runners: {names:?}")
                    })?;
                executable(
                    &root,
                    &cmd.program,
                    cmd.env.get("PATH").map(OsStr::new).or(path),
                )
                .with_context(|| format!("runner {runner:?}"))?;
            },
            _ => {},
        }
        if let Some(provider) = &manifest.agent_provider {
            check_provider(&root.join(provider))
                .with_context(|| format!("agent-provider {provider}"))?;
        }
        Ok((!pending).then_some(Launch { manifest, root }))
    })();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result: Result<Option<Launch>> = {
        let _ = (pin, source, runners, path);
        Err(anyhow::anyhow!(
            "manifest plugins are unsupported on this platform"
        ))
    };
    match result {
        Ok(launch) => (report, launch),
        Err(error) => {
            report.diagnostics.push(
                file_diagnostic(&error)
                    .unwrap_or_else(|| format!("{}: {error:#}", selection.selected.display())),
            );
            (report, None)
        },
    }
}

pub fn program(command: &ManifestCommand) -> &str {
    match &command.program {
        ManifestProgram::Lookup(p) | ManifestProgram::RelativePath(p) => p,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_provider(path: &Path) -> Result<()> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .context("open provider")?;
    anyhow::ensure!(
        file.metadata().context("inspect provider")?.is_file(),
        "expected a regular file"
    );
    let mut bytes = Vec::new();
    let limit = crate::limits::MAX_SOURCE_BYTES;
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read provider")?;
    anyhow::ensure!(bytes.len() <= limit, "provider exceeds {limit} bytes");
    let provider: yinz_types::agent::provider::AgentProvider =
        serde_json::from_slice(&bytes).context("decode provider JSON")?;
    provider.validate().map_err(anyhow::Error::msg)
}

// Match CommandLaunch search order and permission-error precedence without spawning.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn executable(root: &Path, program: &str, path: Option<&OsStr>) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    fn check(file: &Path) -> io::Result<()> {
        if !fs::metadata(file)?.is_file() {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        let name = std::ffi::CString::new(file.as_os_str().as_bytes())?;
        // SAFETY: name is a live NUL-terminated pathname.
        if unsafe { libc::access(name.as_ptr(), libc::X_OK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    let context = || format!("cannot execute {program:?} from {}", root.display());
    if program.contains('/') {
        return check(&root.join(program)).with_context(context);
    }
    let mut errno = libc::ENOENT;
    for dir in std::env::split_paths(path.unwrap_or_else(|| OsStr::new("/usr/bin:/bin"))) {
        match check(&root.join(dir).join(program)) {
            Ok(()) => return Ok(()),
            Err(e) => match e.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR) => {},
                Some(libc::EACCES) => errno = libc::EACCES,
                _ => return Err(e).with_context(context),
            },
        }
    }
    Err(io::Error::from_raw_os_error(errno)).with_context(context)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "unit/manifest.rs"]
mod tests;
