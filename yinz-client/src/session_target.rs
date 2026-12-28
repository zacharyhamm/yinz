//! A session identity and its transport endpoint. Remote sockets never use the local namespace.
use std::path::PathBuf;
use yinz_types::internal_ids::SessionName;

#[derive(Debug, Clone)]
pub struct SessionTarget {
    pub name: SessionName,
    pub socket: PathBuf,
}

pub trait SessionEndpoint {
    fn name(&self) -> &SessionName;
    fn socket(&self) -> PathBuf;
}

impl SessionTarget {
    /// A session on this machine, under `paths`' socket dir.
    pub fn local(paths: &yinz_runtime::RuntimePaths, name: &SessionName) -> anyhow::Result<Self> {
        Ok(Self {
            name: name.clone(),
            socket: paths.socket_path(name)?,
        })
    }
}

impl SessionEndpoint for SessionTarget {
    fn name(&self) -> &SessionName {
        &self.name
    }
    fn socket(&self) -> PathBuf {
        self.socket.clone()
    }
}
