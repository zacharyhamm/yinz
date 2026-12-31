//! A provider's report of work that continues after its agent's turn ended.
//!
//! The hook key `background_work` carries it. Each report replaces the one before it. Claude's
//! background work has its own host-side evidence and never uses this.
use serde::{Deserialize, Serialize};

pub const MAX_TASKS: usize = 64;
pub const MAX_TASK_ID_BYTES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BackgroundReport {
    /// Work runs. The IDs name every task that the provider can identify, possibly none.
    Running {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        task_ids: Vec<String>,
    },
    Ended,
}

/// Reported work that has not ended.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundWork {
    #[serde(default)]
    pub task_ids: Vec<String>,
}

impl BackgroundReport {
    /// The work this report leaves running. Unusable, repeated and excess IDs are dropped, but
    /// never the fact that work runs: losing it could close a working pane.
    pub fn work(&self) -> Option<BackgroundWork> {
        let Self::Running { task_ids } = self else {
            return None;
        };
        let mut work = BackgroundWork::default();
        for id in task_ids {
            if work.task_ids.len() == MAX_TASKS {
                break;
            }
            if !id.is_empty()
                && id.len() <= MAX_TASK_ID_BYTES
                && !id.chars().any(char::is_control)
                && !work.task_ids.contains(id)
            {
                work.task_ids.push(id.clone());
            }
        }
        Some(work)
    }

    pub fn bounded(&self) -> Self {
        self.work()
            .map_or(Self::Ended, |BackgroundWork { task_ids }| Self::Running {
                task_ids,
            })
    }
}
