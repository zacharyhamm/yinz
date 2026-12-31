use crate::{screen::ScreenInstruction, thread_bus::ThreadSenders, ClientId};
use yinz_runtime::channels::{unbounded, Shutdown};

#[test]
fn reconfigure_queues_plugin_settings_before_screen_mode_updates() {
    use crate::plugins::PluginInstruction;
    use crossbeam::channel::{bounded, select};
    use yinz_config::config::Config;

    let (plugin_tx, plugin_rx) = bounded(0);
    let (screen_tx, screen_rx) = bounded(0);
    let shutdown = Shutdown::default();
    let senders = ThreadSenders {
        to_plugin: Some(shutdown.sender(plugin_tx)),
        to_screen: Some(shutdown.sender(screen_tx)),
        ..ThreadSenders::sink()
    };
    let client = ClientId::new(2);
    let config = Config::from_default_assets().unwrap();
    let keybinds = config.keybinds.clone();
    let timeout = yinz_test_support::default_timeout();
    std::thread::scope(|scope| {
        scope.spawn(move || senders.reconfigure_threads(vec![(client, config)], None, None, false));
        // The screen can immediately enqueue a ModeUpdate when its reconfigure send completes.
        let first = select! {
            recv(plugin_rx) -> message => message.unwrap().0,
            recv(screen_rx) -> _ => panic!("screen reconfigured before the plugin snapshot"),
            default(timeout) => panic!("configuration was not sent"),
        };
        assert!(matches!(
            first,
            PluginInstruction::Reconfigure { client_id, keybinds: Some(keys), .. }
                if client_id == client && keys == keybinds
        ));
        assert!(matches!(
            screen_rx.recv_timeout(timeout).unwrap().0,
            ScreenInstruction::Reconfigure { client_id, keybinds: keys, .. }
                if client_id == client && keys == keybinds
        ));
        assert!(matches!(
            plugin_rx.recv_timeout(timeout).unwrap().0,
            PluginInstruction::ReconcileBackgroundPlugins { .. }
        ));
        drop(screen_rx);
        drop(plugin_rx);
    });
}

#[test]
fn a_screen_queue_with_space_needs_no_blocking_worker() {
    let (sender, receiver) = yinz_runtime::channels::bounded(1);
    let senders = ThreadSenders {
        to_screen: Some(Shutdown::default().sender(sender)),
        ..Default::default()
    };
    // No Tokio runtime here, so spawning a blocking task would fail.
    futures_lite::future::block_on(senders.send_to_screen_async(ScreenInstruction::Render))
        .unwrap();
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        ScreenInstruction::Render
    ));
}

#[tokio::test]
async fn save_session_preserves_delivery_errors_during_shutdown() {
    let shutdown = Shutdown::default();
    let (sender, receiver) = unbounded();
    let senders = ThreadSenders {
        to_screen: Some(shutdown.sender(sender)),
        ..Default::default()
    };
    let client_id = ClientId::new(1);
    shutdown.begin();

    senders
        .send_to_screen(ScreenInstruction::SaveSession(client_id, None))
        .unwrap();
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        ScreenInstruction::SaveSession(id, None) if id == client_id
    ));

    drop(receiver);
    assert!(senders
        .send_to_screen(ScreenInstruction::SaveSession(client_id, None))
        .is_err());
    assert!(senders.send_to_screen(ScreenInstruction::Render).is_ok());
    assert!(senders
        .send_to_screen_async(ScreenInstruction::SaveSession(client_id, None))
        .await
        .is_err());
    assert!(senders
        .send_to_screen_async(ScreenInstruction::Render)
        .await
        .is_ok());
}

#[test]
fn shutdown_keeps_background_jobs_until_plugins_finish() {
    use crate::background_jobs::BackgroundJob;
    let (sender, receiver) = unbounded();
    let senders = ThreadSenders {
        to_background_jobs: Some(Shutdown::default().sender(sender)),
        ..Default::default()
    }
    .or_sink();
    senders.exit_threads(|| {}, || assert!(receiver.try_recv().is_err()));
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        BackgroundJob::Exit
    ));
}

#[test]
fn detached_senders_do_not_retain_session_ownership() {
    use std::sync::Arc;
    use yinz_ipc::session_ownership::SessionOwnership;

    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("session");
    let ownership = Arc::new(SessionOwnership::acquire(&socket).unwrap().unwrap());
    let senders = ThreadSenders {
        session_ownership: Some(Arc::downgrade(&ownership)),
        ..Default::default()
    };
    let detached = senders.clone();
    assert!(SessionOwnership::acquire(&socket).unwrap().is_none());
    ownership.shutdown().unwrap();
    drop(ownership);
    assert!(SessionOwnership::acquire(&socket).unwrap().is_some());
    assert!(detached.session_ownership.unwrap().upgrade().is_none());
}

#[test]
fn sink_senders_follow_production_semantics_and_drain_until_dropped() {
    use crate::pty::PtyInstruction;
    use crate::pty_writer::PtyWriteInstruction;
    use std::time::Duration;
    let (senders, exit_signal) = ThreadSenders::sink_with_exit_signal();
    // Best-effort and required sends both reach an open channel.
    senders.send_to_screen(ScreenInstruction::Render).unwrap();
    senders
        .send_to_screen(ScreenInstruction::SaveSession(ClientId::new(1), None))
        .unwrap();
    senders.send_to_pty(PtyInstruction::Exit).unwrap();
    senders
        .send_to_pty_writer(PtyWriteInstruction::Exit)
        .unwrap();
    // A channel a test replaces with its own reports a closed receiver as an error.
    let mut replaced = senders.clone();
    let (to_screen, receiver) = unbounded();
    replaced.replace_to_screen(Shutdown::default().sender(to_screen));
    drop(receiver);
    assert!(replaced.send_to_screen(ScreenInstruction::Render).is_err());
    drop(replaced);
    // The drain thread keeps running while any clone of a sink sender is alive.
    let clone = senders.clone();
    drop(senders);
    assert!(matches!(
        exit_signal.recv_timeout(Duration::from_millis(50)),
        Err(yinz_runtime::channels::RecvTimeoutError::Timeout)
    ));
    clone.send_to_screen(ScreenInstruction::Render).unwrap();
    drop(clone);
    assert!(matches!(
        exit_signal.recv_timeout(Duration::from_secs(30)),
        Err(yinz_runtime::channels::RecvTimeoutError::Disconnected)
    ));
}

#[test]
fn or_sink_keeps_existing_channels_and_fills_the_missing_ones() {
    let (sender, receiver) = unbounded();
    let senders = ThreadSenders {
        to_screen: Some(Shutdown::default().sender(sender)),
        ..Default::default()
    }
    .or_sink();
    senders.send_to_screen(ScreenInstruction::Render).unwrap();
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        ScreenInstruction::Render
    ));
    senders
        .send_to_pty(crate::pty::PtyInstruction::Exit)
        .unwrap();
    senders
        .send_to_background_jobs(crate::background_jobs::BackgroundJob::Exit)
        .unwrap();
}

#[test]
fn detached_senders_discard_best_effort_sends_and_refuse_required_ones() {
    use crate::plugins::{PluginId, PluginInstruction};
    use crate::pty_writer::PtyWriteInstruction;
    use yinz_types::internal_ids::TerminalId;
    let senders = ThreadSenders::detached();
    // What a scratch grid's relayout sends: pty and plugin resizes.
    senders
        .send_to_pty_writer(PtyWriteInstruction::ResizePty(
            TerminalId::new(1),
            80,
            24,
            None,
            None,
        ))
        .unwrap();
    senders
        .send_to_pty_writer(PtyWriteInstruction::StartCachingResizes)
        .unwrap();
    senders
        .send_to_plugin(PluginInstruction::Resize(PluginId::new(1), 80, 24))
        .unwrap();
    senders.send_to_screen(ScreenInstruction::Render).unwrap();
    senders
        .send_to_screen(ScreenInstruction::PtyBytes(TerminalId::new(1), vec![b'x']))
        .unwrap();
    senders
        .send_to_background_jobs(crate::background_jobs::BackgroundJob::Exit)
        .unwrap();
    // A required send still reports that nothing received it.
    assert!(senders
        .send_to_screen(ScreenInstruction::SaveSession(ClientId::new(1), None))
        .is_err());
}
