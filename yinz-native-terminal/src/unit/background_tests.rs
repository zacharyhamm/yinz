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
    app.load_background();
    let id = wakes
        .recv_timeout(yinz_test_support::default_timeout())
        .expect("the image reader finishes");
    assert_eq!(id, BACKGROUND_WAKE);
    app.dispatch_user_event(id, || panic!("an image ended the window"));
    assert!(app.background.loading.is_none());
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
fn an_image_is_decoded_again_only_after_its_file_changed() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("a.png");
    write(&path, &picture([1, 2, 3, 255])).unwrap();
    let (source, image) = load(path.clone(), None).unwrap().expect("a new image");
    assert_eq!(image, picture([1, 2, 3, 255]));
    assert!(load(path.clone(), Some(&source)).unwrap().is_none());

    let larger = Image {
        width: 1,
        height: 90,
        pixels: (0..90 * 4).map(|byte| byte as u8).collect(),
    };
    write(&path, &larger).unwrap();
    let (changed, image) = load(path, Some(&source)).unwrap().expect("a changed image");
    assert_ne!(changed, source);
    assert_eq!(image, larger);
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
        let error = format!("{:#}", load(path, None).unwrap_err());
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
            let (app, _wakes) = app(TerminalConfig {
                background_image: image.map(str::to_owned),
                opacity,
                opacity_mode: Some(opacity_mode),
                ..Default::default()
            });
            assert_eq!(app.has_background_image(), wanted, "{image:?} {opacity:?}");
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
    let loaded = |app: &App| Some(app.background.loaded.as_ref()?.path.clone());

    // No window needs it yet.
    app.follow_background();
    assert!(app.background.loading.is_none() && !app.background.checked);

    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("a.png")));
    assert!(app.background.checked);

    // The old image stays until the new one is there.
    app.settings.background_image = Some(path("b.png"));
    app.reload_background();
    assert!(!app.background.checked);
    assert_eq!(loaded(&app), Some(dir.path().join("a.png")));
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("b.png")));

    // An unchanged file is kept, and one that is gone is not.
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), Some(dir.path().join("b.png")));
    app.settings.background_image = Some(path("missing.png"));
    load_and_finish(&mut app, &wakes);
    assert_eq!(loaded(&app), None);

    app.settings.background_image = Some(path("a.png"));
    load_and_finish(&mut app, &wakes);
    app.settings.opacity = None;
    app.reload_background();
    assert_eq!(loaded(&app), None);
}

#[test]
fn a_result_for_settings_that_changed_meanwhile_is_ignored() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("a.png");
    write(&path, &picture([1, 2, 3, 255])).unwrap();
    let (mut app, _wakes) = app(TerminalConfig {
        background_image: Some(path.to_str().unwrap().to_owned()),
        opacity: Some(0.5),
        ..Default::default()
    });
    app.load_background();
    app.settings.background_image = None;
    app.reload_background();
    // Its wake can already be under way.
    app.dispatch_user_event(BACKGROUND_WAKE, || panic!("an image ended the window"));
    assert!(app.background.loaded.is_none());
}
