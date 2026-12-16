//! On-disk installation records shared by the updater and startup admission.
use crate::errors::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const CLAIM_NAME: &str = ".yinz-update-active.json";
pub const JOURNAL_SUFFIX: &str = ".yinz-update.json";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Staging,
    Prepared,
    Publishing,
    Published,
    RollingBack,
    RolledBack,
    Committed,
}

impl Status {
    pub fn terminal(self) -> bool {
        matches!(self, Self::RolledBack | Self::Committed)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Identity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Journal<OldBuiltins = Option<Identity>> {
    pub format: u32,
    pub operation: String,
    pub executable: PathBuf,
    pub plugins: PathBuf,
    pub status: Status,
    pub binary_root: PathBuf,
    pub binary_root_id: Identity,
    pub data_root: PathBuf,
    pub data_root_id: Identity,
    pub old_binary: Identity,
    pub old_builtins: OldBuiltins,
    pub new_binary: Option<Identity>,
    pub new_builtins: Option<Identity>,
}

impl<OldBuiltins> Journal<OldBuiltins> {
    pub fn verify_artifact_paths(&self) -> Result<()> {
        for (root, parent) in [
            (
                &self.binary_root,
                self.executable
                    .parent()
                    .context("executable has no parent")?,
            ),
            (&self.data_root, self.plugins.as_path()),
        ] {
            anyhow::ensure!(
                root.parent() == Some(parent)
                    && root
                        .file_name()
                        .is_some_and(|name| name.as_encoded_bytes().starts_with(b".yinz-update-")),
                "invalid artifact path in installation journal"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Claim {
    pub operation: String,
    pub executable: PathBuf,
}

pub fn identity(path: &Path) -> Result<Option<Identity>> {
    inspect_identity(path, |metadata| metadata.is_file() || metadata.is_dir())
}

fn inspect_identity(
    path: &Path,
    valid_type: impl FnOnce(&fs::Metadata) -> bool,
) -> Result<Option<Identity>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            anyhow::ensure!(
                valid_type(&metadata),
                "unexpected type for installation entry: {}",
                path.display()
            );
            Ok(Some(Identity {
                device: metadata.dev(),
                inode: metadata.ino(),
            }))
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

pub fn sidecar(executable: &Path, suffix: &str) -> Result<PathBuf> {
    let mut name = OsString::from(".");
    name.push(
        executable
            .file_name()
            .context("executable has no filename")?,
    );
    name.push(suffix);
    Ok(executable.with_file_name(name))
}

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open update record {}", path.display()))
        },
    };
    anyhow::ensure!(
        file.metadata().context("inspect update record")?.is_file(),
        "update record is not a regular file"
    );
    serde_json::from_reader(file)
        .map(Some)
        .with_context(|| format!("read update record {}", path.display()))
}

// The writer records null on a first install. Startup requires the field to be present;
// recovery still uses the original Option decoding for existing journals.
#[derive(Deserialize)]
struct RecordedOldBuiltins(Option<Identity>);

/// Check the installed tuple while the caller holds the shared plugins directory lock.
pub fn verify_startup(data_dir: &Path, executable: impl FnOnce() -> Result<PathBuf>) -> Result<()> {
    let plugins = data_dir.join("plugins");
    let claim_path = plugins.join(CLAIM_NAME);
    let Some(claim) = read_json::<Claim>(&claim_path).with_context(|| {
        format!(
            "cannot verify builtin installation update claim {}; ask the installation owner to inspect the update records",
            claim_path.display()
        )
    })? else {
        return Ok(());
    };

    let executable = executable()?;
    let executable = executable
        .parent()
        .context("installed executable has no parent")?
        .canonicalize()
        .context("resolve installed executable directory")?
        .join(
            executable
                .file_name()
                .context("executable has no filename")?,
        );
    anyhow::ensure!(
        claim.executable == executable,
        "builtin installation update is owned by {}; ask that installation's owner to run update --recover with --data-dir {}",
        claim.executable.display(),
        data_dir.display()
    );

    let verify = || -> Result<()> {
        let plugins = plugins
            .canonicalize()
            .context("resolve builtin parent directory")?;
        let path = sidecar(&executable, JOURNAL_SUFFIX)?;
        let journal = read_json::<Journal<RecordedOldBuiltins>>(&path)?
            .with_context(|| format!("missing update journal {}", path.display()))?;
        anyhow::ensure!(
            journal.format == 1
                && !claim.operation.is_empty()
                && claim.operation.len() <= 256
                && !claim.operation.chars().any(char::is_control)
                && journal.operation == claim.operation
                && journal.executable == executable
                && journal.plugins == plugins,
            "installation update journal does not match the active claim"
        );

        journal.verify_artifact_paths()?;

        let binary = inspect_identity(&executable, fs::Metadata::is_file)?;
        let builtins = inspect_identity(&plugins.join("builtins"), fs::Metadata::is_dir)?;
        let old = binary == Some(journal.old_binary) && builtins == journal.old_builtins.0;
        let new = journal.new_binary.is_some()
            && journal.new_builtins.is_some()
            && binary == journal.new_binary
            && builtins == journal.new_builtins;
        let coherent = match journal.status {
            Status::Staging | Status::Prepared | Status::RolledBack => old,
            Status::Publishing | Status::RollingBack => old || new,
            Status::Published | Status::Committed => new,
        };
        anyhow::ensure!(
            coherent,
            "incoherent installation update tuple ({:?})",
            journal.status
        );
        Ok(())
    };
    verify().with_context(|| {
        format!(
            "cannot start with an unverifiable builtin installation update; run {} update --recover with --data-dir {} (ask the installation owner if the records are missing or unreadable)",
            executable.display(),
            data_dir.display()
        )
    })
}
