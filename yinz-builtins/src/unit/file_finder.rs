use super::*;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use yinz_test_support::write_warm_script;

fn config<const N: usize>(settings: [(&str, &str); N]) -> BTreeMap<String, String> {
    settings
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

#[test]
fn lexical_paths_keep_dot_components_and_mount_prefixes() {
    assert_eq!(join("/tmp//.", "./雪/'"), "/tmp//././雪/'");
    assert_eq!(join("base//", "more"), "base//more");
    assert_eq!(join("base", "//raw/../"), "//raw/../");
    assert_eq!(join("", "name"), "/name");
    assert_eq!(leaf("//tmp/./dir//"), Some("dir"));
    assert_eq!(leaf("///"), None);
    assert_eq!(parent("//tmp///./dir//"), "/tmp/.");
    assert_eq!(parent("tmp//../file"), "tmp/..");
    assert_eq!(parent("file"), "");
    assert_eq!(parent(""), "/");
    assert_eq!(parent("///"), "/");
    assert_eq!(host_path("//tmp/./"), "/host//tmp/./");
    assert_eq!(host_path("."), "/host/.");
    assert_eq!(host_path("/"), "/host/");
}

#[test]
fn selects_legacy_or_validates_strict_standalone_listing() {
    assert_eq!(parse_listing(" \n\t").unwrap(), None);
    let defaults = parse_listing(r#"{"kind":"file"}"#).unwrap();
    assert_eq!(defaults.as_ref().unwrap().kind(), PickKind::File);
    for timeout in ["null", "false", "0", "1.0", "1e20", "18446744073709551615"] {
        let raw = format!(
            r#"{{"kind":"file","timeoutMs":{timeout},"roots":false,"extensions":false,"hidden":null,"recursive":null}}"#
        );
        assert_eq!(parse_listing(&raw).unwrap(), defaults, "{raw}");
    }
    for invalid in [
        "{",
        "null",
        r#"["file"]"#,
        "{}",
        r#"{"kind":"other"}"#,
        r#"{"kind":"file","root":"."}"#,
        r#"{"kind":"file","roots":true}"#,
        r#"{"kind":"file","roots":[]}"#,
        r#"{"kind":"file","roots":[""]}"#,
        r#"{"kind":"file","roots":["a\u0000"]}"#,
        r#"{"kind":"file","roots":[1]}"#,
        r#"{"kind":"directory","extensions":[]}"#,
        r#"{"kind":"file","extensions":[".pdf"]}"#,
        r#"{"kind":"file","extensions":["a*b"]}"#,
        r#"{"kind":"file","extensions":["a/b"]}"#,
        r#"{"kind":"file","hidden":0}"#,
        r#"{"kind":"file","recursive":"false"}"#,
        r#"{"kind":"file","timeoutMs":true}"#,
        r#"{"kind":"file","timeoutMs":"1"}"#,
        r#"{"kind":"file","timeoutMs":1.1}"#,
        r#"{"kind":"file","timeoutMs":-1}"#,
        r#"{"kind":"file","timeoutMs":1e400}"#,
    ] {
        assert!(parse_listing(invalid).is_err(), "{invalid}");
    }
    assert!(parse_listing(r#"{"kind":"directory","extensions":false}"#).is_ok());
}

#[test]
fn exact_legacy_argv_trims_fragments_and_quotes_the_output() {
    let settings = config([
        ("file_command", " \t rg --files --hidden\n"),
        ("fzf_args", "  --preview 'head -50 {}' \t\n"),
    ]);
    let command = finder_command(&settings, None, "/tmp//./雪", "/tmp/it's.sel");
    assert_eq!(command.path.as_os_str(), "/bin/sh");
    assert_eq!(command.cwd.unwrap().as_os_str(), "/host/tmp//./雪");
    assert_eq!(
        command.args,
        [
            "-c",
            r#"set -u
if root=$(git rev-parse --show-toplevel 2>/dev/null) && [ -n "$root" ]; then
  cd "$root" || exit 1
else
  root=$PWD
fi
list() { rg --files --hidden; }
sel=$(list | fzf --prompt 'file> ' --preview 'head -50 {}') || exit 0
[ -n "$sel" ] || exit 0
case "$sel" in
  /*) printf '%s\n' "$sel" ;;
  *)  printf '%s/%s\n' "$root" "$sel" ;;
esac > '/tmp/it'\''s.sel'
"#,
        ]
    );
    let whitespace = config([("file_command", " \t \n"), ("fzf_args", " \n")]);
    assert_eq!(
        finder_command(&whitespace, None, "/", "/tmp/result"),
        finder_command(&BTreeMap::new(), None, "/", "/tmp/result")
    );
}

#[test]
fn exact_structured_argv_preserves_flags_before_overrides() {
    let listing = parse_listing(r#"{"kind":"file"}"#).unwrap();
    let config = config([("file_command", "exit 77"), ("fzf_args", "  --multi\t ")]);
    let command = finder_command(&config, listing.as_ref(), "/tmp/work", "/tmp/out.sel");
    assert_eq!(command.path.as_os_str(), "/bin/sh");
    assert_eq!(command.cwd.unwrap().as_os_str(), "/host/tmp/work");
    assert_eq!(
        command.args,
        [
            "-c",
            concat!(
                r#"set -u
out='/tmp/out.sel'
candidates='/tmp/out.sel.candidates'
trap 'rm -f "$candidates"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
: > "$out" || exit 10
command -v fzf >/dev/null 2>&1 || exit 11
{ (cd -P '/tmp/work' && root=$PWD && root_pattern=$(printf '%s/' "$root" | sed 's/[][\\*?]/\\&/g') && root_pattern=${root_pattern%/} && { find "$root" \( ! -path "$root_pattern" -name '.*' \) -prune -o -type f ! -samefile "$out" ! -samefile "$candidates" -print0 || [ -s "$candidates" ]; }); } > "$candidates" || exit 10
"#,
                "fzf   --multi\t  ",
                r#"--no-multi --read0 --print0 --no-print-query --no-expect < "$candidates" > "$out"
status=$?
case "$status" in
  0) exit 0 ;;
  1|130) : > "$out"; exit 0 ;;
  *) : > "$out"; exit 12 ;;
esac
"#,
            ),
        ]
    );
}

#[test]
fn selection_returns_one_literal_record() {
    let literal = "/tmp/ 雪'\"\n";
    for (value, structured, expected) in [
        ("", true, None),
        ("", false, None),
        ("\n/not-selected", false, None),
        (" \r\n/next", false, Some(" \r")),
        ("relative \r", false, Some("relative \r")),
        ("/", false, Some("/")),
        ("/\0", true, Some("/")),
    ] {
        assert_eq!(decode_selection(value, structured).unwrap(), expected);
    }
    assert_eq!(
        decode_selection(&format!("{literal}\0"), true).unwrap(),
        Some(literal)
    );
    for malformed in ["/a", "relative\0", "/a\0/b\0", "\0", "/a\0\0"] {
        assert!(decode_selection(malformed, true).is_err());
    }
}

#[test]
fn openers_preserve_precedence_and_raw_arguments_with_a_mounted_cwd() {
    let file = "/tmp//./.profile.雪'\" {}.PDF";
    let structured = json!({"pdf":{"argv":["/opt/Image Tools/{}","","before{}after{}"]},
        "default":{"argv":["structured-default"]}})
    .to_string();
    let settings = config([("openers_json", &structured), ("open_pdf", "legacy")]);
    let command = |path: &str, args: Vec<String>| {
        Opener::Command(CommandToRun {
            cwd: Some("/host/tmp/.".into()),
            ..CommandToRun::new_with_args(path, args)
        })
    };
    assert_eq!(
        opener(&settings, PickKind::File, file).unwrap(),
        command(
            "/opt/Image Tools/{}",
            vec![String::new(), format!("before{file}after{file}")]
        )
    );
    assert_eq!(
        opener(&settings, PickKind::Directory, file).unwrap(),
        command("structured-default", vec![file.into()])
    );

    let settings = config([
        (
            "openers_json",
            r#"{"default":{"argv":["structured-default"]}}"#,
        ),
        ("open_pdf", "{} --view 'a b'"),
        ("open_default", "legacy-default"),
        ("open_gitignore", "unused"),
        ("open_", "empty-suffix"),
    ]);
    assert_eq!(
        opener(&settings, PickKind::File, file).unwrap(),
        command(file, vec!["--view".into(), "'a".into(), "b'".into()])
    );
    assert_eq!(
        opener(&settings, PickKind::File, "/tmp/./.gitignore").unwrap(),
        command("structured-default", vec!["/tmp/./.gitignore".into()])
    );
    assert_eq!(
        opener(&settings, PickKind::File, "/tmp/./trailing.").unwrap(),
        command("empty-suffix", vec!["/tmp/./trailing.".into()])
    );

    for settings in [
        config([("openers_json", r#"{"pdf":null}"#), ("open_pdf", "legacy")]),
        config([("open_pdf", " \u{2003} \t"), ("open_default", "fallback")]),
        BTreeMap::new(),
    ] {
        let expected = FileToOpen::new(format!("/host{file}")).with_cwd("/host/tmp/.".into());
        let Opener::Editor(editor) = opener(&settings, PickKind::File, file).unwrap() else {
            panic!("expected the editor");
        };
        assert_eq!(editor, expected);
        assert_eq!(editor.path.as_os_str(), expected.path.as_os_str());
        assert_eq!(editor.cwd.unwrap().as_os_str(), "/host/tmp/.");
    }
    let settings = config([("open_default", "viewer --name={}"), ("open_pdf", "bad\0")]);
    assert!(opener(&settings, PickKind::File, file).is_err());
    assert_eq!(
        opener(&settings, PickKind::Directory, file).unwrap(),
        command("viewer", vec![format!("--name={file}")])
    );
    let settings = config([("open_pdf", "viewer bad\0")]);
    let err = opener(&settings, PickKind::File, file).unwrap_err();
    assert!(format!("{err:#}").contains("argv must not contain NUL"));
    let settings = config([("openers_json", r#"{"pdf":{"argv":["/opt/{}"]}}"#)]);
    assert_eq!(
        opener(&settings, PickKind::File, file).unwrap(),
        command("/opt/{}", vec![file.into()])
    );
}

#[test]
fn verifies_all_opener_entries_but_only_decodes_the_selected_id() {
    let reader =
        |raw: &str, file: &str| opener(&config([("openers_json", raw)]), PickKind::File, file);
    for invalid in [
        "[]",
        "null",
        "true",
        r#"{"PDF":null}"#,
        r#"{".pdf":null}"#,
        r#"{"":null}"#,
        r#"{"pdf":false}"#,
        r#"{"pdf":{"argv":[]}}"#,
        r#"{"pdf":{"argv":["\t"]}}"#,
        r#"{"pdf":{"argv":["viewer",null]}}"#,
        r#"{"pdf":{"argv":["viewer","\u0000"]}}"#,
        r#"{"pdf":{"argv":["viewer"],"plugin":"reader"}}"#,
        r#"{"pdf":{"plugin":""}}"#,
        r#"{"pdf":{"plugin_id":7,"config":null}}"#,
        r#"{"pdf":{"plugin_id":7,"plugin":"reader"}}"#,
        r#"{"pdf":{"plugin_id":null}}"#,
        r#"{"pdf":{"plugin_id":-1}}"#,
        r#"{"pdf":{"plugin_id":1.2}}"#,
        r#"{"pdf":{"plugin_id":4294967296}}"#,
        r#"{"pdf":{"plugin_id":"7"}}"#,
        r#"{"pdf":{"plugin_id":true}}"#,
        r#"{"pdf":{"plugin":"reader","message":null}}"#,
        r#"{"pdf":{"plugin":"reader","message":" "}}"#,
        r#"{"pdf":{"plugin":"reader","args":null}}"#,
        r#"{"pdf":{"plugin":"reader","args":{"x":1}}}"#,
        r#"{"pdf":{"plugin":"reader","config":[]}}"#,
        r#"{"pdf":{"plugin":"reader","delivery":"focus"}}"#,
        r#"{"pdf":{"plugin":"reader","extra":true}}"#,
    ] {
        assert!(reader(invalid, "/a.txt").is_err(), "{invalid}");
    }
    for id in ["7.0", "7e0"] {
        let raw = format!(r#"{{"pdf":{{"plugin_id":{id}}}}}"#);
        let error = reader(&raw, "/a.pdf").unwrap_err();
        assert!(format!("{error:#}").contains("invalid selected plugin_id"));
        assert!(matches!(reader(&raw, "/a.txt").unwrap(), Opener::Editor(_)));
    }
    assert_eq!(
        reader(r#"{"pdf":{"plugin_id":7}}"#, "/tmp/a.pdf").unwrap(),
        Opener::Reader(Reader {
            destination: ReaderDestination::Id(PluginId::new(7)),
            config: BTreeMap::new(),
            args: BTreeMap::new(),
            message: "open".into(),
            delivery: Delivery::Auto,
            payload: "/tmp/a.pdf".into(),
            caller_cwd: "/tmp".into(),
        })
    );
}

#[test]
fn reader_uses_raw_payload_parent_and_local_url_encoding() {
    for (value, expected) in [
        (
            "/tmp/a '雪,#?%2C/plugin.kdl",
            "file:///tmp/a%20'%E9%9B%AA,%23%3F%252C/plugin.kdl",
        ),
        ("file:/tmp/a%2C/plugin.kdl", "file:/tmp/a%2C/plugin.kdl"),
        (
            "file://localhost/tmp/a/plugin.kdl",
            "file://localhost/tmp/a/plugin.kdl",
        ),
        ("reader", "reader"),
        ("yinz:reader", "yinz:reader"),
    ] {
        let raw = json!({"default":{"plugin":value,"config":{"mod":"x"},"message":"read","args":{"path":"{}"},"delivery":"message"}}).to_string();
        let file = "/tmp//./a 雪.pdf";
        assert_eq!(
            opener(&config([("openers_json", &raw)]), PickKind::File, file).unwrap(),
            Opener::Reader(Reader {
                destination: ReaderDestination::Url(expected.into()),
                config: config([("mod", "x")]),
                args: config([("path", "{}")]),
                message: "read".into(),
                delivery: Delivery::Message,
                payload: file.into(),
                caller_cwd: "/tmp/.".into(),
            })
        );
    }
    for invalid in [
        "./a/plugin.kdl",
        "a/main/plugin.kdl",
        "file:a/plugin.kdl",
        "https://example.com/a/plugin.kdl",
        "file://remote/tmp/a/plugin.kdl",
        "file:/a/plugin.kdl?x",
        "file:/a/plugin.kdl#x",
        "yinz:",
        "a\0",
    ] {
        let raw = json!({"default":{"plugin":invalid}}).to_string();
        assert!(
            opener(&config([("openers_json", &raw)]), PickKind::File, "/tmp/a").is_err(),
            "{invalid:?}"
        );
    }
}

fn text(output: &[u8]) -> &str {
    std::str::from_utf8(output).unwrap()
}

struct ShellFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
    out: PathBuf,
}

impl ShellFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("root '雪$()[*?]\\\n");
        let bin = base.join("bin");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&bin).unwrap();
        let out = root.join("result '雪.sel");
        let fixture = Self {
            _temp: temp,
            root,
            bin,
            out,
        };
        fixture.stub("fzf", "cat");
        fixture
    }

    fn stub(&self, name: &str, body: &str) {
        write_warm_script(&self.bin.join(name), body);
    }

    fn shell(&self, config: &BTreeMap<String, String>, raw: &str, cwd: &Path) -> Command {
        let listing = parse_listing(raw).unwrap();
        let command = finder_command(
            config,
            listing.as_ref(),
            cwd.to_str().unwrap(),
            self.out.to_str().unwrap(),
        );
        let mut shell = Command::new(command.path);
        shell
            .args(command.args)
            .current_dir(cwd)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()));
        shell
    }

    fn run(&self, mut shell: Command, status: i32) -> Vec<u8> {
        let result = shell.output().unwrap();
        assert_eq!(result.status.code(), Some(status), "{result:?}");
        let candidates = self.out.with_file_name(format!(
            "{}.candidates",
            self.out.file_name().unwrap().to_str().unwrap()
        ));
        assert!(!candidates.exists(), "{}", candidates.display());
        fs::read(&self.out).unwrap()
    }
}

#[test]
fn legacy_shell_uses_git_or_falls_back_to_find() {
    let fs = ShellFixture::new();
    // The legacy git path uses a line protocol, so give that stub a root without a trailing LF.
    let repo = fs.root.parent().unwrap();
    let name = " leading '雪.pdf \r";
    fs.stub("git", r#"case "$*" in
    'rev-parse --show-toplevel') printf '%s\n' "$FIXTURE_REPO";;
    'ls-files --cached --others --exclude-standard -z') [ "$PWD" = "$FIXTURE_REPO" ] || exit 9; printf '%s\000' "$FIXTURE_FILE";;
    *) exit 8;;
esac"#);
    let mut shell = fs.shell(&BTreeMap::new(), "", &fs.root);
    shell.env("FIXTURE_REPO", repo).env("FIXTURE_FILE", name);
    let output = fs.run(shell, 0);
    assert_eq!(output, format!("{}/{name}\n", repo.display()).into_bytes());
    assert_eq!(
        decode_selection(text(&output), false).unwrap(),
        repo.join(name).to_str()
    );
    std::fs::remove_file(&fs.out).unwrap();
    std::fs::write(fs.root.join(name), "").unwrap();
    std::fs::create_dir(fs.root.join(".git")).unwrap();
    std::fs::write(fs.root.join(".git/ignore"), "").unwrap();
    fs.stub("git", "exit 1");
    let output = fs.run(fs.shell(&BTreeMap::new(), "", &fs.root), 0);
    assert_eq!(
        output,
        format!("{}/{name}\n", fs.root.display()).into_bytes()
    );
}

#[test]
fn structured_shell_filters_traversal_and_excludes_scratch_inodes() {
    let mut fs = ShellFixture::new();
    for dir in ["nested/deep", ".hidden"] {
        std::fs::create_dir_all(fs.root.join(dir)).unwrap();
    }
    for name in [
        "space '雪.PDF",
        "line\nbreak.pdf",
        "other.txt",
        ".top.pdf",
        ".hidden/a.pdf",
        "nested/deep/a.pdf",
    ] {
        std::fs::write(fs.root.join(name), "").unwrap();
    }
    let alias = fs.root.parent().unwrap().join("alias");
    std::os::unix::fs::symlink(&fs.root, &alias).unwrap();
    fs.out = alias.join(fs.out.file_name().unwrap());
    std::os::unix::fs::symlink(fs.root.join("nested"), fs.root.join("link")).unwrap();
    let run = |options: Value, cwd: &Path| {
        let output = fs.run(fs.shell(&BTreeMap::new(), &options.to_string(), cwd), 0);
        let paths = std::str::from_utf8(&output).unwrap();
        assert!(paths.ends_with('\0'));
        paths
            .split_terminator('\0')
            .map(PathBuf::from)
            .collect::<BTreeSet<_>>()
    };
    let expected = |paths: &[&str]| {
        paths
            .iter()
            .map(|path| fs.root.join(path))
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        run(json!({"kind":"file","extensions":["pdf"]}), &alias),
        expected(&["space '雪.PDF", "line\nbreak.pdf", "nested/deep/a.pdf"])
    );
    assert_eq!(
        run(
            json!({"kind":"file","extensions":["pdf"],"recursive":false,"hidden":true}),
            &fs.root
        ),
        expected(&["space '雪.PDF", "line\nbreak.pdf", ".top.pdf"])
    );
    assert_eq!(
        run(
            json!({"kind":"directory","roots":[".hidden",fs.root.join("nested")],"recursive":false}),
            &fs.root
        ),
        expected(&[".hidden", "nested", "nested/deep"])
    );
    assert_eq!(
        run(json!({"kind":"file","hidden":true}), &alias),
        expected(&[
            "space '雪.PDF",
            "line\nbreak.pdf",
            "other.txt",
            ".top.pdf",
            ".hidden/a.pdf",
            "nested/deep/a.pdf"
        ])
    );
}

#[test]
fn structured_shell_uses_cumulative_candidates_and_stops_after_hard_failure() {
    let fs = ShellFixture::new();
    for dir in ["success", "partial", "empty"] {
        std::fs::create_dir(fs.root.join(dir)).unwrap();
    }
    fs.stub(
        "find",
        r#"case "$PWD" in
    */success) printf '%s/selected\000' "$PWD";;
    */partial) printf '%s/selected\000' "$PWD"; exit 1;;
    */empty) exit 1;;
    *) exit 2;;
esac"#,
    );
    for (roots, status, selected) in [
        (vec!["success", "empty"], 0, Some("success")),
        (vec!["partial"], 0, Some("partial")),
        (vec!["empty", "success"], 10, None),
        (vec!["success", "missing"], 10, None),
    ] {
        let raw = json!({"kind":"file","roots":roots}).to_string();
        let output = fs.run(fs.shell(&BTreeMap::new(), &raw, &fs.root), status);
        let expected = selected
            .map(|root| format!("{}/{root}/selected\0", fs.root.display()))
            .unwrap_or_default();
        assert_eq!(output, expected.as_bytes(), "{roots:?}");
        assert_eq!(
            decode_selection(text(&output), true).unwrap(),
            expected.strip_suffix('\0')
        );
    }
}

#[test]
fn structured_shell_clears_fzf_output_on_cancel_or_error_and_cleans_up() {
    let fs = ShellFixture::new();
    let raw = r#"{"kind":"file"}"#;
    for (fzf_status, shell_status) in [(1, 0), (130, 0), (2, 12)] {
        fs.stub(
            "fzf",
            &format!("printf '/already-selected\\000'\nexit {fzf_status}"),
        );
        let output = fs.run(fs.shell(&BTreeMap::new(), raw, &fs.root), shell_status);
        assert!(output.is_empty(), "{fzf_status}");
    }
    fs.stub("fzf", r#"kill -"$PICKER_SIGNAL" "$PPID""#);
    for (signal, status) in [("HUP", 129), ("INT", 130), ("TERM", 143)] {
        let mut shell = fs.shell(&BTreeMap::new(), raw, &fs.root);
        shell.env("PICKER_SIGNAL", signal);
        assert!(fs.run(shell, status).is_empty());
    }
    std::fs::remove_file(fs.bin.join("fzf")).unwrap();
    let mut shell = fs.shell(&BTreeMap::new(), raw, &fs.root);
    shell.env("PATH", &fs.bin);
    assert!(fs.run(shell, 11).is_empty());
}

#[test]
fn legacy_shell_lists_literal_names_from_a_real_repository() {
    let fs = ShellFixture::new();
    // The legacy path uses a line protocol, so the repository's own path cannot contain a LF.
    let repo = fs.root.parent().unwrap().join("repo");
    let isolate_git = |command: &mut Command| {
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.excludesFile")
            .env("GIT_CONFIG_VALUE_0", "/dev/null")
            .env_remove("GIT_CONFIG_PARAMETERS");
    };
    let mut git = Command::new("git");
    isolate_git(&mut git);
    let created = git
        .args(["init", "--template="])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    for name in [" leading and trailing ", "a'\"雪,#?%2C.pdf", "a\r"] {
        std::fs::write(repo.join(name), "").unwrap();
        let mut shell = fs.shell(&BTreeMap::new(), "", &repo);
        isolate_git(&mut shell);
        shell.env(
            "PATH",
            format!("{}:{}", fs.bin.display(), std::env::var("PATH").unwrap()),
        );
        let output = fs.run(shell, 0);
        assert_eq!(
            decode_selection(text(&output), false).unwrap(),
            repo.join(name).to_str()
        );
        std::fs::remove_file(repo.join(name)).unwrap();
    }
}
