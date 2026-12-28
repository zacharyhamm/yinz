//! Build the native executable with its builtin SDK plugins.
use crate::flags;
use anyhow::Context;
use xshell::{cmd, Shell};

pub fn build(sh: &Shell, flags: flags::Build) -> anyhow::Result<()> {
    let _pd = sh.push_dir(crate::project_root());
    anyhow::ensure!(
        !(flags.release && flags.profile.is_some()),
        "cannot use both --release and --profile"
    );
    check_protos()?;
    let cargo = crate::cargo()?;
    let profile = profile_of(&flags);
    crate::status(">> Building 'yinz'");
    cmd!(sh, "{cargo} build --profile {profile} --bin yinz")
        .args(&flags.args)
        .run()
        .context("failed to build 'yinz'")
}

pub fn profile_of(flags: &flags::Build) -> &str {
    match flags.profile.as_deref() {
        Some(profile) => profile,
        None if flags.release => "release",
        None => "dev",
    }
}

pub fn profile_dir(profile: &str) -> &str {
    match profile {
        "dev" | "test" => "debug",
        "release" | "bench" => "release",
        other => other,
    }
}

pub fn proto(flags: flags::Proto) -> anyhow::Result<()> {
    if flags.check {
        return check_protos();
    }
    let root = crate::project_root();
    for (tracked, schemas, include) in PROTO_CONTRACTS {
        let output = root.join(tracked);
        let source = root.join(schemas);
        std::fs::create_dir_all(&output).with_context(|| format!("create {}", output.display()))?;
        generate_contract(&source, &output, include, &schema_files(&source)?)?;
    }
    Ok(())
}

fn schema_files(source: &std::path::Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    let mut files = std::fs::read_dir(source)
        .with_context(|| format!("list {}", source.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .context("inspect protobuf schemas")?;
    files.retain(|path| path.extension().is_some_and(|ext| ext == "proto"));
    files.sort();
    anyhow::ensure!(!files.is_empty(), "no schemas in {}", source.display());
    Ok(files)
}

/// Never regenerate in the checkout before checking it. Timestamps are unreliable
/// after a checkout and the include can be current while a module is stale.
pub fn check_protos() -> anyhow::Result<()> {
    let root = crate::project_root();
    for (tracked, schemas, include) in PROTO_CONTRACTS {
        let source = root.join(schemas);
        let scratch = tempfile::tempdir().context("create protobuf scratch directory")?;
        generate_contract(&source, scratch.path(), include, &schema_files(&source)?)?;
        let tracked = root.join(tracked);
        for entry in std::fs::read_dir(scratch.path()).context("list generated modules")? {
            let entry = entry.context("inspect generated module")?;
            let path = tracked.join(entry.file_name());
            let actual = std::fs::read(entry.path()).context("read generated protobuf file")?;
            let expected = std::fs::read(&path)
                .with_context(|| format!("read {}. Run cargo x proto", path.display()))?;
            anyhow::ensure!(
                actual == expected,
                "{} differs from the schemas. Run cargo x proto",
                path.display()
            );
        }
    }
    Ok(())
}

const PROTO_CONTRACTS: [(&str, &str, &str); 2] = [
    (
        "yinz-ipc/assets/prost_ipc",
        "yinz-ipc/src/client_server_contract",
        "generated_client_server_api.rs",
    ),
    (
        "yinz-host-protocol/assets/prost_nested_session",
        "yinz-ipc/src/nested_session_contract",
        "generated_nested_session_api.rs",
    ),
];

fn generate_contract(
    source: &std::path::Path,
    output: &std::path::Path,
    include_file: &str,
    files: &[std::path::PathBuf],
) -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    // Prost truncates its include path. Stage beside the destination with a Git-ignored suffix.
    let staged = tempfile::Builder::new()
        .prefix("prost-include-")
        .suffix(".new")
        .permissions(fs::Permissions::from_mode(0o666))
        .tempfile_in(output)
        .context("stage protobuf include")?;
    let mut prost = prost_build::Config::new();
    prost.out_dir(output);
    prost.include_file(staged.path());
    prost
        .compile_protos(files, &[source])
        .context("generate IPC protobuf contract")?;

    let destination = output.join(include_file);
    if let Ok(metadata) = fs::metadata(&destination) {
        staged
            .as_file()
            .set_permissions(metadata.permissions())
            .context("preserve protobuf include permissions")?;
    }
    staged
        .persist(destination)
        .context("publish protobuf include")?;
    Ok(())
}

#[cfg(test)]
#[path = "unit/build.rs"]
mod tests;
