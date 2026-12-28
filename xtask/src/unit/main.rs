use super::insert_forwarding_separator;
use std::ffi::OsString;

#[test]
fn publishing_is_not_a_command() {
    let help = super::flags::Xtask::from_vec(vec![OsString::from("--help")])
        .unwrap_err()
        .to_string();
    assert!(help.contains("install"), "{help}");
    assert!(!help.contains("publish"), "{help}");
    let error = super::flags::Xtask::from_vec(vec![OsString::from("publish")])
        .unwrap_err()
        .to_string();
    assert!(error.contains("unexpected argument"), "{error}");
}

fn split(args: &[&str]) -> Vec<String> {
    insert_forwarding_separator(args.iter().map(OsString::from).collect())
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_package_selector_is_forwarded() {
    assert_eq!(
        split(&["xtask", "test", "-p", "yinz-server"]),
        ["xtask", "test", "--", "-p", "yinz-server"]
    );
}

#[test]
fn a_bare_filter_is_forwarded() {
    assert_eq!(
        split(&["xtask", "test", "some_test_name"]),
        ["xtask", "test", "--", "some_test_name"]
    );
}

#[test]
fn an_explicit_separator_is_left_alone() {
    assert_eq!(
        split(&["xtask", "test", "--", "-p", "yinz-server"]),
        ["xtask", "test", "--", "-p", "yinz-server"]
    );
}

#[test]
fn a_bare_command_is_left_alone() {
    assert_eq!(split(&["xtask", "test"]), ["xtask", "test"]);
}

#[test]
fn integration_test_takes_flags_directly_too() {
    assert_eq!(
        split(&["xtask", "integration-test", "--serial", "-j", "4"]),
        ["xtask", "integration-test", "--serial", "--", "-j", "4"]
    );
}

#[test]
fn release_build_forwards_the_lockfile_flag_to_cargo() {
    use super::flags::{Xtask, XtaskCmd};

    for (args, profile) in [
        (vec!["--release", "--locked"], "release"),
        (vec!["--release", "--", "--locked"], "release"),
        (
            vec!["--profile", "release-low-mem", "--locked"],
            "release-low-mem",
        ),
        (vec!["--locked"], "dev"),
    ] {
        let command = ["xtask", "build"]
            .into_iter()
            .chain(args)
            .map(OsString::from)
            .collect();
        let args = insert_forwarding_separator(command)
            .into_iter()
            .skip(1)
            .collect();
        let XtaskCmd::Build(build) = Xtask::from_vec(args).unwrap().subcommand else {
            panic!("expected build");
        };
        assert_eq!(super::build::profile_of(&build), profile);
        assert_eq!(build.args, ["--locked"]);
    }
    assert_eq!(
        split(&["xtask", "build", "--profile"]),
        ["xtask", "build", "--profile"]
    );
}

#[test]
fn other_commands_and_their_positionals_are_untouched() {
    assert_eq!(
        split(&["xtask", "install", "/path/to/yinz"]),
        ["xtask", "install", "/path/to/yinz"]
    );
    assert_eq!(split(&["xtask", "ci", "check"]), ["xtask", "ci", "check"]);
}

#[test]
fn remote_test_redirects_exact_inventory_ssh_cases() {
    let shell = xshell::Shell::new().unwrap();
    for case in [
        "window_polls_inventory_over_ssh",
        "graphical_cli_reaps_inventory_ssh_on_signal",
    ] {
        let name = format!("tests::native_terminal_remote_ssh::inventory_ssh::{case}");
        let args = ["remote-test", "--test", "--", "--exact", &name]
            .into_iter()
            .map(OsString::from)
            .collect();
        let super::flags::XtaskCmd::RemoteTest(flags) =
            super::flags::Xtask::from_vec(args).unwrap().subcommand
        else {
            panic!("expected remote-test");
        };
        let message = super::remote_test::main(&shell, flags)
            .unwrap_err()
            .to_string();
        let command = format!(
            "cargo x test -- -p yinz --bin yinz --run-ignored only -j 1 \
             -E 'test(={name})' --no-tests fail"
        );
        assert!(message.lines().any(|line| line == command), "{message}");
    }
}

#[test]
fn remote_test_inventory_filter_preserves_option_operands() {
    let inventory =
        "tests::native_terminal_remote_ssh::inventory_ssh::window_polls_inventory_over_ssh";
    let server = "a_resize_reaches_the_remote_pty";
    for (args, expected) in [
        (vec!["--exact", server, "--skip", inventory], None),
        (
            vec!["--skip", inventory, "--logfile", inventory, server],
            None,
        ),
        (
            vec!["--skip", inventory, "--exact", inventory],
            Some(inventory),
        ),
        (vec!["--", "--skip", inventory], Some(inventory)),
    ] {
        let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(super::remote_test::inventory_filter(&args), expected);
    }
}

#[test]
fn remote_test_marks_its_lease_as_held_for_both_suites() {
    use yinz_test_support::remote_fixture::LEASE_HELD_ENV;
    let shell = xshell::Shell::new().unwrap();
    for (name, selection) in [
        (
            "a_resize_reaches_the_remote_pty",
            ["-p", "yinz-server", "--test", "remote_pane_ssh"],
        ),
        (
            "tests::native_media_ssh::sequential_ssh::forwarded_viewer_assembles_a_chunked_100_mib_image",
            ["-p", "yinz", "--bin", "yinz"],
        ),
    ] {
        let command: std::process::Command = super::remote_test::suite_command(
            &shell,
            std::path::Path::new("cargo"),
            vec!["--exact".into(), name.into()],
        )
        .into();
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == LEASE_HELD_ENV && value.is_some()),
            "{command:?}"
        );
        let mut expected = vec!["test"];
        expected.extend(selection);
        expected.extend(["--", "--ignored", "--nocapture", "--test-threads", "1"]);
        expected.extend(["--exact", name]);
        assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn plugin_schema_dispatches_only_the_opt_in_generator() {
    let shell = xshell::Shell::new().unwrap();
    for check in [false, true] {
        let mut args = vec!["plugin-schema".into()];
        let mut expected = vec![
            "run",
            "--locked",
            "-p",
            "yinz-plugin-protocol",
            "--features",
            "schema",
            "--bin",
            "plugin-schema",
            "--",
        ];
        if check {
            args.push("--check".into());
            expected.push("--check");
        }
        let super::flags::XtaskCmd::PluginSchema(flags) =
            super::flags::Xtask::from_vec(args).unwrap().subcommand
        else {
            panic!("wrong subcommand")
        };
        let command =
            std::process::Command::from(super::plugin_schema::command(&shell, flags).unwrap());
        assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
    }
}
