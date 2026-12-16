//! Pure launch planning; the guest performs the resulting host commands.
use super::{decode, encode};
use agent_proto::launch;
use anyhow::{bail, Result};
use serde_json::Value;
use yinz_types::agent::launch::options;
use yinz_types::command::PaneTarget;

pub(super) fn run(op: &str, args: Value) -> Result<Value> {
    match op {
        "Offered" => encode(options::offered()),
        "BuiltinOffered" => encode(options::OFFERED),
        "Defaults" => encode(
            serde_json::json!({"base":options::DEFAULT_BASE,"worktree_prefix":options::WORKTREE_PREFIX}),
        ),
        "EffortOptions" | "PermissionModes" => {
            let (kind,): (String,) = decode(args)?;
            encode(if op == "EffortOptions" {
                options::effort_options(&kind)
            } else {
                options::permission_modes(&kind)
            })
        },
        "Plan" => {
            let (spec,): (launch::Spec,) = decode(args)?;
            encode(launch::plan(&spec))
        },
        "Target" => {
            let (host, bubblewrap): (Option<String>, Option<String>) = decode(args)?;
            encode(match bubblewrap {
                Some(root) => PaneTarget::bubblewrap(std::path::Path::new(&root)),
                None => Ok(PaneTarget::parse_display(host.as_deref())),
            })
        },
        "CommandInContext" => {
            let (kind, cwd, target): (String, Option<std::path::PathBuf>, PaneTarget) =
                decode(args)?;
            encode(launch::command_in_context(&kind, cwd, target))
        },
        _ => bail!("unknown launch model operation {op}"),
    }
}
