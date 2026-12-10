use super::{AgentEvent, AgentInfo};
use serde::{Deserialize, Serialize};
use yinz_core::internal_ids::ProcessId;
use yinz_core::pane_id::PaneId;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentReportState {
    Unchanged,
    Clear,
    Set(AgentInfo),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentReport {
    pub report_id: String,
    pub pane_id: PaneId,
    pub state: AgentReportState,
    pub event: Option<AgentEvent>,
    pub trace: bool,
    pub process_id: ProcessId,
    pub kind: String,
}
