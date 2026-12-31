use super::*;
use crate::render::image_io::test_helpers::write;
use crate::render::scene::Transparency;
use yinz_types::input::native_terminal::OpacityMode;

fn picture(color: [u8; 4]) -> Image {
    Image {
        width: 2,
        height: 2,
        pixels: [color; 4].concat(),
    }
}

/// A window without a display, and the wakes that its workers post.
fn app(terminal: TerminalConfig) -> (App, Receiver<u64>) {
    let config = Config {
        terminal: TerminalConfig {
            system_fonts: Some(false),
            ..terminal
        },
        ..Default::default()
    };
    let (posted, wakes) = mpsc::channel();
    let app = App::new(
        crate::testing::paths(),
        TerminalArgs {
            rows: Some(2),
            cols: Some(18),
            ..Default::default()
        },
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(move |id| posted.send(id).is_ok()),
        Clipboard::in_memory,
    )
    .unwrap();
    (app, wakes)
}

/// Load the configured image as a fullscreen window does.
fn load_and_finish(app: &mut App, wakes: &Receiver<u64>) {
    app.sync_background_path();
    app.load_background();
    let id = wakes
        .recv_timeout(yinz_test_support::default_timeout())
        .expect("the image reader finishes");
    assert_eq!(id, BACKGROUND_WAKE);
    app.dispatch_user_event(id, || panic!("an image ended the window"));
    assert!(app.background.loading.is_none());
}

fn loaded(app: &App) -> Option<PathBuf> {
    app.background
        .loaded
        .then(|| PathBuf::from(app.background.path.as_ref().unwrap()))
}

#[test]
fn only_full_and_home_paths_name_an_image() {
    let home = Path::new("/home/user");
    for (configured, path) in [
        ("/pictures/a b.png", "/pictures/a b.png"),
        ("~/pictures/a.png", "/home/user/pictures/a.png"),
        ("~//pictures/a.png", "/home/user/pictures/a.png"),
    ] {
        assert_eq!(resolve(configured, Some(home)).unwrap(), Path::new(path));
    }
    for relative in ["a.png", "./a.png", "~", "~other/a.png"] {
        let error = resolve(relative, Some(home)).unwrap_err().to_string();
        assert!(error.contains("full path"), "{relative}: {error}");
    }
    assert!(resolve("~/a.png", None).is_err());
    assert!(resolve("/a.png", None).is_ok());
}

#[test]
fn replacement_with_same_length_and_timestamp_updates_jpeg_orientation() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("photo.jpg");
    let jpeg = include_bytes!("../render/unit/fixtures/quadrants.jpg");
    let write_photo = |path: &Path, orientation: u8| {
        // APP1 with one little-endian EXIF orientation entry.
        let mut bytes = jpeg[..2].to_vec();
        bytes.extend(b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0");
        bytes.extend([0x12, 1, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend(&jpeg[2..]);
        std::fs::write(path, bytes).unwrap();
    };
    write_photo(&path, 1);
    let original = path.metadata().unwrap();
    let first = load(&path).unwrap();
    assert_eq!((first.width, first.height), (48, 32));

    let (mut app, wakes) = app(TerminalConfig {
        background_image: Some(path.to_str().unwrap().to_owned()),
        opacity: Some(0.5),
        ..Default::default()
    });
    load_and_finish(&mut app, &wakes);
    let replacement = dir.path().join("corrected.jpg");
    write_photo(&replacement, 6);
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(original.modified().unwrap())
        .unwrap();
    std::fs::rename(replacement, &path).unwrap();
    let current = path.metadata().unwrap();
    assert_eq!(current.len(), original.len());
    assert_eq!(current.modified().unwrap(), original.modified().unwrap());
    app.reload_background();
    app.load_background();
    let rotated = app
        .background
        .loading
        .take()
        .unwrap()
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    assert_eq!((rotated.width, rotated.height), (32, 48));
    assert_eq!(rotated.pixel(0, 0), first.pixel(0, 31));
}

#[test]
fn unusable_files_are_reported() {
    let dir = tempfile::TempDir::new().unwrap();
    let text = dir.path().join("text.png");
    std::fs::write(&text, "not an image").unwrap();
    for (path, reason) in [
        (dir.path().join("missing.png"), "find the file"),
        (dir.path().to_owned(), "not a regular file"),
        (text, "neither a PNG nor a JPEG"),
    ] {
        let error = format!("{:#}", load(&path).unwrap_err());
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn an_image_needs_a_path_and_an_opacity_below_one() {
    for (image, opacity, wanted) in [
        (None, Some(0.5), false),
        (Some(" "), Some(0.5), false),
        (Some("/a.png"), None, false),
        (Some("/a.png"), Some(1.0), false),
        (Some("/a.png"), Some(0.99), true),
        (Some("/a.png"), Some(0.0), true),
    ] {
        for opacity_mode in [OpacityMode::Background, OpacityMode::Everything] {
            let (mut app, _wakes) = app(TerminalConfig {
                background_image: image.map(str::to_owned),
                opacity,
                opacity_mode: Some(opacity_mode),
                ..Default::default()
            });
            assert_eq!(
                app.background_image().is_some(),
                wanted,
                "{image:?} {opacity:?}"
            );
            // Only a fullscreen window needs it, and this one has no window at all.
            assert!(!app.needs_background());
        }
    }
}

#[test]
fn an_image_shows_the_opacity_where_the_display_cannot() {
    let (mut app, _wakes) = app(TerminalConfig {
        background_image: Some("/a.png".into()),
        opacity: Some(0.5),
        ..Default::default()
    });
    app.transparency_available = false;
    assert_eq!(app.effective_transparency(), Transparency::OPAQUE);
    app.background.shown = true;
    assert_eq!(app.effective_transparency(), app.configured_transparency());
    // The window itself stays opaque.
    assert!(!app.see_through());
    // The next frame decides again.
    app.place_background();
    assert_eq!(app.effective_transparency(), Transparency::OPAQUE);
}

#[test]
fn a_window_loads_replaces_and_drops_its_image() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    write(&dir.path().join("a.png"), &picture([1, 2, 3, 255])).unwrap();
    write(&dir.path().join("b.png"), &picture([4, 5, 6, 255])).unwrap();
    let (mut app, wakes) = app(TerminalConfig {
        background_image: Some(path("a.png")),
        opacity: Some(0.5),
        ..Default::default()
    });
    // No window needs it yet.
    app.follow_background();
    assert!(app.background.loading.is_none() && !app.background.checked);

    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("a.png")));
    assert!(app.background.checked);

    // A same-path refresh keeps the texture, but switching paths while
    // windowed must not show the old one on re-entry.
    app.reload_background();
    assert_eq!(loaded(&app), Some(dir.path().join("a.png")));
    app.settings.background_image = Some(path("b.png"));
    app.reload_background();
    assert!(!app.background.checked);
    assert_eq!(loaded(&app), None);
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("b.png")));

    app.reload_background();
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("b.png")));
    app.settings.background_image = Some(path("missing.png"));
    app.reload_background();
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), None);

    app.settings.background_image = Some(path("a.png"));
    app.reload_background();
    load_and_finish(&mut app, &wakes);
    app.settings.opacity = None;
    app.reload_background();
    assert_eq!(loaded(&app), None);
}

#[test]
fn superseded_windowed_reads_discard_success_and_failure_before_reentry() {
    for outcome in [Ok(picture([0; 4])), Err(anyhow!("failed reading A"))] {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("b.png");
        write(&path, &picture([1, 2, 3, 255])).unwrap();
        let (mut app, wakes) = app(TerminalConfig {
            background_image: Some("/a.png".into()),
            opacity: Some(0.5),
            ..Default::default()
        });
        // Hold A at its delivery channel until the window has switched to B.
        let (send, read) = mpsc::channel();
        app.background.loading = Some(read);
        app.background.checked = true;
        app.settings.background_image = Some(path.to_str().unwrap().to_owned());
        app.reload_background();
        app.pacer.drawn(Instant::now());
        send.send(outcome).unwrap();
        app.dispatch_user_event(BACKGROUND_WAKE, || panic!("an image ended the window"));
        // Both accepting an image and handling a failure would schedule a redraw.
        assert_eq!(app.pacer.decide(Instant::now()), Decision::Idle);
        app.follow_background();
        assert!(!app.background.loaded);
        assert!(app.background.loading.is_none());
        assert!(!app.background.checked);
        load_and_finish(&mut app, &wakes);
        assert_eq!(loaded(&app), Some(path));
    }
}

#[test]
fn repeated_reloads_share_one_reader_slot_until_the_stale_read_finishes() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("latest.png");
    write(&path, &picture([1, 2, 3, 255])).unwrap();
    let (mut app, wakes) = app(TerminalConfig {
        background_image: Some("/a.png".into()),
        opacity: Some(0.5),
        ..Default::default()
    });
    let (send, read) = mpsc::channel();
    app.background.loading = Some(read);
    app.background.checked = true;
    for next in [Some("/a.png"), None, Some("/b.png"), path.to_str()] {
        app.settings.background_image = next.map(str::to_owned);
        app.reload_background();
        if app.background_image().is_some() {
            app.load_background();
        }
        assert!(!app.background.checked);
        assert!(app.background.loading.is_some());
    }
    send.send(Ok(picture([0; 4]))).unwrap();
    app.finish_background();
    assert!(!app.background.loaded);
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(path));
}

#[test]
fn a_window_follows_the_active_host_even_when_a_draw_precedes_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    for (name, color) in [("default.png", 1), ("mimir.png", 2), ("zeus.png", 3)] {
        write(&dir.path().join(name), &picture([color, 0, 0, 255])).unwrap();
    }
    let (mut app, wakes) = app(TerminalConfig {
        background_image: Some(path("default.png")),
        remote_background_images: Some(
            [
                ("mimir".into(), path("mimir.png")),
                ("zeus".into(), path("zeus.png")),
                ("quiet".into(), String::new()),
            ]
            .into(),
        ),
        opacity: Some(0.6),
        ..Default::default()
    });
    app.args.session_name = Some("mimir".into());
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("default.png")));
    for (host, name) in [
        ("mimir", "mimir.png"),
        ("zeus", "zeus.png"),
        ("other", "default.png"),
    ] {
        app.endpoint = session::Endpoint::Forwarded(Some(host.into()));
        app.background.shown = true;
        app.place_background();
        assert!(!app.background.shown());
        assert_eq!(loaded(&app), None);
        load_and_finish(&mut app, &wakes);
        assert_eq!(loaded(&app), Some(dir.path().join(name)));
    }
    // Another connection with the same effective path keeps the existing texture.
    for endpoint in [session::Endpoint::Forwarded(None), session::Endpoint::Local] {
        app.endpoint = endpoint;
        app.follow_background();
        assert!(app.background.checked);
        assert_eq!(loaded(&app), Some(dir.path().join("default.png")));
    }
    app.endpoint = session::Endpoint::Forwarded(Some("quiet".into()));
    app.follow_background();
    assert!(app.background_image().is_none());
    assert_eq!(loaded(&app), None);
}

#[test]
fn a_host_switch_supersedes_an_in_flight_read_without_a_config_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zeus.png");
    write(&path, &picture([3, 2, 1, 255])).unwrap();
    for outcome in [Ok(picture([0; 4])), Err(anyhow!("old server image failed"))] {
        let (mut app, wakes) = app(TerminalConfig {
            remote_background_images: Some(
                [
                    ("mimir".into(), "/old.png".into()),
                    ("zeus".into(), path.to_str().unwrap().into()),
                ]
                .into(),
            ),
            opacity: Some(0.8),
            ..Default::default()
        });
        assert!(app.background_image().is_none());
        app.endpoint = session::Endpoint::Forwarded(Some("mimir".into()));
        app.follow_background();
        assert_eq!(app.background.path.as_deref(), Some("/old.png"));
        let (send, read) = mpsc::channel();
        app.background.loading = Some(read);
        app.background.checked = true;
        app.endpoint = session::Endpoint::Forwarded(Some("zeus".into()));
        app.pacer.drawn(Instant::now());
        send.send(outcome).unwrap();
        // Delivery wins the race with both drawing and the end-of-turn check.
        app.finish_background();
        assert_eq!(app.pacer.decide(Instant::now()), Decision::Idle);
        assert!(!app.background.checked && !app.background.loaded);
        load_and_finish(&mut app, &wakes);
        assert_eq!(loaded(&app).as_ref(), Some(&path));

        app.settings.remote_background_images = None;
        app.reload_background();
        assert!(app.background_image().is_none());
        assert_eq!(loaded(&app), None);
    }
}
