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
    use std::{fs, io::Read};

    let root = crate::project_root();
    for (tracked, schemas, include) in PROTO_CONTRACTS {
        let schemas = root.join(schemas);
        let files = schema_files(&schemas)?;
        let scratch = tempfile::tempdir().context("create protobuf scratch output directory")?;
        let destination = scratch.path().join(include);
        let tracked = root.join(tracked);
        // A compiler that already opened the previous version must still see
        // the entire old file, even when the new contents differ.
        let stale = "// previous protobuf include\n";
        fs::write(&destination, stale).context("seed stale protobuf include")?;
        let mut original = fs::File::open(&destination).context("open seeded protobuf include")?;
        let previous = original
            .metadata()
            .context("stat original protobuf include")?;

        super::generate_contract(&schemas, scratch.path(), include, &files)?;

        let mut visible = String::new();
        original
            .read_to_string(&mut visible)
            .context("read original protobuf include")?;
        assert_eq!(visible, stale, "{include} was rewritten in place");
        assert_eq!(
            fs::read(&destination).context("read published protobuf include")?,
            fs::read(tracked.join(include)).context("read tracked protobuf include")?,
            "{include} was not updated"
        );
        let current = destination
            .metadata()
            .context("stat published protobuf include")?;
        assert_eq!(previous.permissions(), current.permissions(), "{include}");
    }
    check_protos()
}
