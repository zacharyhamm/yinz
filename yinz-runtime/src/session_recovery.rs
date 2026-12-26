//! Durable per-run recovery offers. Acknowledgements name the run they dismiss.
use crate::errors::prelude::*;
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Candidate {
    pub name: String,
    pub run: String,
    pub age: std::time::Duration,
}

fn publish(directory: &Path, name: &str, value: &str) -> Result<()> {
    fs::create_dir_all(directory).context("create recovery directory")?;
    if let Some(parent) = directory.parent() {
        File::open(parent)
            .context("open recovery parent")?
            .sync_all()
            .context("sync recovery parent")?;
    }
    let temporary = directory.join(format!(".recovery-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = File::create(&temporary).context("create recovery record")?;
        file.write_all(value.as_bytes())
            .context("write recovery record")?;
        file.sync_all().context("sync recovery record")?;
        fs::rename(&temporary, directory.join(name)).context("publish recovery record")?;
        File::open(directory)
            .context("open recovery directory")?
            .sync_all()
            .context("sync recovery directory")
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub fn begin(directory: &Path) -> Result<String> {
    let run = uuid::Uuid::new_v4().to_string();
    publish(directory, "recovery-run", &run)?;
    Ok(run)
}

/// Moves the run of a server that began privately to the folder of the session name it now has.
/// The run keeps its identifier, which is what its server acknowledges.
///
/// The private folder goes even if its run could not be moved: while it exists, the server cannot
/// take the private name back, which the rollback of an update needs.
pub fn relocate(private: &Path, public: &Path) -> Result<()> {
    let moved = pending(private).and_then(|run| match run {
        Some(run) => publish(public, "recovery-run", &run),
        None => Ok(()),
    });
    let removed = match fs::remove_dir_all(private) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).context("remove private recovery directory")
        },
        _ => Ok(()),
    };
    moved.and(removed)
}

pub fn acknowledge(directory: &Path, run: &str) -> Result<()> {
    // Writing an old acknowledgement cannot hide a newer run.
    uuid::Uuid::parse_str(run).context("invalid recovery run identifier")?;
    publish(directory, &format!("recovery-ack-{run}"), "")
}

/// The run of the server that last used `directory`, whether or not it was acknowledged.
pub fn recorded(directory: &Path) -> Result<Option<String>> {
    match fs::read_to_string(directory.join("recovery-run")) {
        Ok(run) => Ok(Some(run)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("read recovery run"),
    }
}

pub fn pending(directory: &Path) -> Result<Option<String>> {
    let Some(run) = recorded(directory)? else {
        return Ok(None);
    };
    let ack = match fs::read_to_string(directory.join(format!("recovery-ack-{run}"))) {
        Ok(ack) => Some(ack),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("read recovery acknowledgement"),
    };
    Ok((ack.is_none()).then_some(run))
}

#[cfg(test)]
#[path = "unit/session_recovery_tests.rs"]
mod tests;
