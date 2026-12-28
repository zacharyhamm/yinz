//! What a session's reload does while the files select a theme that does not load.
use super::*;
use yinz_types::input::options::Options;

/// The client sends its options merged with the files and the layout. A theme from the files as
/// they were at the start must not replace the theme in use, and the error names the broken file.
#[test]
fn only_a_theme_of_the_command_line_replaces_a_broken_selection() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.kdl");
    let themes = dir.path().join("themes");
    std::fs::create_dir(&themes).unwrap();
    let adwaita = include_str!("../../../yinz-config/assets/themes/adwaita.kdl");
    for name in ["opening", "current"] {
        let theme = adwaita.replacen("\"adwaita\" {", &format!("{name} {{"), 1);
        std::fs::write(themes.join(format!("{name}.kdl")), theme).unwrap();
    }
    std::fs::write(themes.join("mine.kdl"), "themes {\n    mine {\n").unwrap();
    let opening = Options {
        theme: Some("opening".into()),
        ..Default::default()
    };
    let observe = |command_line_options: Option<Options>, text: &str| {
        std::fs::write(&main, text).unwrap();
        let assets = CliAssets {
            config_file_path: Some(main.clone()),
            config_dir: Some(dir.path().into()),
            configuration_options: Some(opening.clone()),
            command_line_options: command_line_options.map(Box::new),
            ..Default::default()
        };
        session_config_dirs(&assets, None, &yinz_runtime::ConfigSearch::empty())
            .observe(Some(&main))
            .map(|view| view.resolved.options)
    };

    let frames_only = Options {
        pane_frames: Some(false),
        ..Default::default()
    };
    for command_line in [None, Some(frames_only)] {
        let options = observe(command_line.clone(), "theme \"current\"").unwrap();
        assert_eq!(options.theme.as_deref(), Some("current"));
        let error = observe(command_line, "theme \"mine\"").unwrap_err();
        let text = error.diagnostic_message();
        assert!(text.contains("mine.kdl:"), "{text}");
    }

    let text = "theme \"mine\"\nmouse_mode false";
    let options = observe(Some(opening.clone()), text).unwrap();
    assert_eq!(options.theme.as_deref(), Some("opening"));
    assert_eq!(options.mouse_mode, Some(false));
}
