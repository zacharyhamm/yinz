//! Viewers whose own size differs from the pane's, because they read it in compact text.
use super::*;
use crate::plugin_map::ClientSize;

const A: ClientId = ClientId::new(1);
const B: ClientId = ClientId::new(2);

/// One frame: whom it is for, the size it draws, and the size it says it was drawn at.
type Drawn = (ClientId, String, Option<ClientSize>);

fn at_pane(client: ClientId, size: &str) -> Drawn {
    (client, format!("size {size}"), None)
}

fn at_own(client: ClientId, (columns, rows): ClientSize) -> Drawn {
    let drawn = format!("size {rows}x{columns}");
    (client, drawn, Some((columns, rows)))
}

impl TestBridge {
    /// Resize as the screen does for one viewer, without waiting for the frame.
    fn size_client(&mut self, plugin: PluginId, client: ClientId, size: Option<ClientSize>) {
        self.bridge
            .resize_client(plugin, client, size, None)
            .unwrap();
    }

    fn size_pane(&mut self, plugin: PluginId, columns: usize, rows: usize) {
        let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
        self.bridge
            .resize_plugin(plugin, columns, rows, shutdown)
            .unwrap();
    }

    /// The frames sent since the last call. Panics if a plugin reported an error meanwhile.
    fn drawn(&self, plugin: PluginId) -> Vec<Drawn> {
        self.settle(plugin);
        let mut drawn = vec![];
        for (instruction, _) in self.receiver::<ScreenInstruction>().try_iter() {
            let assets = match instruction {
                ScreenInstruction::PluginBytes(assets) => assets,
                ScreenInstruction::UpdatePluginLoadingStage(_, stage) => {
                    assert!(!stage.is_error(), "{stage:?}");
                    continue;
                },
                _ => continue,
            };
            for asset in assets.into_iter().filter(|a| a.plugin_id == plugin) {
                let bytes = String::from_utf8_lossy(&asset.bytes).into_owned();
                if let Some(start) = bytes.find("size ") {
                    let end = start + bytes[start..].find(';').unwrap();
                    let size = bytes[start..end].to_owned();
                    drawn.push((asset.client_id, size, asset.client_size));
                }
            }
        }
        drawn
    }

    /// Nothing keeps a size for any viewer of `plugin`.
    fn keeps_no_sizes(&self, plugin: PluginId) -> bool {
        let map = self.bridge.plugin_map.lock().unwrap();
        map.client_sizes(plugin).is_empty()
            && map
                .resize_targets(plugin)
                .iter()
                .all(|(_, _, slot)| slot.sizes().clients.is_empty())
    }

    fn running(&self, plugin: PluginId, client: Option<ClientId>) -> Arc<Mutex<RunningPlugin>> {
        self.bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, client)
            .unwrap()
    }

    fn keeps_frame(&self, plugin: PluginId, client: ClientId, rows: usize, columns: usize) -> bool {
        let running = self.running(plugin, None);
        let running = running.lock().unwrap();
        running.kept_frame(client, rows, columns).is_some()
    }

    fn attach(&mut self, clients: &[ClientId]) {
        let session = self.bridge.senders.session.clone();
        for client in clients {
            session.register_attachment(*client);
        }
    }

    /// The client's connection ends, which the screen and the server see before this thread.
    fn detach(&mut self, client: ClientId) {
        self.bridge.senders.session.retire_attachment(client);
        self.bridge.remove_client(client);
    }

    /// A plugin with an instance per client that draws its size.
    fn unshared(&mut self, clients: &[ClientId]) -> PluginId {
        for client in clients {
            self.bridge.add_client(*client).unwrap();
        }
        let plugin = PluginId::new(1);
        for client in clients {
            let context = self.peer_context(1, client.get(), "size");
            self.load(context).unwrap();
        }
        let _ = self.drawn(plugin);
        plugin
    }
}

#[test]
fn client_size_draws_each_viewer_of_a_shared_plugin_at_its_own() {
    for (owner, other) in [(A, B), (B, A)] {
        let mut test = TestBridge::new();
        let plugin = a_shared_plugin_that_draws_its_size(&mut test, owner, &[owner, other]);
        let _ = test.drawn(plugin);
        test.size_client(plugin, A, Some((120, 15)));
        let mut drawn = test.drawn(plugin);
        drawn.sort();
        assert_eq!(drawn, [at_own(A, (120, 15)), at_pane(B, "10x80")]);
        test.size_client(plugin, B, Some((60, 5)));
        let mut drawn = test.drawn(plugin);
        drawn.sort();
        assert_eq!(drawn, [at_own(A, (120, 15)), at_own(B, (60, 5))]);
        // The same size again owes nothing.
        test.size_client(plugin, B, Some((60, 5)));
        assert_eq!(test.drawn(plugin), []);
        test.size_client(plugin, A, None);
        let mut drawn = test.drawn(plugin);
        drawn.sort();
        assert_eq!(drawn, [at_pane(A, "10x80"), at_own(B, (60, 5))]);
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

/// One frame per client cannot vary: the executor is held across all the resizes, so a single
/// job draws them.
#[test]
fn client_size_and_pane_resizes_share_one_job() {
    let mut test = TestBridge::new();
    let plugin = a_shared_plugin_that_draws_its_size(&mut test, A, &[A, B]);
    let _ = test.drawn(plugin);
    let release = test.hold_executor(plugin);
    test.size_client(plugin, B, Some((50, 20)));
    test.size_pane(plugin, 30, 10);
    test.size_client(plugin, B, Some((60, 20)));
    test.size_pane(plugin, 31, 10);
    release.send(()).unwrap();
    assert_eq!(
        test.drawn(plugin),
        [at_pane(A, "10x31"), at_own(B, (60, 20))]
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn client_size_reaches_only_that_viewers_unshared_instance() {
    let mut test = TestBridge::new();
    let plugin = test.unshared(&[A, B]);
    test.size_client(plugin, B, Some((50, 20)));
    assert_eq!(test.drawn(plugin), [at_own(B, (50, 20))]);
    for (client, _, slot) in test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .resize_targets(plugin)
    {
        let own = slot.sizes().clients;
        assert_eq!(own.contains_key(&B), client == B);
        assert_eq!(own.len(), usize::from(client == B));
    }
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn client_size_set_before_a_load_and_during_a_reload_is_drawn() {
    let mut test = TestBridge::new();
    for client in [A, B] {
        test.bridge.add_client(client).unwrap();
    }
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "size", "pane");
    let mut run =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
            .unwrap();
    run.configuration.insert("shared", "true");
    let next = PluginId::new(test.bridge.next_plugin_id);
    test.bridge.plugin_executor.register_plugin(next);
    let release = test.hold_executor(next);
    let (plugin, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 10, cols: 80 },
            None,
            false,
            Some(A),
            shown(),
        )
        .unwrap();
    assert_eq!(plugin, next);
    test.size_client(plugin, B, Some((50, 20)));
    release.send(()).unwrap();
    test.finish_reload(plugin);
    let of_b = |drawn: Vec<Drawn>| -> Vec<Drawn> {
        drawn.into_iter().filter(|(to, ..)| *to == B).collect()
    };
    let drawn = of_b(test.drawn(plugin));
    assert!(!drawn.is_empty());
    assert!(drawn.iter().all(|frame| *frame == at_own(B, (50, 20))));

    // Kept without being sent again.
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    test.finish_reload(plugin);
    let drawn = of_b(test.drawn(plugin));
    assert!(!drawn.is_empty());
    assert!(drawn.iter().all(|frame| *frame == at_own(B, (50, 20))));

    let release = test.hold_executor(plugin);
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    test.size_client(plugin, B, Some((60, 20)));
    release.send(()).unwrap();
    test.finish_reload(plugin);
    let drawn = of_b(test.drawn(plugin));
    assert!(!drawn.is_empty());
    assert!(drawn.iter().all(|frame| *frame == at_own(B, (60, 20))));
    test.bridge.unload_plugin(plugin).unwrap();
    assert!(test.keeps_no_sizes(plugin));
    // A size that crossed the unload is not kept either.
    test.size_client(plugin, B, Some((50, 20)));
    assert!(test.keeps_no_sizes(plugin));
}

/// The screen can name a viewer's size before this thread has added the viewer, or while its
/// instance is loading.
#[test]
fn client_size_set_around_an_attach_is_drawn() {
    for before in [true, false] {
        let mut test = TestBridge::new();
        test.bridge.add_client(A).unwrap();
        let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "size", "pane");
        let url = format!("file:{}", path.display());
        let run = yinz_runtime::plugin_location::run_plugin_from_url(&url).unwrap();
        let (plugin, _) = test
            .bridge
            .load_plugin(
                &Some(run),
                None,
                Size { rows: 10, cols: 80 },
                None,
                false,
                Some(A),
                shown(),
            )
            .unwrap();
        test.finish_reload(plugin);
        let _ = test.drawn(plugin);
        if before {
            test.size_client(plugin, B, Some((50, 20)));
            assert_eq!(test.drawn(plugin), []);
        }
        let release = test.hold_executor(plugin);
        test.bridge.add_client(B).unwrap();
        if !before {
            test.size_client(plugin, B, Some((50, 20)));
        }
        release.send(()).unwrap();
        test.finish_reload(plugin);
        let drawn = test.drawn(plugin);
        assert!(drawn.contains(&at_own(B, (50, 20))), "{drawn:?}");
        assert!(drawn.iter().all(|(client, _, size)| match *client {
            B => *size == Some((50, 20)),
            _ => size.is_none(),
        }));
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

/// A layout loads its plugins before it knows how large their panes are, so the first size comes
/// while the plugin loads, and the end of that load gives it to the instances there are. A viewer
/// whose own instance is still starting then is drawn at it too: the screen does not send again
/// a size it has already sent.
#[test]
fn pane_size_given_out_by_an_earlier_load_reaches_a_viewer_still_loading() {
    for sized in ["before the attach", "during the attach", "after the load"] {
        let mut test = TestBridge::new();
        test.bridge.add_client(A).unwrap();
        let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "size", "pane");
        let url = format!("file:{}", path.display());
        let run = yinz_runtime::plugin_location::run_plugin_from_url(&url).unwrap();
        let (plugin, _) = test
            .bridge
            .load_plugin(
                &Some(run),
                None,
                Size::default(),
                None,
                false,
                Some(A),
                shown(),
            )
            .unwrap();
        test.wait_for_executor(plugin);
        // The first load has ended, and what it asked of the plugin thread waits behind the
        // attach. The held executor keeps the second viewer's instance from starting until then.
        if sized == "before the attach" {
            test.size_pane(plugin, 40, 11);
        }
        let release = test.hold_executor(plugin);
        test.bridge.add_client(B).unwrap();
        if sized == "during the attach" {
            test.size_pane(plugin, 40, 11);
        }
        let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
        test.bridge
            .apply_cached_events(vec![plugin], false, shutdown)
            .unwrap();
        if sized == "after the load" {
            test.size_pane(plugin, 40, 11);
        }
        release.send(()).unwrap();
        test.finish_reload(plugin);
        let (of_a, of_b): (Vec<_>, Vec<_>) = test
            .drawn(plugin)
            .into_iter()
            .partition(|(client, ..)| *client == A);
        assert_eq!(of_a.last(), Some(&at_pane(A, "11x40")), "sized {sized}");
        assert_eq!(of_b, [at_pane(B, "11x40")], "sized {sized}");
        test.bridge.unload_plugin(plugin).unwrap();
        // Nor is a size that crossed the unload kept.
        test.size_pane(plugin, 50, 11);
        let map = test.bridge.plugin_map.lock().unwrap();
        assert_eq!(map.pane_size(plugin), None);
    }
}

/// A watched viewer of a shared plugin keeps being drawn after it leaves, at the pane's size: its
/// watchers see the pane without its compact text. Nobody receives an unwatched one's frames.
#[test]
fn client_size_ends_when_a_shared_viewer_detaches() {
    for watched in [true, false] {
        let mut test = TestBridge::new();
        test.attach(&[A, B]);
        let plugin = a_shared_plugin_that_draws_its_size(&mut test, A, &[A, B]);
        test.size_client(plugin, B, Some((50, 20)));
        let _ = test.drawn(plugin);
        if watched {
            test.bridge.senders.session.set_watched_source(Some(B));
        }
        test.detach(B);
        // The screen's own withdrawal comes after or before; it changes nothing here.
        test.size_client(plugin, B, None);
        let drawn = test.drawn(plugin);
        let of_b: Vec<_> = drawn.iter().filter(|(client, ..)| *client == B).collect();
        if watched {
            assert_eq!(of_b, [&at_pane(B, "10x80")]);
        } else {
            assert_eq!(drawn, []);
        }
        assert!(test.keeps_no_sizes(plugin));
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

/// An unshared viewer's instance leaves with it, watched or not, and draws nothing on its way.
#[test]
fn client_size_withdrawal_leaves_a_departing_instance_alone() {
    for watched in [true, false] {
        let mut test = TestBridge::new();
        test.attach(&[A, B]);
        let plugin = test.unshared(&[A, B]);
        test.size_client(plugin, B, Some((50, 20)));
        let _ = test.drawn(plugin);
        if watched {
            test.bridge.senders.session.set_watched_source(Some(B));
        }
        test.detach(B);
        test.size_client(plugin, B, None);
        assert_eq!(test.drawn(plugin), []);
        assert_eq!(test.bridge.all_plugin_ids(), [(plugin, A)]);
        assert!(test.keeps_no_sizes(plugin));
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

#[test]
fn client_size_that_arrives_after_its_viewer_left_draws_nothing() {
    let mut test = TestBridge::new();
    test.attach(&[A, B]);
    let plugin = a_shared_plugin_that_draws_its_size(&mut test, A, &[A, B]);
    let _ = test.drawn(plugin);
    test.detach(B);
    test.size_client(plugin, B, Some((50, 20)));
    assert_eq!(test.drawn(plugin), []);
    test.size_client(plugin, B, None);
    assert_eq!(test.drawn(plugin), []);
    assert!(test.keeps_no_sizes(plugin));
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A shared peer that draws a size once and then answers `Unchanged`, with both viewers drawn.
fn unchanged_peer(test: &mut TestBridge) -> (PluginId, PathBuf) {
    test.attach(&[A, B]);
    test.connect(&[A, B]);
    let plugin = PluginId::new(1);
    let (mut context, log) = strict_peer_with(test, 1, A, true, "render --sized");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(plugin);
    test.size_client(plugin, A, Some((30, 7)));
    let drawn = test.drawn(plugin);
    assert_eq!(drawn.last(), Some(&at_pane(B, "5x20")));
    assert!(drawn.contains(&at_own(A, (30, 7))));
    (plugin, log)
}

fn renders(log: &std::path::Path) -> usize {
    wire_ops(log).iter().filter(|op| *op == "Render").count()
}

/// The pane can have dropped or cropped the frame that the plugin says is unchanged.
#[test]
fn client_size_change_sends_an_unchanged_frame_again() {
    let mut test = TestBridge::new();
    let (plugin, log) = unchanged_peer(&mut test);

    let release = test.hold_executor(plugin);
    test.size_client(plugin, A, Some((40, 7)));
    test.size_client(plugin, A, Some((30, 7)));
    let before = renders(&log);
    release.send(()).unwrap();
    assert_eq!(test.drawn(plugin), [at_own(A, (30, 7)), at_pane(B, "5x20")]);
    assert_eq!(renders(&log), before + 2);

    // Without a size change, `Unchanged` is taken at its word.
    let running = test.running(plugin, None);
    let (send, receive) = std::sync::mpsc::channel();
    test.bridge
        .plugin_executor
        .execute_for_plugin(plugin, move |_, _, _| {
            let mut running = running.lock().unwrap();
            send.send(render_plugin_for_clients(plugin, &mut running, &[A, B]))
                .unwrap();
        });
    let assets = receive.recv_timeout(rv::default_timeout()).unwrap();
    assert!(assets.unwrap().is_empty());

    // The kept frame has another size, so sending it would only have it dropped.
    test.size_client(plugin, A, Some((77, 7)));
    assert_eq!(test.drawn(plugin), [at_pane(B, "5x20")]);
    assert!(test.keeps_frame(plugin, A, 7, 30));
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn client_size_frame_is_kept_while_its_viewer_is_followed() {
    let mut test = TestBridge::new();
    let (plugin, _) = unchanged_peer(&mut test);
    let session = test.bridge.senders.session.clone();
    session.set_watched_source(Some(B));
    test.detach(B);
    test.settle(plugin);
    assert!(test.keeps_frame(plugin, B, 5, 20));
    session.set_watched_source(Some(A));
    assert!(test.keeps_frame(plugin, B, 5, 20));
    test.size_client(plugin, A, Some((40, 7)));
    assert_eq!(test.drawn(plugin), [at_own(A, (40, 7))]);
    assert!(!test.keeps_frame(plugin, B, 5, 20));
    test.bridge.unload_plugin(plugin).unwrap();

    // Without a watcher the frame goes at once.
    let mut test = TestBridge::new();
    let (plugin, _) = unchanged_peer(&mut test);
    test.detach(B);
    test.settle(plugin);
    assert!(!test.keeps_frame(plugin, B, 5, 20));
    assert!(test.keeps_frame(plugin, A, 7, 30));
    test.bridge.unload_plugin(plugin).unwrap();
}
