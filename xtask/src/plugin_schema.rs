use crate::{cargo, flags, project_root};
use anyhow::{Context, Result};
use xshell::{cmd, Cmd, Shell};

pub(super) fn command(sh: &Shell, flags: flags::PluginSchema) -> Result<Cmd<'_>> {
    let cargo = cargo()?;
    let check = flags.check.then_some("--check");
    Ok(cmd!(sh, "{cargo} run --locked -p yinz-plugin-protocol --features schema --bin plugin-schema -- {check...}"))
}

pub(super) fn run(sh: &Shell, flags: flags::PluginSchema) -> Result<()> {
    let _dir = sh.push_dir(project_root());
    command(sh, flags)?
        .run()
        .context("generate or verify plugin protocol schema and reference tables")
}
