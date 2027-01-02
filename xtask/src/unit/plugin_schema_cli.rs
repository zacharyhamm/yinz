#![forbid(unsafe_code)]

use anyhow::{Context, Result};
use std::process::{Command, Output};
use yinz_test_support::write_warm_script;

fn run(args: &[&str], expected_calls: &str) -> Result<Output> {
    let dir = tempfile::tempdir().context("create Cargo stub directory")?;
    let cargo = dir.path().join("cargo");
    let log = dir.path().join("calls");
    std::fs::write(&log, "").context("initialize Cargo log")?;
    write_warm_script(&cargo, r#"echo "$@" >> "$CALLS""#);
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("plugin-schema")
        .args(args)
        .env("CARGO", cargo)
        .env("RUST_LIB_BACKTRACE", "0")
        .env("CALLS", &log)
        .output()
        .context("run xtask plugin-schema")?;
    let calls = std::fs::read_to_string(log).context("read Cargo log")?;
    assert_eq!(calls, expected_calls, "{args:?}: {output:?}");
    Ok(output)
}

#[test]
fn help_prints_only_command_usage_without_running_cargo() -> Result<()> {
    let expected = b"Usage: cargo x plugin-schema [--check] [-h | --help]\n\n\
        By default, regenerate the plugin protocol JSON Schema and reference tables.\n\
        --check  Compare the checked-in bytes without writing.\n";
    for help in ["--help", "-h"] {
        for args in [
            &[help][..],
            &[help, help],
            &[help, "--check"],
            &["--check", help],
        ] {
            let output = run(args, "")?;
            assert!(output.status.success(), "{args:?}: {output:?}");
            assert_eq!(output.stdout, expected, "{args:?}");
            assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        }
    }
    Ok(())
}

#[test]
fn help_preserves_argument_errors_and_literal_operands() -> Result<()> {
    for (args, error) in [
        (&["--write"][..], "unexpected flag: `--write`"),
        (&["extra"], "unexpected argument: \"extra\""),
        (&["--", "--help"], "unexpected argument: \"--help\""),
    ] {
        for input in [
            args.to_vec(),
            [&["--help"][..], args].concat(),
            [args, &["--help"]].concat(),
        ] {
            let output = run(&input, "")?;
            assert!(!output.status.success(), "{input:?}: {output:?}");
            assert!(output.stdout.is_empty(), "{input:?}: {output:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                format!("Error: {error}\n"),
                "{input:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn dispatches_generator_once_in_the_requested_mode() -> Result<()> {
    let command = "run --locked -p yinz-plugin-protocol --features schema --bin plugin-schema --";
    for (args, suffix) in [(&[][..], ""), (&["--check"], " --check")] {
        let output = run(args, &format!("{command}{suffix}\n"))?;
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    Ok(())
}
