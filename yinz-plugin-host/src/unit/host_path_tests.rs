//! The paths in host commands. A builtin names real paths that it read from the host: a pane's
//! folder, a clicked file, a project root. An external plugin names its own mounts.

use crate::plugin_map::PluginEnv;
use crate::test_env::{test_env, test_paths};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use yinz_bus::background_jobs::BackgroundJob;
use yinz_bus::pty::PtyInstruction;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{FileToOpen, PluginTag};
use yinz_types::input::command::TerminalAction;
use yinz_types::input::layout::RunPluginLocation;

fn builtin() -> PluginEnv {
    let mut env = external();
    env.builtin_sdk = true;
    env.plugin_config.location = RunPluginLocation::Yinz(PluginTag::new("agent-service"));
    env
}

fn external() -> PluginEnv {
    let mut env = test_env();
    env.plugin_cwd = "/session".into();
    env.plugin_own_data_dir = "/plugin-data".into();
    env.plugin_own_cache_dir = "/plugin-cache".into();
    env
}

/// The folder a new tab starts in.
fn new_tab(env: &mut PluginEnv, path: &str) -> PathBuf {
    let (to_screen, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let host = thread::spawn(move || loop {
        let (instruction, _) = screen.recv_timeout(Duration::from_secs(30)).unwrap();
        if let ScreenInstruction::NewTab(request) = instruction {
            return request.cwd.unwrap();
        }
    });
    super::layouts::new_tab(env, None, Some(path.into())).unwrap();
    host.join().unwrap()
}

/// The file an editor pane opens.
fn open_file(env: &mut PluginEnv, path: &str) -> PathBuf {
    let (to_pty, pty) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(to_pty));
    let host = thread::spawn(move || {
        let (instruction, _) = pty.recv_timeout(Duration::from_secs(30)).unwrap();
        let PtyInstruction::SpawnTerminal(Some(TerminalAction::OpenFile(file)), ..) = instruction
        else {
            panic!("expected an editor, got {instruction:?}");
        };
        file.path
    });
    super::pane_creation::open_file_floating(env, FileToOpen::new(path), None, Default::default())
        .unwrap();
    host.join().unwrap()
}

/// The folder a background command, such as a Git probe, runs in.
fn run_command(env: &mut PluginEnv, path: &str) -> PathBuf {
    let (to_jobs, jobs) = channels::unbounded();
    env.senders.to_background_jobs = Some(SenderWithContext::new(to_jobs));
    super::execution::run_command(
        env,
        vec!["git".into()],
        Default::default(),
        path.into(),
        Default::default(),
        None,
        None,
    );
    let (BackgroundJob::RunCommand(_, _, _, _, _, cwd, ..), _) = jobs.try_recv().unwrap() else {
        panic!("expected a command");
    };
    cwd
}

/// Sends a path to the host and says which one the host used.
type PathCommand = fn(&mut PluginEnv, &str) -> PathBuf;

const COMMANDS: [(&str, PathCommand); 3] = [
    ("NewTab", new_tab),
    ("OpenFileFloating", open_file),
    ("RunCommand", run_command),
];

#[test]
fn builtin_paths_under_the_mount_names_are_real_host_paths() {
    let mut wrong = vec![];
    for path in ["/tmp/work/api", "/data/work/api", "/cache/work/api"] {
        for (name, command) in COMMANDS {
            let used = command(&mut builtin(), path);
            if used != Path::new(path) {
                wrong.push(format!("{name} {path} -> {}", used.display()));
            }
        }
    }
    assert!(wrong.is_empty(), "redirected: {wrong:#?}");
    // The builtins that move their own folder rely on these.
    for path in ["/host/work", "work"] {
        for (name, command) in COMMANDS {
            let used = command(&mut builtin(), path);
            assert_eq!(used, Path::new("/session/work"), "{name} {path}");
        }
    }
}

#[test]
fn external_plugin_paths_keep_their_mounts() {
    let temporary = test_paths().plugin_tmp_dir().join("work");
    for (path, expected) in [
        ("/host/work", Path::new("/session/work")),
        ("/data/work", Path::new("/plugin-data/work")),
        ("/cache/work", Path::new("/plugin-cache/work")),
        ("/tmp/work", &temporary),
        ("work", Path::new("/session/work")),
        ("/srv/work", Path::new("/srv/work")),
    ] {
        for (name, command) in COMMANDS {
            assert_eq!(command(&mut external(), path), expected, "{name} {path}");
        }
    }
}
