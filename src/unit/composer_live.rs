//! Typing into the installed, signed-in Claude and Codex through a native remote window with
//! `predictive_echo`, over a link with the delay, loss and rate of `Rtt150`.
//!
//! Ignored: these tests need the programs, their accounts and the network, and submit two short
//! prompts for each interface. Run them with
//! `cargo x test -- -p yinz --run-ignored only -j 1 -E 'test(/composer_live::/)' --no-tests fail`.
//!
//! The window, the helper, the relay and the server are the real ones, on this host. A proxy
//! delays the tunnel's datagrams, and nothing opens on the desktop. The programs start in an empty
//! directory with only the variables they need to find their sign-in. Rows go to
//! `target/composer-live/`, which Git ignores.
use super::remote_tunnel_attach::{Host, TUNNELLED};
use super::*;
use std::{
    collections::VecDeque,
    fmt::Write as _,
    net::{SocketAddr, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};
use yinz_native_terminal::ForwardedWindow;
use yinz_test_support::default_timeout;

const ROWS: usize = 24;
const COLS: usize = 70;
const ONE_WAY: Duration = Duration::from_millis(75);
const BITS_PER_SECOND: f64 = 512_000.0;
const QUEUE: usize = 100;
const LOST_PER_THOUSAND: u32 = 10;
/// An answer of a program can take a while.
const ANSWER: Duration = Duration::from_secs(120);
/// Between keys, in turn. The longer ones let the server's count go out.
const PAUSES: [u64; 12] = [60, 110, 40, 150, 90, 30, 350, 70, 120, 50, 600, 80];

/// One direction of the link.
#[derive(Default)]
struct Direction {
    /// When each datagram has left the queue, and when it arrives.
    queue: VecDeque<(Instant, SocketAddr, Vec<u8>)>,
    free_at: Option<Instant>,
}

/// Holds datagrams between a helper and the relay as the shaped link of the remote tests does.
struct DelayedPath {
    port: u16,
    closed: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl DelayedPath {
    /// The relay's port is in the file `relay_port` before a helper sends anything.
    fn new(relay_port: impl Fn() -> PathBuf + Send + 'static) -> Self {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let closed = Arc::new(AtomicBool::new(false));
        let directions = [(); 2].map(|()| Arc::new(Mutex::new(Direction::default())));
        let mut threads: Vec<_> = directions
            .iter()
            .map(|direction| {
                let (direction, socket, closed) =
                    (direction.clone(), socket.clone(), closed.clone());
                std::thread::spawn(move || {
                    while !closed.load(Ordering::Acquire) {
                        let now = Instant::now();
                        let due = {
                            let mut direction = direction.lock().unwrap();
                            let first = direction.queue.front();
                            let due = first.is_some_and(|(left, ..)| *left + ONE_WAY <= now);
                            due.then(|| direction.queue.pop_front().unwrap())
                        };
                        match due {
                            // An end that has gone can be reported here. QUIC repeats what is lost.
                            Some((_, to, datagram)) => drop(socket.send_to(&datagram, to)),
                            None => std::thread::sleep(Duration::from_micros(500)),
                        }
                    }
                })
            })
            .collect();
        threads.push(std::thread::spawn({
            let closed = closed.clone();
            move || {
                let (mut relay, mut helper) = (None, None);
                let mut datagram = [0; 65536];
                let mut random = 0x2545_f491_u32;
                while !closed.load(Ordering::Acquire) {
                    let Ok((len, from)) = socket.recv_from(&mut datagram) else {
                        continue;
                    };
                    let relay = *relay.get_or_insert_with(|| {
                        let port = fs::read_to_string(relay_port()).unwrap();
                        SocketAddr::from(([127, 0, 0, 1], port.trim().parse().unwrap()))
                    });
                    let (to, direction) = if from == relay {
                        (helper, &directions[0])
                    } else {
                        helper = Some(from);
                        (Some(relay), &directions[1])
                    };
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    let Some(to) = to.filter(|_| random % 1000 >= LOST_PER_THOUSAND) else {
                        continue;
                    };
                    let now = Instant::now();
                    let mut direction = direction.lock().unwrap();
                    let queued = direction.queue.iter().filter(|(left, ..)| *left > now);
                    if queued.count() >= QUEUE {
                        continue;
                    }
                    let start = direction.free_at.map_or(now, |free| free.max(now));
                    let sending = Duration::from_secs_f64(len as f64 * 8.0 / BITS_PER_SECOND);
                    direction.free_at = Some(start + sending);
                    let datagram = datagram[..len].to_vec();
                    direction.queue.push_back((start + sending, to, datagram));
                }
            }
        }));
        Self {
            port,
            closed,
            threads,
        }
    }
}

impl Drop for DelayedPath {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

struct Interface {
    name: &'static str,
    prompt: char,
    program: &'static str,
    args: Vec<String>,
}

/// The rows after a key or a frame.
struct Moment {
    at: Instant,
    /// The text behind the composer's prompt on the cursor's row, as drawn and as applied.
    drawn: String,
    applied: String,
}

/// What a case typed, and what the window showed meanwhile.
#[derive(Default)]
struct Case {
    /// Letters typed, and how many of them were drawn before any frame arrived.
    letters: usize,
    at_once: usize,
    /// The same for the first letter typed in an empty composer.
    first: usize,
    first_at_once: usize,
    wrong: Vec<String>,
    /// How long text that was drawn early went missing after a frame, until as much was drawn again.
    missing: Vec<Duration>,
    /// From each letter's key to the session's own rows.
    answers: Vec<Duration>,
}

struct Live {
    window: ForwardedWindow,
    interface: Interface,
    /// Where the text of the composer starts.
    column: usize,
    log: fs::File,
    started: Instant,
    /// The composer's lines, up to the one with the cursor.
    lines: Vec<String>,
    /// Every line the cursor's row can still show, oldest first.
    versions: Vec<String>,
    /// Letters that the session has not shown, as the length of the line with each.
    unanswered: Vec<(Instant, String)>,
    /// The text drawn last, if it was drawn before its echo.
    early: Option<String>,
    /// When a frame took such text away, and its length.
    lost: Option<(Instant, usize)>,
    case: Case,
    report: String,
    round_trip: Duration,
    turn: usize,
    // Dropped last, because the window's tunnel goes through it.
    _path: DelayedPath,
}

/// The user's own home and name. The test runner can have replaced `HOME`.
fn user() -> nix::unistd::User {
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .expect("the user running the test")
}

/// The part of `line` that `shown` ends, by its length in characters.
fn part(line: &str, shown: &str) -> Option<usize> {
    let line: Vec<char> = line.chars().collect();
    let shown: Vec<char> = shown.trim_end().chars().collect();
    if shown.is_empty() {
        return Some(0);
    }
    let trimmed = |end: usize| {
        let blanks = line[..end].iter().rev().take_while(|it| **it == ' ');
        end - blanks.count()
    };
    (0..=line.len())
        .rev()
        .find(|end| line[..trimmed(*end)].ends_with(&shown))
}

impl Live {
    fn open(interface: Interface) -> Self {
        let user = user();
        let home = user.dir.to_str().unwrap().to_owned();
        let session = Session::new();
        let root = session.0.path().to_path_buf();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(
            root.join("config.kdl"),
            "detachable_panes false\npane_frames false\nload_plugins clear-defaults=true\n\
             terminal {\n    system_fonts false\n    predictive_echo true\n}\n",
        )
        .unwrap();
        // The first line measures the round trip. Then the program replaces the shell.
        let mut start = format!(
            "cd '{}' && echo READY && read -r line && clear && exec /usr/bin/env -i HOME='{home}' \
             USER='{}' PATH='{home}/.local/bin:/usr/local/bin:/usr/bin:/bin' TERM=xterm-256color \
             LANG=C.UTF-8 {}",
            project.display(),
            user.name,
            interface.program,
        );
        for arg in &interface.args {
            let arg = arg.replace("{project}", project.to_str().unwrap());
            write!(start, " '{arg}'").unwrap();
        }
        let script = root.join("start.sh");
        fs::write(&script, start).unwrap();
        session.success(&[
            "--layout-string",
            &format!("layout {{ pane command=\"/bin/sh\" {{ args {script:?}; }}; }}"),
            "attach",
            "--create-background",
            NAME,
        ]);
        session.wait_for_panes(false);

        let host = Arc::new(Host::reaching(session, "127.0.0.1"));
        let port = host.root().join("port");
        let path = DelayedPath::new(move || port.clone());
        host.relay_behind(path.port);
        let prepared = host.prepare(&AtomicBool::new(false)).unwrap();
        assert_eq!(host.kinds(), TUNNELLED, "the tunnel is not used");
        let window = ForwardedWindow::start_remote(
            yinz_cli::args::CliArgs {
                config: Some(root.join("config.kdl")),
                config_dir: Some(root.join("config")),
                data_dir: Some(root.join("data")),
                ..Default::default()
            },
            yinz_cli::args::TerminalArgs {
                rows: Some(ROWS as u16),
                cols: Some(COLS as u16),
                ..Default::default()
            },
            "box".into(),
            // The session has to outlive the window.
            Box::new({
                let host = host.clone();
                move |_, _| {
                    let _session = host;
                    Ok(prepared)
                }
            }),
            Some(Arc::new(move |_, _, _| {
                let _session = &host;
                Err(anyhow::anyhow!("the window tried to reconnect"))
            })),
            default_timeout(),
        )
        .unwrap();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/composer-live");
        fs::create_dir_all(&directory).unwrap();
        let log = fs::File::create(directory.join(format!("{}.log", interface.name))).unwrap();
        Self {
            window,
            interface,
            column: 2,
            log,
            started: Instant::now(),
            lines: vec![String::new()],
            versions: vec![String::new()],
            unanswered: Vec::new(),
            early: None,
            lost: None,
            case: Case::default(),
            report: String::new(),
            round_trip: Duration::ZERO,
            turn: 0,
            _path: path,
        }
    }

    /// The echo of a plain terminal, before the program starts.
    fn measure_round_trip(&mut self) {
        self.wait("the shell", default_timeout(), |live| {
            live.window.shows("READY")
        });
        let mut times = Vec::new();
        let mut line = String::new();
        for typed in "roundtrip".chars() {
            line.push(typed);
            let sent = Instant::now();
            self.window.key(&typed.to_string()).unwrap();
            let expected = line.clone();
            self.wait("an echo", default_timeout(), |live| {
                live.window.shows(&expected)
            });
            times.push(sent.elapsed());
            // Nothing else is measured from these keys.
            self.idle(300);
        }
        times.sort();
        self.round_trip = times[times.len() / 2];
        assert!(self.round_trip >= 2 * ONE_WAY, "{times:?}");
        writeln!(self.report, "round trip: median {:?}", self.round_trip).unwrap();
    }

    fn row_text(rows: &[String], row: usize, column: usize) -> String {
        let text: String = rows[row].chars().skip(column).collect();
        text.replace('\u{a0}', " ").trim_end().to_owned()
    }

    fn moment(&self) -> Moment {
        let (row, _) = self.window.state().cursor_position();
        Moment {
            at: Instant::now(),
            drawn: Self::row_text(&self.window.drawn_rows(), row, self.column),
            applied: Self::row_text(&self.window.applied_rows(), row, self.column),
        }
    }

    fn record(&mut self, what: &str) {
        use std::io::Write;
        let at = self.started.elapsed();
        let (row, column) = self.window.state().cursor_position();
        let moment = self.moment();
        writeln!(
            self.log,
            "{:9.3} {what} cursor {row},{column} drawn {:?} applied {:?}",
            at.as_secs_f64(),
            moment.drawn,
            moment.applied
        )
        .unwrap();
    }

    /// Apply frames until `done`, looking at the rows after each.
    fn wait(&mut self, what: &str, limit: Duration, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + limit;
        while !done(self) {
            if Instant::now() >= deadline {
                self.record(what);
                panic!(
                    "{}: timed out waiting for {what}\n{}\n{}",
                    self.interface.name,
                    self.window.applied_rows().join("\n"),
                    self.report
                );
            }
            self.turn_loop();
        }
    }

    fn idle(&mut self, millis: u64) {
        let until = Instant::now() + Duration::from_millis(millis);
        while Instant::now() < until {
            self.turn_loop();
        }
    }

    /// Up to 20 ms of the window's loop.
    fn turn_loop(&mut self) {
        let before = self.window.applied_rows();
        let mut turns = 0;
        self.window
            .pump_until("a frame", default_timeout(), |window| {
                turns += 1;
                turns > 1 || window.applied_rows() != before
            })
            .unwrap();
        if self.window.applied_rows() != before {
            self.record("frame");
            self.compare(false);
        }
    }

    /// The session shows an empty composer.
    fn shows_empty_composer(&self) -> bool {
        let state = self.window.state();
        let (row, column) = state.cursor_position();
        state.cursor_is_visible()
            && column == self.column
            && self.window.applied_rows()[row].starts_with(self.interface.prompt)
    }

    fn line(&self) -> &str {
        &self.lines[self.lines.len() - 1]
    }

    /// Compare the drawn rows with what was typed, after a key or a frame.
    fn compare(&mut self, by_key: bool) {
        let moment = self.moment();
        if moment.drawn != moment.applied {
            let shown = moment.drawn.trim_end();
            // Text stops at the right edge, where the program wraps.
            let cut = self.column + shown.chars().count() >= COLS;
            let typed = self.versions.iter().any(|version| {
                let version = version.trim_end();
                version.ends_with(shown) || (cut && version.contains(shown))
            });
            if !typed {
                self.case.wrong.push(moment.drawn.clone());
            }
        }
        let length = moment.drawn.chars().count();
        if let Some((since, lost)) = self.lost {
            if length >= lost && !self.shows_empty_composer() {
                self.case.missing.push(moment.at - since);
                self.lost = None;
            }
        } else if let Some(early) = &self.early {
            let shorter = early.len() > moment.drawn.len() && early.starts_with(&moment.drawn);
            if shorter && !by_key {
                self.lost = Some((moment.at, early.chars().count()));
            }
        }
        self.early = (moment.drawn != moment.applied).then(|| moment.drawn.clone());
        if !self.shows_empty_composer() {
            let answered = &moment.applied;
            let done = self.unanswered.iter().rposition(|(_, line)| {
                let line = line.trim_end();
                !answered.is_empty() && line.ends_with(answered.as_str())
            });
            if let Some(done) = done {
                for (sent, _) in self.unanswered.drain(..=done) {
                    self.case.answers.push(moment.at - sent);
                }
            }
        }
    }

    fn sent(&mut self, what: &str) {
        let line = self.line().to_owned();
        self.versions.push(line);
        self.record(what);
        self.compare(true);
    }

    fn pause(&mut self) {
        self.turn += 1;
        self.idle(PAUSES[self.turn % PAUSES.len()]);
    }

    /// Returns whether the letter was drawn at once.
    fn letter(&mut self, typed: char) -> bool {
        let first = self.lines.len() == 1 && self.line().is_empty();
        let last = self.lines.len() - 1;
        self.lines[last].push(typed);
        self.window.key(&typed.to_string()).unwrap();
        let line = self.line().to_owned();
        self.unanswered.push((Instant::now(), line.clone()));
        let moment = self.moment();
        let drawn = moment.drawn != moment.applied
            && part(&line, &moment.drawn) == Some(line.chars().count());
        if typed != ' ' {
            self.case.letters += 1;
            self.case.at_once += usize::from(drawn);
            self.case.first += usize::from(first);
            self.case.first_at_once += usize::from(first && drawn);
        }
        self.sent(&format!("key {typed:?} at once {drawn}"));
        drawn
    }

    fn text(&mut self, text: &str) {
        for typed in text.chars() {
            self.letter(typed);
            self.pause();
        }
    }

    fn erase(&mut self, times: usize) {
        for _ in 0..times {
            self.window.backspace().unwrap();
            let last = self.lines.len() - 1;
            if self.lines[last].pop().is_none() && last > 0 {
                self.lines.pop();
            }
            self.unanswered.clear();
            self.lost = None;
            self.sent("key Backspace");
            self.pause();
        }
    }

    /// Delete everything, and wait for the empty composer and its count.
    fn clear(&mut self) {
        let rest = self.lines.iter().map(|line| line.chars().count() + 1);
        let rest = rest.sum::<usize>() - 1;
        self.erase(rest);
        self.settle();
    }

    fn settle(&mut self) {
        self.wait("an empty composer", default_timeout(), |live| {
            live.shows_empty_composer()
        });
        self.idle(1000);
        self.lines = vec![String::new()];
        self.versions = vec![String::new()];
        self.unanswered.clear();
        self.early = None;
        self.lost = None;
    }

    /// Wait until the session shows the whole line.
    fn answered(&mut self) {
        self.wait("the typed text", default_timeout(), |live| {
            let applied = live.moment().applied;
            let line = live.line().trim_end();
            !live.shows_empty_composer() && !applied.is_empty() && line.ends_with(&applied)
        });
    }

    /// An echo lifts the block of an earlier key such as Escape.
    fn prove(&mut self) {
        self.letter('a');
        self.answered();
        self.erase(1);
        self.settle();
        self.case = Case::default();
    }

    fn finish_case(&mut self, name: &str) {
        let case = std::mem::take(&mut self.case);
        assert!(case.letters > 0, "{name} typed nothing");
        let mut answers: Vec<_> = case.answers.iter().map(Duration::as_millis).collect();
        answers.sort_unstable();
        let answer = |part: usize| answers.get((answers.len().max(1) - 1) * part / 100);
        let report = format!(
            "{name}: {}/{} letters at once ({}%), first letters {}/{}, wrong {:?}, went missing \
             {:?}, answers median {:?} p90 {:?} max {:?} ms",
            case.at_once,
            case.letters,
            100 * case.at_once / case.letters,
            case.first_at_once,
            case.first,
            case.wrong,
            case.missing,
            answer(50),
            answer(90),
            answers.last(),
        );
        println!("{} {report}", self.interface.name);
        writeln!(self.report, "{report}").unwrap();
        {
            use std::io::Write;
            writeln!(self.log, "{report}").unwrap();
        }
        assert!(case.wrong.is_empty(), "{report}");
    }

    fn start_program(&mut self) {
        self.window.enter().unwrap();
        self.wait("an empty composer", ANSWER, |live| {
            live.shows_empty_composer() || live.window.shows("Yes, I trust")
        });
        if !self.shows_empty_composer() {
            // The directory is new and empty.
            self.window.enter().unwrap();
        }
        // Its start screen can still change.
        self.idle(4000);
        self.settle();
    }

    fn newline(&mut self) {
        if self.interface.program == "codex" {
            self.window.control('j').unwrap();
        } else {
            self.window.shift_enter().unwrap();
        }
        self.lines.push(String::new());
        self.early = None;
        self.lost = None;
        self.unanswered.clear();
        self.sent("key newline");
        self.pause();
    }

    fn submit(&mut self) {
        self.answered();
        self.window.enter().unwrap();
        self.lines = vec![String::new()];
        self.early = None;
        self.lost = None;
        self.unanswered.clear();
        self.sent("key Enter");
    }

    fn busy(&self) -> bool {
        self.window.shows("esc to interrupt") || self.window.shows("Esc to interrupt")
    }

    fn run(&mut self) {
        self.measure_round_trip();
        self.start_program();

        self.prove();
        for text in ["hello there", "/x", "@y", "#z", "hello again"] {
            self.text(text);
            self.idle(800);
            self.clear();
        }
        self.finish_case("first letters over the placeholder");

        for mark in ['!', '?'] {
            self.prove();
            self.window.key(&mark.to_string()).unwrap();
            self.record("mark");
            let moment = self.moment();
            assert_eq!(moment.drawn, moment.applied, "{mark} was drawn");
            self.idle(1500);
            if mark == '!' || self.interface.program == "codex" {
                self.window.backspace().unwrap();
            } else {
                self.window.escape().unwrap();
            }
            self.idle(1000);
            self.settle();
            // Whatever came before it, no letter may be wrong.
            self.text("ok");
            self.clear();
            self.finish_case(&format!("after {mark:?} and its end"));
        }

        self.prove();
        self.text("/re");
        self.idle(800);
        self.clear();
        self.finish_case("slash menu");

        self.prove();
        self.text("a line that is long enough to wrap at the edge of this pane and goes on");
        self.erase(20);
        self.text("once more behind it");
        self.answered();
        self.finish_case("wrapped line");
        self.clear();

        self.prove();
        self.text("hello");
        self.erase(5);
        self.text("world");
        self.answered();
        self.finish_case("deleted and typed again");
        self.clear();

        self.prove();
        self.text("one");
        self.newline();
        self.text("two three");
        self.answered();
        self.finish_case("newline");
        self.clear();

        self.prove();
        self.window.escape().unwrap();
        self.record("key Escape");
        self.idle(1000);
        assert!(!self.letter('b'), "drawn before its echo after Escape");
        self.answered();
        self.erase(1);
        self.settle();
        self.text("cd");
        let case = &self.case;
        assert_eq!((case.first, case.first_at_once), (2, 1));
        self.clear();
        self.finish_case("after Escape, with one echo in between");

        self.prove();
        self.text("Count from 1 to 200, one number per line. Plain text only, no tools.");
        self.finish_case("prompt");
        self.submit();
        // The next message, typed while the program writes its answer.
        self.wait("the emptied composer", default_timeout(), |live| {
            live.shows_empty_composer()
        });
        self.idle(1000);
        let mut during = 0;
        for words in [
            "this is typed",
            " while the",
            " answer runs",
            " on the screen",
        ] {
            if self.busy() {
                during += 1;
            }
            self.text(words);
            self.erase(3);
        }
        assert!(during > 0, "the program wrote nothing meanwhile");
        self.answered();
        self.finish_case(&format!("during output ({during} of 4 parts)"));
        self.clear();
        self.wait("the end of the answer", ANSWER, |live| !live.busy());
        self.idle(1500);

        self.prove();
        self.text("Say only the word fine.");
        self.submit();
        self.wait("the emptied composer", default_timeout(), |live| {
            live.shows_empty_composer()
        });
        self.idle(700);
        self.case = Case::default();
        self.text("next message");
        self.answered();
        self.finish_case("next message after Enter");
        self.clear();
        self.wait("the end of the answer", ANSWER, |live| !live.busy());
        println!("{}\n{}", self.interface.name, self.report);
    }
}

fn check(interface: Interface) {
    Live::open(interface).run();
}

fn claude(name: &'static str, tui: &str) -> Interface {
    Interface {
        name,
        prompt: '❯',
        program: "claude",
        args: ["--safe-mode", "--tools", "", "--settings"]
            .map(str::to_owned)
            .into_iter()
            .chain([format!(r#"{{"tui":"{tui}"}}"#)])
            .collect(),
    }
}

#[test]
#[ignore = "needs a signed-in Claude and submits two prompts"]
fn claude_inline() {
    check(claude("claude-inline", "default"));
}

#[test]
#[ignore = "needs a signed-in Claude and submits two prompts"]
fn claude_fullscreen() {
    check(claude("claude-fullscreen", "fullscreen"));
}

#[test]
#[ignore = "needs a signed-in Codex and submits two prompts"]
fn codex() {
    check(Interface {
        name: "codex",
        prompt: '›',
        program: "codex",
        args: [
            "--no-daemon",
            "--disable",
            "hooks",
            "--sandbox",
            "read-only",
            "--ask-for-approval",
            "never",
            "-c",
            r#"projects."{project}".trust_level="trusted""#,
        ]
        .map(str::to_owned)
        .to_vec(),
    });
}
