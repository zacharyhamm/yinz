use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};

/// Manage ENVIRONMENT VARIABLES from the configuration and the layout files
#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentVariables {
    env: HashMap<String, String>,
}

impl fmt::Debug for EnvironmentVariables {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut stable_sorted = BTreeMap::new();
        for (env_var_name, env_var_value) in self.env.iter() {
            stable_sorted.insert(env_var_name, env_var_value);
        }
        write!(f, "{:#?}", stable_sorted)
    }
}

impl EnvironmentVariables {
    /// Merges two structs, keys from `other` supersede keys from `self`
    pub fn merge(&self, other: Self) -> Self {
        let mut env = self.clone();
        env.env.extend(other.env);
        env
    }
    pub fn from_data(data: HashMap<String, String>) -> Self {
        EnvironmentVariables { env: data }
    }
    pub fn inner(&self) -> &HashMap<String, String> {
        &self.env
    }
}

/// The variable that names a pane's session.
pub const SESSION_NAME_ENV_KEY: &str = "YINZ_SESSION_NAME";
/// The variable that names a pane's server data dir.
pub const SESSION_DATA_DIR_ENV_KEY: &str = "YINZ_SESSION_DATA_DIR";
/// The variable that pins the local socket dir's base.
pub const SOCKET_DIR_ENV_KEY: &str = "YINZ_SOCKET_DIR";
