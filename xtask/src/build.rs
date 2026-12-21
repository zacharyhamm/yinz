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
    run_proto_codegen(sh, false);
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

pub fn proto(sh: &Shell) -> anyhow::Result<()> {
    let msg = ">> Generating protobuffer code";
    crate::status(msg);
    println!("{}", msg);

    run_proto_codegen(sh, true);
    Ok(())
}

pub(crate) fn run_proto_codegen(sh: &Shell, force: bool) {
    let _pd = sh.push_dir(crate::project_root());

    for (out_subdir, src_subdir, include_file) in PROTO_CONTRACTS {
        let out_dir = sh.current_dir().join(out_subdir);
        let src_dir = sh.current_dir().join(src_subdir);
        std::fs::create_dir_all(&out_dir).unwrap();

        let last_generated = out_dir
            .join(include_file)
            .metadata()
            .and_then(|m| m.modified());
        let mut proto_files = vec![];
        let mut needs_regeneration = force;

        for entry in std::fs::read_dir(&src_dir).unwrap() {
            let entry_path = entry.unwrap().path();
            if entry_path.is_file()
                && entry_path
                    .extension()
                    .map(|e| e == "proto")
                    .unwrap_or(false)
            {
                let modified = entry_path.metadata().and_then(|m| m.modified());
                needs_regeneration |= match (&last_generated, modified) {
                    (Ok(last_generated), Ok(modified)) => modified > *last_generated,
                    // Couldn't read some metadata, assume needs update
                    _ => true,
                };
                proto_files.push(entry_path.display().to_string());
            }
        }
        proto_files.sort();

        if needs_regeneration {
            generate_contract(&src_dir, &out_dir, include_file, &proto_files).unwrap();
        }
    }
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
    files: &[String],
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
