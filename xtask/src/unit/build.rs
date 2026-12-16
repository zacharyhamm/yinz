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
fn protobuf_outputs_match_schemas_and_replace_includes() -> anyhow::Result<()> {
    use anyhow::Context;
    use std::{fs, os::unix::fs::MetadataExt};

    let root = crate::project_root();
    for (tracked, schemas, include) in PROTO_CONTRACTS {
        let schemas = root.join(schemas);
        let mut files = fs::read_dir(&schemas)
            .context("list protobuf schemas")?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()
            .context("inspect protobuf schemas")?;
        files.retain(|path| path.extension().is_some_and(|ext| ext == "proto"));
        files.sort();
        let files: Vec<_> = files
            .iter()
            .map(|path| path.display().to_string())
            .collect();

        let scratch = tempfile::tempdir().context("create protobuf scratch output directory")?;
        let destination = scratch.path().join(include);
        let tracked = root.join(tracked);
        fs::copy(tracked.join(include), &destination).context("seed tracked protobuf include")?;
        let original = fs::File::open(&destination).context("open seeded protobuf include")?;

        super::generate_contract(&schemas, scratch.path(), include, &files)?;

        let previous = original
            .metadata()
            .context("stat original protobuf include")?;
        let current = destination
            .metadata()
            .context("stat published protobuf include")?;
        assert_ne!(
            previous.ino(),
            current.ino(),
            "{include} was rewritten in place"
        );
        assert_eq!(previous.permissions(), current.permissions(), "{include}");

        let module = schemas.with_extension("rs");
        let module = module.file_name().context("protobuf module filename")?;
        for name in [std::ffi::OsStr::new(include), module] {
            let generated =
                fs::read(scratch.path().join(name)).context("read fresh protobuf output")?;
            let expected = fs::read(tracked.join(name))
                .with_context(|| format!("read tracked {name:?}; run cargo x proto"))?;
            anyhow::ensure!(
                generated == expected,
                "tracked {name:?} differs from the schemas; run cargo x proto"
            );
        }
    }
    Ok(())
}
