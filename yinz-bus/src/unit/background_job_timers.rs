use super::*;
use yinz_runtime::channels::{unbounded, Receiver, SenderWithContext};
use yinz_types::diagnostics::ErrorContext;
use yinz_types::internal_ids::{TabId, TerminalId};

struct Worker {
    runtime: Arc<tokio::runtime::Runtime>,
    jobs: Option<SenderWithContext<BackgroundJob>>,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
    server: Receiver<(ServerInstruction, ErrorContext)>,
    screen: Receiver<(ScreenInstruction, ErrorContext)>,
    pty: Receiver<(PtyInstruction, ErrorContext)>,
    plugin: Receiver<(PluginInstruction, ErrorContext)>,
    pacing: Arc<crate::render_pacing::RenderPacing>,
}

impl Worker {
    fn new() -> Self {
        Self::with_save_interval(1)
    }

    fn with_save_interval(seconds: u64) -> Self {
        let interval = SerializationInterval::try_from(seconds).unwrap();
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap(),
        );
        let (jobs, receiver) = unbounded();
        let (screen, screen_rx) = unbounded();
        let (server, server_rx) = unbounded();
        let (pty, pty_rx) = unbounded();
        let (plugin, plugin_rx) = unbounded();
        let bus = Bus::new(
            vec![receiver],
            Some(&SenderWithContext::new(screen)),
            Some(&SenderWithContext::new(pty)),
            Some(&SenderWithContext::new(plugin)),
            Some(&SenderWithContext::new(server)),
            None,
            None,
            None,
        );
        let pacing = bus.senders.render_pacing.clone();
        let worker_runtime = runtime.clone();
        let thread = std::thread::spawn(move || {
            let _clock = worker_runtime.enter();
            background_jobs_with_runtime(bus, Some(interval), true, &worker_runtime)
        });
        let worker = Self {
            runtime,
            jobs: Some(SenderWithContext::new(jobs)),
            thread: Some(thread),
            screen: screen_rx,
            server: server_rx,
            pty: pty_rx,
            plugin: plugin_rx,
            pacing,
        };
        worker.sync();
        worker
    }

    fn send(&self, job: BackgroundJob) {
        self.jobs.as_ref().unwrap().send(job).unwrap();
        self.sync();
    }

    fn sync(&self) {
        // This synchronous reply acknowledges all preceding jobs before driving their timers.
        self.jobs
            .as_ref()
            .unwrap()
            .send(BackgroundJob::ReportLayoutInfo(Default::default()))
            .unwrap();
        assert!(matches!(
            self.plugin
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
                .0,
            PluginInstruction::UpdateSessionSaveTime(_)
        ));
        self.runtime.block_on(tokio::task::yield_now());
    }

    fn advance(&self, milliseconds: u64) {
        self.runtime.block_on(async {
            tokio::time::advance(Duration::from_millis(milliseconds)).await;
            tokio::task::yield_now().await;
        });
    }

    fn screen_events(&self) -> Vec<ScreenInstruction> {
        self.screen.try_iter().map(|(event, _)| event).collect()
    }

    fn stop(&mut self, disconnect: bool) {
        if !disconnect {
            self.jobs
                .as_ref()
                .unwrap()
                .send(BackgroundJob::Exit)
                .unwrap();
        }
        self.jobs.take();
        assert_eq!(
            self.thread.take().unwrap().join().unwrap().is_err(),
            disconnect
        );
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(jobs) = self.jobs.take() {
            let _ = jobs.send(BackgroundJob::Exit);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

const A: PaneId = PaneId::Terminal(TerminalId::new(1));
const B: PaneId = PaneId::Terminal(TerminalId::new(2));
const C: PaneId = PaneId::Terminal(TerminalId::new(3));
const TAB: TabId = TabId::new(1);
const HALF_FLASH: u64 = FLASH_DURATION_MS / 2 + 1;

#[test]
fn stopping_one_pane_keeps_the_other_batch_timers() {
    let worker = Worker::new();
    worker.send(BackgroundJob::FlashPaneBell(vec![A, B]));
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::FlashPaneFrameColor(panes)] if panes == &[A, B]
    ));
    worker.advance(HALF_FLASH);
    worker.send(BackgroundJob::StopFlashPaneBell(vec![A]));
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::ClearPaneFrameColorOverride(None, panes)] if panes == &[A]
    ));
    worker.advance(HALF_FLASH);
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::ClearPaneFrameColorOverride(None, panes)] if panes == &[B]
    ));
}

#[test]
fn overlapping_batches_only_clear_panes_they_still_own() {
    let worker = Worker::new();
    worker.send(BackgroundJob::FlashPaneBell(vec![A, B]));
    worker.advance(HALF_FLASH);
    worker.send(BackgroundJob::FlashPaneBell(vec![B, C]));
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::FlashPaneFrameColor(first), ScreenInstruction::FlashPaneFrameColor(second)]
            if first == &[A, B] && second == &[B, C]
    ));
    worker.advance(HALF_FLASH);
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::ClearPaneFrameColorOverride(None, panes)] if panes == &[A]
    ));
    worker.advance(HALF_FLASH);
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::ClearPaneFrameColorOverride(None, panes)] if panes == &[B, C]
    ));
}

#[test]
fn repeated_pane_flashes_last_until_the_latest_timer() {
    let worker = Worker::new();
    for _ in 0..2 {
        worker.send(BackgroundJob::FlashPaneBell(vec![A]));
        assert!(matches!(
            worker.screen_events().as_slice(),
            [ScreenInstruction::FlashPaneFrameColor(panes)] if panes == &[A]
        ));
        worker.advance(HALF_FLASH);
        assert!(worker.screen_events().is_empty());
    }
    worker.advance(HALF_FLASH);
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::ClearPaneFrameColorOverride(None, panes)] if panes == &[A]
    ));
}

#[test]
fn repeated_tab_flashes_last_until_the_latest_timer() {
    let worker = Worker::new();
    for _ in 0..2 {
        worker.send(BackgroundJob::FlashTabBell(TAB));
        assert!(matches!(
            worker.screen_events().as_slice(),
            [ScreenInstruction::SetTabBellFlash(TAB, true)]
        ));
        worker.advance(HALF_FLASH);
        assert!(worker.screen_events().is_empty());
    }
    worker.advance(HALF_FLASH);
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::SetTabBellFlash(TAB, false)]
    ));
}

#[test]
fn stopped_flashes_cannot_restart_when_their_timer_first_runs() {
    let worker = Worker::new();
    for job in [
        BackgroundJob::FlashPaneBell(vec![A]),
        BackgroundJob::FlashTabBell(TAB),
        BackgroundJob::StopFlashPaneBell(vec![A]),
        BackgroundJob::StopFlashTabBell(TAB),
    ] {
        worker.jobs.as_ref().unwrap().send(job).unwrap();
    }
    worker.sync();
    assert!(matches!(
        worker.screen_events().as_slice(),
        [ScreenInstruction::FlashPaneFrameColor(started),
         ScreenInstruction::SetTabBellFlash(TAB, true),
         ScreenInstruction::ClearPaneFrameColorOverride(None, stopped),
         ScreenInstruction::SetTabBellFlash(TAB, false)]
            if started == &[A] && stopped == &[A]
    ));
    worker.advance(FLASH_DURATION_MS + 1);
    assert!(worker.screen_events().is_empty());
}

#[test]
fn the_save_interval_does_not_change_working_directory_refreshes() {
    let worker = Worker::with_save_interval(3);
    for second in 1..=6 {
        worker.advance(1001);
        assert!(
            worker
                .pty
                .try_iter()
                .any(|(event, _)| matches!(event, PtyInstruction::UpdateAndReportCwds)),
            "missing refresh after {second} seconds"
        );
        let events = worker.screen_events();
        if second % 3 == 0 {
            assert!(matches!(
                events.as_slice(),
                [ScreenInstruction::SerializeLayoutForResurrection]
            ));
        } else {
            assert!(events.is_empty(), "early save after {second} seconds");
        }
    }
}

#[test]
fn periodic_tasks_are_joined_on_exit_and_receive_error() {
    for disconnect in [false, true] {
        let mut worker = Worker::new();
        worker.advance(1001);
        assert!(matches!(
            worker.screen_events().as_slice(),
            [ScreenInstruction::SerializeLayoutForResurrection]
        ));
        let events: Vec<_> = worker.pty.try_iter().map(|(event, _)| event).collect();
        assert!(events
            .iter()
            .any(|event| matches!(event, PtyInstruction::UpdateAndReportCwds)));
        assert!(events
            .iter()
            .any(|event| matches!(event, PtyInstruction::PollAgentThemes)));
        worker.stop(disconnect);
        assert_eq!(worker.runtime.metrics().num_alive_tasks(), 0);
        worker.advance(5000);
        assert!(worker.screen_events().is_empty());
        assert!(worker.pty.try_recv().is_err());
    }
}

#[test]
fn shutdown_cancels_flashes_animation_pings_and_palette_on_both_paths() {
    for disconnect in [false, true] {
        let mut worker = Worker::new();
        worker.send(BackgroundJob::FlashPaneBell(vec![A, B]));
        worker.send(BackgroundJob::FlashTabBell(TAB));
        worker.send(BackgroundJob::StartAnimationClock(Duration::from_millis(
            50,
        )));
        worker.send(BackgroundJob::StartNestedGuestPing(A));
        assert!(matches!(
            worker.screen_events().as_slice(),
            [ScreenInstruction::FlashPaneFrameColor(panes),
             ScreenInstruction::SetTabBellFlash(TAB, true),
             ScreenInstruction::AnimationTick,
             ScreenInstruction::NestedGuestPingTick { pane_id: A }]
                if panes == &[A, B]
        ));
        // Queue the palette before shutdown without driving a scan of real session directories.
        worker
            .jobs
            .as_ref()
            .unwrap()
            .send(BackgroundJob::WatchCommandPaletteSessions(true))
            .unwrap();
        worker.stop(disconnect);
        worker.advance(crate::nested_guest::ping_interval_ms().max(FLASH_DURATION_MS) + 1001);
        assert!(worker.screen_events().is_empty());
        assert_eq!(worker.runtime.metrics().num_alive_tasks(), 0);
    }
}

#[test]
fn attachment_generation_hover_timeouts_have_independent_deadlines() {
    use yinz_types::render_negotiation::AttachmentGeneration;
    let worker = Worker::new();
    let old = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    let new = ClientId::for_attachment(1, AttachmentGeneration([2; 16]));
    let clears = || {
        worker
            .server
            .try_iter()
            .filter_map(|(op, _)| match op {
                ServerInstruction::ClearMouseHelpText(client) => Some(client),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    worker.send(BackgroundJob::ClearHelpText { client_id: old });
    worker.advance(HELP_TEXT_DEBOUNCE_DURATION / 2);
    worker.send(BackgroundJob::ClearHelpText { client_id: new });
    worker.advance(HELP_TEXT_DEBOUNCE_DURATION / 2 + 1);
    assert_eq!(clears(), vec![old]);
    worker.advance(HELP_TEXT_DEBOUNCE_DURATION / 2);
    assert_eq!(clears(), vec![new]);
}

impl Worker {
    fn render_passes(&self) -> usize {
        self.screen_events()
            .iter()
            .filter(|event| matches!(event, ScreenInstruction::RenderToClients))
            .count()
    }

    fn type_input(&self) {
        let _clock = self.runtime.enter();
        self.pacing.input_typed(tokio::time::Instant::now());
    }

    fn hold_pass_back(&self) -> bool {
        let _clock = self.runtime.enter();
        self.pacing.hold_pass_back(tokio::time::Instant::now())
    }

    fn finish_pass(&self) {
        let _clock = self.runtime.enter();
        self.pacing.pass_finished(tokio::time::Instant::now());
    }

    /// Requests a render now and every millisecond, finishing passes at once, and returns how
    /// many ran.
    fn stream(&self, milliseconds: usize) -> usize {
        let mut passes = 0;
        for _ in 0..milliseconds {
            self.send(BackgroundJob::RenderToClients);
            self.advance(1);
            let sent = self.render_passes();
            if sent > 0 {
                self.finish_pass();
            }
            passes += sent;
        }
        passes
    }
}

#[test]
fn the_echo_of_typed_input_gets_one_prompt_pass() {
    let worker = Worker::new();
    for _ in 0..3 {
        worker.type_input();
        worker.send(BackgroundJob::RenderToClients);
        assert_eq!(worker.render_passes(), 0);
        worker.advance(2);
        assert_eq!(worker.render_passes(), 1);
        worker.finish_pass();
        worker.advance(50);
        assert_eq!(worker.render_passes(), 0, "nothing asked for a second pass");
    }
}

#[test]
fn a_completed_image_advances_an_already_waiting_render() {
    for timer_first in [true, false] {
        let worker = Worker::new();
        let _clock = worker.runtime.enter();
        worker.send(BackgroundJob::RenderToClients);
        worker.advance(3);
        assert_eq!(worker.render_passes(), 0);
        worker.pacing.image_updated(tokio::time::Instant::now());
        if timer_first {
            // Drive the wake before the screen queues its request, with time still at 3 ms.
            worker.sync();
            assert_eq!(worker.render_passes(), 0);
        }
        // Both jobs have been processed before the paused clock crosses the quiet deadline.
        worker.send(BackgroundJob::RenderToClients);
        worker.advance(2);
        assert_eq!(worker.render_passes(), 1);
        worker.finish_pass();
        worker.advance(10);
        assert_eq!(worker.render_passes(), 0);
    }
}

#[test]
fn a_redraw_in_two_parts_gets_one_pass() {
    // `clear; ls` in a loop: nobody typed, and the listing follows the clear after a pause.
    let worker = Worker::new();
    for _ in 0..3 {
        worker.send(BackgroundJob::RenderToClients);
        worker.advance(6);
        assert_eq!(worker.render_passes(), 0, "only the clear has arrived");
        worker.send(BackgroundJob::RenderToClients);
        worker.advance(5);
        assert_eq!(worker.render_passes(), 1);
        worker.finish_pass();
        worker.advance(50);
        assert_eq!(worker.render_passes(), 0);
    }
}

#[test]
fn a_pass_held_back_for_a_redraw_runs_once_when_the_echo_has_waited_long_enough() {
    // A command typed at a prompt clears the screen just after the pass for the echo of Enter
    // was sent. Its own request arrives before or after the pass is held back.
    for heard_first in [true, false] {
        let worker = Worker::new();
        worker.type_input();
        worker.send(BackgroundJob::RenderToClients);
        worker.advance(2);
        assert_eq!(worker.render_passes(), 1);
        worker.pacing.redraw_started();
        if heard_first {
            worker.send(BackgroundJob::RenderToClients);
            worker.advance(1);
        }
        assert!(worker.hold_pass_back());
        worker.send(BackgroundJob::RenderToClients);
        worker.finish_pass();
        worker.advance(if heard_first { 6 } else { 7 });
        assert_eq!(worker.render_passes(), 0);
        worker.advance(2);
        assert_eq!(worker.render_passes(), 1, "10 ms after the echo");
        assert!(!worker.hold_pass_back());
        worker.finish_pass();
        worker.advance(50);
        assert_eq!(worker.render_passes(), 0);
    }
}

#[test]
fn render_requests_made_together_share_one_pass() {
    let worker = Worker::new();
    worker.type_input();
    for _ in 0..5 {
        worker.send(BackgroundJob::RenderToClients);
    }
    worker.advance(2);
    assert_eq!(worker.render_passes(), 1);
    worker.finish_pass();
    worker.advance(50);
    assert_eq!(worker.render_passes(), 0);
}

#[test]
fn streaming_output_renders_at_the_repaint_delay() {
    let worker = Worker::new();
    let passes = worker.stream(100);
    assert!((8..=10).contains(&passes), "{passes} passes in 100 ms");
}

#[test]
fn a_render_pass_that_asks_for_another_does_not_spin() {
    // What a blocked screen does: each pass ends by asking for the next.
    let worker = Worker::new();
    worker.send(BackgroundJob::RenderToClients);
    let mut passes = 0;
    for _ in 0..100 {
        worker.advance(1);
        if worker.render_passes() > 0 {
            passes += 1;
            worker.send(BackgroundJob::RenderToClients);
            worker.finish_pass();
        }
    }
    assert!((8..=11).contains(&passes), "{passes} passes in 100 ms");
}
