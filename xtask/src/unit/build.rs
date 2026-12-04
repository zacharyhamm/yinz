use super::*;

#[test]
fn requested_profiles_map_to_cargo_artifact_directories() {
    for (release, explicit, expected, directory) in [
        (false, None, "dev", "debug"),
        (true, None, "release", "release"),
        (false, Some("dev"), "dev", "debug"),
        (false, Some("custom"), "custom", "custom"),
    ] {
        let flags = flags::Build {
            release,
            profile: explicit.map(str::to_owned),
            args: vec![],
        };
        assert_eq!(profile_of(&flags), expected);
        assert_eq!(profile_dir(expected), directory);
    }
}

#[test]
fn client_server_protobuf_outputs_match_schemas() -> anyhow::Result<()> {
    use anyhow::Context;
    let (tracked, schemas, include) = super::CLIENT_SERVER_PROTO;
    let root = crate::project_root();
    let schemas = root.join(schemas);
    let mut files = std::fs::read_dir(&schemas)
        .context("list client/server schemas")?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .context("inspect client/server schemas")?;
    files.retain(|path| path.extension().is_some_and(|ext| ext == "proto"));
    files.sort();
    let files: Vec<_> = files
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let scratch = tempfile::tempdir().context("create protobuf scratch output directory")?;
    super::generate_contract(&schemas, scratch.path(), include, &files)?;
    for name in [include, "client_server_contract.rs"] {
        let generated =
            std::fs::read(scratch.path().join(name)).context("read fresh protobuf output")?;
        let expected = std::fs::read(root.join(tracked).join(name))
            .with_context(|| format!("read tracked {name}; run cargo x proto"))?;
        anyhow::ensure!(
            generated == expected,
            "tracked {name} differs from the schemas; run cargo x proto"
        );
    }
    Ok(())
}
