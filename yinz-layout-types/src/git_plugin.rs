use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GitRevision {
    Branch(String),
    Tag(String),
    Commit(String),
}

impl GitRevision {
    pub fn property(&self) -> (&str, &str) {
        match self {
            Self::Branch(value) => ("branch", value),
            Self::Tag(value) => ("tag", value),
            Self::Commit(value) => ("commit", value),
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GitPlugin {
    pub repo: String,
    pub entrypoint: PathBuf,
    pub revision: Option<GitRevision>,
}

impl GitPlugin {
    pub fn is_local(&self) -> bool {
        Path::new(&self.repo).is_absolute()
            || self.repo.starts_with("./")
            || self.repo.starts_with("../")
            || self.repo.starts_with("~/")
            || !self.repo.contains(":")
    }

    pub fn descriptor(&self) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("repo", &self.repo);
        query.append_pair("entrypoint", &self.entrypoint.to_string_lossy());
        if let Some(revision) = &self.revision {
            let (key, value) = revision.property();
            query.append_pair(key, value);
        }
        format!("git://plugin?{}", query.finish())
    }
}

#[cfg(test)]
#[path = "unit/git_plugin_tests.rs"]
mod tests;
