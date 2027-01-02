use super::*;

#[test]
fn caching_covering_faces_matches_fresh_rankings_across_scripts_and_styles() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let Some(mut cached) = Fontconfig::synthetic(&directory) else {
        return;
    };
    let mut fresh = Fontconfig::synthetic(&directory).unwrap();
    fresh.cache = None;
    for weight in [400, 700] {
        for italic in [false, true] {
            let request = FaceRequest { weight, italic };
            for character in "Aaz09你好日本語⠁⠂ΑΒ██▔▏☀☁\u{10ffff}abc".chars()
            {
                assert_eq!(
                    cached.match_codepoint(request, character),
                    fresh.match_codepoint(request, character),
                    "{character:?} {request:?}"
                );
            }
        }
    }
    assert!(cached
        .cache
        .is_some_and(|entries| !entries.is_empty() && entries.len() <= MAX_RANKINGS));
}

#[cfg(target_os = "linux")]
#[test]
fn charset_dependent_rules_keep_per_character_rankings() {
    let directory = tempfile::tempdir().unwrap();
    if yinz_test_support::reexec_test_with(|child| {
        let config = directory.path().join("fonts.conf");
        let fonts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
        std::fs::write(
            &config,
            format!(
                r#"<fontconfig>
                <dir><![CDATA[{}]]></dir>
                <cachedir><![CDATA[{}]]></cachedir>
                <match target="pattern">
                    <edit name="family" mode="assign"><string>Iosevka Term</string></edit>
                </match>
                <match target="pattern">
                    <test name="charset" compare="contains"><charset><int>66</int></charset></test>
                    <edit name="weight" mode="assign"><const>bold</const></edit>
                </match>
            </fontconfig>"#,
                fonts.display(),
                directory.path().display()
            ),
        )
        .unwrap();
        child.env("FONTCONFIG_FILE", config);
    }) {
        return;
    }

    if ffi::Api::open(library_name().unwrap()).is_err() {
        return;
    }
    let mut backend = Fontconfig::load().unwrap();
    assert!(backend.cache.is_none());
    assert_eq!(backend.config.coverage('A'), backend.config.coverage('B'));
    let request = FaceRequest {
        weight: 400,
        italic: false,
    };
    let (a, _) = backend.match_codepoint(request, 'A').unwrap();
    let (b, _) = backend.match_codepoint(request, 'B').unwrap();
    assert!(a.ends_with("IosevkaTerm-Regular.ttf"));
    assert!(b.ends_with("IosevkaTerm-Bold.ttf"));
}
