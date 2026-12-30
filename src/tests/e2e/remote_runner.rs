use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use vte;
use yinz_server::panes::sixel::SixelImageStore;
use yinz_server::panes::{PaneEnvironment, TerminalPane};

use yinz_types::pane_size::{Dimension, PaneGeom, Size, SizeInPixels};
use yinz_types::style::Style;

use ssh2::Session;
use std::io::prelude::*;
use std::net::TcpStream;

use std::cell::RefCell;
use std::rc::Rc;

const YINZ_EXECUTABLE_LOCATION: &str = "/usr/src/yinz/yinz";
// YINZ_HOSTNAME pins the name the tab bar prints, which is otherwise the container's hostname
// and would put it in every snapshot taken here.
const SET_ENV_VARIABLES: &str = "EDITOR=/usr/bin/vi YINZ_HOSTNAME=Yinz";
const YINZ_DATA_DIR: &str = "/usr/src/yinz/e2e-data";
const YINZ_FIXTURE_PATH: &str = "/usr/src/yinz/fixtures";
const CONNECTION_STRING: &str = "127.0.0.1:2222";
const CONNECTION_USERNAME: &str = "test";
const CONNECTION_PASSWORD: &str = "test";
const SESSION_NAME: &str = "e2e-test";
const RETRIES: usize = 10;
const CLEANUP_DONE_MARKER: &str = "__YINZ_CLEANUP_DONE__";

fn ssh_connect() -> ssh2::Session {
    let tcp = TcpStream::connect(CONNECTION_STRING).unwrap();
    let mut sess = Session::new().unwrap();
    sess.set_tcp_stream(tcp);
    sess.handshake().unwrap();
    sess.userauth_password(CONNECTION_USERNAME, CONNECTION_PASSWORD)
        .unwrap();
    sess
}

// Run fixture actions on a separate SSH channel so they do not alter shell contents.
fn run_fixture_action(action: &str) {
    let session = ssh_connect();
    let mut channel = session.channel_session().unwrap();
    channel
        .exec(&format!(
            "{YINZ_EXECUTABLE_LOCATION} --data-dir {YINZ_DATA_DIR} --session {SESSION_NAME} action {action}"
        ))
        .unwrap();
    channel.read_to_end(&mut Vec::new()).unwrap();
    channel.wait_close().unwrap();
    assert_eq!(channel.exit_status().unwrap(), 0);
}

fn setup_remote_environment(channel: &mut ssh2::Channel, win_size: Size) {
    let (columns, rows) = (win_size.cols as u32, win_size.rows as u32);
    channel
        .request_pty("xterm", None, Some((columns, rows, 0, 0)))
        .unwrap();
    channel.shell().unwrap();
    channel.write_all(b"export PS1=\"$ \"\n").unwrap();
    channel.flush().unwrap();
}

fn stop_yinz(channel: &mut ssh2::Channel) {
    // here we remove the status-bar-tips cache to make sure only the quicknav tip is loaded
    channel
        .write_all(b"find /tmp | grep status-bar-tips | xargs rm\n")
        .unwrap();
    channel.write_all(b"killall -KILL yinz\n").unwrap();
    channel.write_all(b"rm -rf /tmp/*\n").unwrap(); // remove temporary artifacts from previous
                                                    // tests
    channel.write_all(b"rm -rf /tmp/*\n").unwrap(); // remove temporary artifacts from previous
    channel.write_all(b"rm -rf /tmp/*\n").unwrap(); // remove temporary artifacts from previous
    channel
        .write_all(b"rm -rf ~/.cache/yinz/*/session_info\n")
        .unwrap();
    channel
        .write_all(b"rm -rf ~/.cache/yinz/permissions.kdl\n")
        .unwrap();
}

fn start_yinz(channel: &mut ssh2::Channel, mirrored_layout: Option<&str>) {
    stop_yinz(channel);
    let options = mirrored_layout.map(|name| format!(
        " --new-session-with-layout {YINZ_FIXTURE_PATH}/{name} options --mirror-session true --serialization-interval 1"
    )).unwrap_or_default();
    let command = format!(
        "{SET_ENV_VARIABLES} {YINZ_EXECUTABLE_LOCATION} --session {SESSION_NAME} --data-dir {YINZ_DATA_DIR}{options}\n"
    );
    channel.write_all(command.as_bytes()).unwrap();
    channel.flush().unwrap();
}

fn wait_for_startup(last_snapshot: &Arc<Mutex<String>>) {
    let start = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(10);
    loop {
        if last_snapshot.lock().unwrap().contains("Ctrl +") {
            break;
        }
        if start.elapsed() > timeout {
            break; // timed out — let the test proceed and fail naturally
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn wait_for_shell_output(channel: &mut ssh2::Channel, needle: &str) {
    let start = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(10);
    let mut output = String::new();
    let mut buf = [0u8; 4096];
    loop {
        if output.contains(needle) || start.elapsed() > timeout {
            break;
        }
        match channel.read(&mut buf) {
            Ok(0) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Ok(count) => output.push_str(&String::from_utf8_lossy(&buf[..count])),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            },
            Err(_) => break,
        }
    }
}

fn read_from_channel(
    channel: &Arc<Mutex<ssh2::Channel>>,
    last_snapshot: &Arc<Mutex<String>>,
    cursor_coordinates: &Arc<Mutex<(usize, usize)>>,
    pane_geom: &PaneGeom,
) -> (Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let should_keep_running = Arc::new(AtomicBool::new(true));
    let thread = std::thread::Builder::new()
        .name("read_thread".into())
        .spawn({
            let pane_geom = *pane_geom;
            let should_keep_running = should_keep_running.clone();
            let channel = channel.clone();
            let last_snapshot = last_snapshot.clone();
            let cursor_coordinates = cursor_coordinates.clone();
            move || {
                let mut retries_left = 3;
                let mut should_sleep = false;
                let mut vte_parser = vte::Parser::new();
                let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
                    height: 21,
                    width: 8,
                })));
                let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
                let debug = false;
                let arrow_fonts = true;
                let styled_underlines = true;
                let explicitly_disable_kitty_keyboard_protocol = false;
                let mut terminal_output = TerminalPane::new(
                    yinz_server::TerminalId::new(0),
                    pane_geom,
                    Style::default(),
                    0,
                    String::new(),
                    None,
                    None,
                    None,
                    &PaneEnvironment {
                        character_cell_size,
                        sixel_image_store,
                        debug,
                        arrow_fonts,
                        styled_underlines,
                        osc8_hyperlinks: true,
                        explicitly_disable_kitty_keyboard_protocol,
                        ..PaneEnvironment::default()
                    },
                ); // 0 is the pane index
                loop {
                    if !should_keep_running.load(Ordering::SeqCst) {
                        break;
                    }
                    if should_sleep {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        should_sleep = false;
                    }
                    let mut buf = [0u8; 1280000];
                    let mut channel = channel.lock().unwrap();
                    let count = match channel.read(&mut buf) {
                        Ok(count) => count,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
                        Err(_) if retries_left > 0 => {
                            retries_left -= 1;
                            continue;
                        },
                        Err(_) => break,
                    };
                    if count > 0 {
                        vte_parser.advance(terminal_output.grid_mut(), &buf[..count]);
                    }
                    let snapshot = take_snapshot(&mut terminal_output);
                    let mut last_snapshot = last_snapshot.lock().unwrap();
                    let cursor = if count > 0 {
                        terminal_output.grid().cursor_coordinates()
                    } else {
                        terminal_output.cursor_coordinates()
                    };
                    *cursor_coordinates.lock().unwrap() =
                        cursor.map(|(x, y, _)| (x, y)).unwrap_or((0, 0));
                    *last_snapshot = snapshot;
                    should_sleep = true;
                }
            }
        })
        .unwrap();
    (should_keep_running, thread)
}

fn take_snapshot(terminal_output: &mut TerminalPane) -> String {
    let output_lines = terminal_output.read_buffer_as_lines();
    let cursor_coordinates = terminal_output
        .cursor_coordinates()
        .and_then(|(x, y, visible)| if visible { Some((x, y)) } else { None });
    let mut snapshot = String::new();
    for (line_index, line) in output_lines.iter().enumerate() {
        for (character_index, terminal_character) in line.iter().enumerate() {
            if let Some((cursor_x, cursor_y)) = cursor_coordinates
                && line_index == cursor_y
                && character_index == cursor_x
            {
                snapshot.push('█');
                continue;
            }
            snapshot.push(terminal_character.character);
        }
        if line_index != output_lines.len() - 1 {
            snapshot.push('\n');
        }
    }
    snapshot
}

pub struct RemoteTerminal {
    channel: Arc<Mutex<ssh2::Channel>>,
    cursor_x: usize,
    cursor_y: usize,
    last_snapshot: Arc<Mutex<String>>,
}

impl RemoteTerminal {
    pub fn cursor_position_is(&self, x: usize, y: usize) -> bool {
        x == self.cursor_x && y == self.cursor_y
    }
    pub fn status_bar_appears(&self) -> bool {
        let snapshot = self.last_snapshot.lock().unwrap();
        snapshot.contains("Ctrl +") && snapshot.contains("LOCK")
    }
    pub fn snapshot_contains(&self, text: &str) -> bool {
        self.last_snapshot.lock().unwrap().contains(text)
    }
    pub fn send_key(&mut self, key: &[u8]) {
        let mut channel = self.channel.lock().unwrap();
        channel.write_all(key).unwrap();
        channel.flush().unwrap();
    }
    pub fn name_split_pane(&self) {
        run_fixture_action("rename-pane 'Pane #2'");
    }
    pub fn change_size(&mut self, cols: u32, rows: u32) {
        self.channel
            .lock()
            .unwrap()
            .request_pty_size(cols, rows, Some(cols), Some(rows))
            .unwrap();
    }
    pub fn attach_to_original_session(&mut self) {
        {
            let mut channel = self.channel.lock().unwrap();
            // --data-dir must be repeated here: this fork always loads the builtin plugins from
            // disk (there is no copy embedded in the binary), so an attach without it looks for
            // them under the default data dir and every plugin pane fails to load.
            // The env variables belong here as much as on the initial start: this attach is what
            // spawns the server for a session whose own server has quit.
            channel
                .write_all(
                    format!(
                        "{} {} --data-dir {} attach {}\n",
                        SET_ENV_VARIABLES, YINZ_EXECUTABLE_LOCATION, YINZ_DATA_DIR, SESSION_NAME
                    )
                    .as_bytes(),
                )
                .unwrap();
            channel.flush().unwrap();
        } // release mutex before sleeping so the reader thread can process Yinz's startup output
        std::thread::sleep(std::time::Duration::from_secs(1)); // wait until Yinz stops parsing startup ANSI codes from the terminal STDIN
    }
    pub fn send_blocking_command_through_the_cli(&mut self, command: &str) {
        let mut channel = self.channel.lock().unwrap();
        channel
            .write_all(
                format!(
                    "{} run --blocking --floating --close-on-exit -- {}",
                    YINZ_EXECUTABLE_LOCATION, command
                )
                .as_bytes(),
            )
            .unwrap();
        channel.flush().unwrap();
    }
}

pub struct Step {
    pub instruction: fn(RemoteTerminal) -> bool,
    pub name: &'static str,
}

struct RemoteRunner {
    channel: Arc<Mutex<ssh2::Channel>>,
    last_snapshot: Arc<Mutex<String>>,
    cursor_coordinates: Arc<Mutex<(usize, usize)>>, // x, y
    reader_thread: (Arc<AtomicBool>, std::thread::JoinHandle<()>),
}

impl RemoteRunner {
    fn new(win_size: Size, mirrored_layout: Option<&str>) -> Self {
        let sess = ssh_connect();
        let mut channel = sess.channel_session().unwrap();
        let pane_geom = PaneGeom {
            rows: Dimension::fixed(win_size.rows),
            cols: Dimension::fixed(win_size.cols),
            ..Default::default()
        };
        setup_remote_environment(&mut channel, win_size);
        start_yinz(&mut channel, mirrored_layout);
        let channel = Arc::new(Mutex::new(channel));
        let last_snapshot = Arc::new(Mutex::new(String::new()));
        let cursor_coordinates = Arc::new(Mutex::new((0, 0)));
        sess.set_blocking(false);
        let reader_thread =
            read_from_channel(&channel, &last_snapshot, &cursor_coordinates, &pane_geom);
        wait_for_startup(&last_snapshot);
        if mirrored_layout.is_none() {
            // Pin titles so process-name polling cannot race terminal snapshots.
            run_fixture_action("rename-tab 'Tab #1'");
            run_fixture_action("rename-pane 'Pane #1'");
        }
        Self {
            channel,
            last_snapshot,
            cursor_coordinates,
            reader_thread,
        }
    }

    fn kill_running_sessions(win_size: Size) {
        let sess = ssh_connect();
        let mut channel = sess.channel_session().unwrap();
        setup_remote_environment(&mut channel, win_size);
        stop_yinz(&mut channel);
        channel
            .write_all(format!("printf '{}\\n'\n", CLEANUP_DONE_MARKER).as_bytes())
            .unwrap();
        channel.flush().unwrap();
        sess.set_blocking(false);
        wait_for_shell_output(&mut channel, CLEANUP_DONE_MARKER);
    }
    fn run_step(&self, step: &Step) -> bool {
        for retries_left in (1..=RETRIES).rev() {
            println!("running step: {}, retries left: {retries_left}", step.name);
            let (cursor_x, cursor_y) = *self.cursor_coordinates.lock().unwrap();
            let terminal = RemoteTerminal {
                cursor_x,
                cursor_y,
                last_snapshot: self.last_snapshot.clone(),
                channel: self.channel.clone(),
            };
            if (step.instruction)(terminal) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    }
}

pub fn run_scenario(win_size: Size, mirrored_layout: Option<&str>, steps: &[Step]) -> String {
    let (ready, actions) = steps
        .split_last()
        .expect("a scenario needs a snapshot condition");
    let mut retries_left = RETRIES;
    loop {
        RemoteRunner::kill_running_sessions(win_size);
        let runner = RemoteRunner::new(win_size, mirrored_layout);
        let actions_completed = actions.iter().all(|step| runner.run_step(step));
        // Also wait for the final render on failure so the diagnostic includes the last output.
        let rendered = runner.run_step(ready);
        let snapshot = runner.last_snapshot.lock().unwrap().clone();
        if actions_completed && rendered {
            return snapshot;
        }
        assert!(retries_left > 0, "terminal steps timed out:\n{snapshot}");
        retries_left -= 1;
    }
}

impl Drop for RemoteRunner {
    fn drop(&mut self) {
        let _ = self.channel.lock().unwrap().close();
        let reader_thread_running = &mut self.reader_thread.0;
        reader_thread_running.store(false, Ordering::SeqCst);
    }
}
