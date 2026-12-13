use super::*;
use std::fs;
use std::io::Seek;
use std::os::fd::AsFd;
use std::os::unix::fs::symlink;
use tempfile::{tempdir, TempDir};

const NAME: &str = "plugin.kdl";
const VALID: &str = "runner \"exec\"\r\ncommand \"demo\" \"雪\"\r\n";

fn label() -> &'static Path {
    Path::new(OsStr::from_bytes(b"./raw-\xff\n//./plugin.kdl"))
}

fn fixture() -> (TempDir, File) {
    let dir = tempdir().unwrap();
    let parent = File::open(dir.path()).unwrap();
    (dir, parent)
}

fn file_error(parent: &File, name: &str, selected: &Path) -> FileError {
    let error = read_manifest(parent.as_fd(), OsStr::new(name), selected).unwrap_err();
    let message = error.to_string();
    let ManifestReadError::File { path, source } = error else {
        panic!("expected a file error, got {error}");
    };
    assert_eq!(path.as_os_str().as_bytes(), selected.as_os_str().as_bytes());
    assert_eq!(message, format!("{}: {source}", Excerpt::path(selected)));
    source
}

#[test]
fn binds_to_the_held_parent_across_replacement_and_reuses_it_after_error() {
    let root = tempdir().unwrap();
    let original = root.path().join("original");
    fs::create_dir(&original).unwrap();
    let selected = original.join("chosen.kdl");
    fs::write(&selected, VALID).unwrap();
    let parent = File::open(&original).unwrap();
    fs::rename(&original, root.path().join("moved")).unwrap();
    fs::create_dir(&original).unwrap();
    fs::write(&selected, "runner \"exec\"\ncommand \"replacement\"").unwrap();

    let read = || read_manifest(parent.as_fd(), OsStr::new("chosen.kdl"), &selected).unwrap();
    let expected = parse_manifest(&selected, VALID).unwrap();
    assert_eq!(read(), expected);
    assert!(matches!(
        file_error(&parent, NAME, label()),
        FileError::Open(error) if error.kind() == io::ErrorKind::NotFound
    ));
    assert_eq!(read(), expected);
}

#[test]
fn rejects_invalid_raw_names_and_directory_spellings_before_lookup() {
    let (dir, parent) = fixture();
    fs::write(dir.path().join(NAME), VALID).unwrap();
    for name in [
        "",
        ".",
        "..",
        "/plugin.kdl",
        "./plugin.kdl",
        "../plugin.kdl",
        "sub/plugin.kdl",
        "sub//plugin.kdl",
        "plugin.kdl/",
    ] {
        assert!(
            matches!(file_error(&parent, name, label()), FileError::InvalidName),
            "{name:?}"
        );
    }
    assert!(matches!(
        file_error(&parent, "plugin.kdl\0", label()),
        FileError::Nul(_)
    ));
    for suffix in [
        "",
        "/",
        "plugin.kdl/",
        "plugin.kdl//",
        "plugin.kdl/.",
        "plugin.kdl/..",
    ] {
        let path = PathBuf::from(format!("./raw//{suffix}"));
        assert!(
            matches!(file_error(&parent, NAME, &path), FileError::DirectoryForm),
            "{path:?}"
        );
    }
    assert!(matches!(
        file_error(&parent, NAME, Path::new("dir//other.kdl")),
        FileError::NameMismatch
    ));
}

#[test]
fn refuses_a_final_symlink_to_a_valid_manifest() {
    let (dir, parent) = fixture();
    fs::write(dir.path().join("target"), VALID).unwrap();
    symlink("target", dir.path().join(NAME)).unwrap();
    assert!(matches!(
        file_error(&parent, NAME, label()),
        FileError::Open(_)
    ));
}

#[test]
fn rejects_an_opened_directory_and_writerless_fifo_before_reading() {
    let (dir, parent) = fixture();
    let path = dir.path().join(NAME);
    fs::create_dir(&path).unwrap();
    assert!(matches!(
        file_error(&parent, NAME, label()),
        FileError::NotRegular
    ));
    fs::remove_dir(&path).unwrap();
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: path is a live, NUL-terminated string in our temporary directory.
    let status = unsafe { libc::mkfifo(path.as_ptr(), 0o600) };
    assert_eq!(status, 0, "mkfifo: {}", io::Error::last_os_error());
    assert!(matches!(
        file_error(&parent, NAME, label()),
        FileError::NotRegular
    ));
}

#[test]
fn opens_close_on_exec() {
    let (dir, parent) = fixture();
    fs::write(dir.path().join(NAME), VALID).unwrap();
    let file = open_manifest(parent.as_fd(), OsStr::new(NAME), label()).unwrap();
    // SAFETY: file owns the live descriptor and F_GETFD needs no third argument.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0, "fcntl: {}", io::Error::last_os_error());
    assert_ne!(flags & libc::FD_CLOEXEC, 0);
}

#[test]
fn accepts_exactly_64_kib_and_checks_size_before_decoding() {
    let (dir, parent) = fixture();
    let path = dir.path().join(NAME);
    let exact = format!("{VALID}{}", " ".repeat(65_536 - VALID.len()));
    fs::write(&path, &exact).unwrap();
    assert_eq!(
        read_manifest(parent.as_fd(), OsStr::new(NAME), label()).unwrap(),
        parse_manifest(label(), &exact).unwrap()
    );
    for extra in [b' ', 0xff] {
        let mut bytes = exact.as_bytes().to_vec();
        bytes.push(extra);
        fs::write(&path, bytes).unwrap();
        let error = file_error(&parent, NAME, label());
        assert!(matches!(error, FileError::TooLarge));
        assert!(error.to_string().contains("65536 bytes"));
    }
}

#[test]
fn stops_after_one_extra_byte_even_mid_character() {
    let (dir, parent) = fixture();
    let path = dir.path().join(NAME);
    let large = format!(
        "{VALID}{}{}",
        " ".repeat(65_536 - VALID.len()),
        "雪".repeat(100_000)
    );
    fs::write(&path, large).unwrap();
    assert!(matches!(
        file_error(&parent, NAME, label()),
        FileError::TooLarge
    ));
    let mut file = File::open(path).unwrap();
    assert!(matches!(read_source(&mut file), Err(FileError::TooLarge)));
    assert_eq!(file.stream_position().unwrap(), 65_537);
}

#[test]
fn rejects_invalid_utf8_and_escapes_the_original_label() {
    let (dir, parent) = fixture();
    let mut bytes = VALID.as_bytes().to_vec();
    bytes.push(0xff);
    fs::write(dir.path().join(NAME), bytes).unwrap();
    let error = read_manifest(parent.as_fd(), OsStr::new(NAME), label()).unwrap_err();
    assert!(error
        .to_string()
        .starts_with(r#""./raw-\xff\n//./plugin.kdl": manifest must be UTF-8"#));
    let ManifestReadError::File {
        path,
        source: FileError::Utf8(cause),
    } = error
    else {
        panic!("expected invalid UTF-8, got {error}");
    };
    assert_eq!(path.as_os_str().as_bytes(), label().as_os_str().as_bytes());
    assert_eq!(cause.valid_up_to(), VALID.len());
}

#[test]
fn preserves_parser_diagnostics_including_original_spans_and_coordinates() {
    let (dir, parent) = fixture();
    for (source, syntax) in [
        (" \r\n// 雪\r\nrunner \"exec\" /-", true),
        (" \r\n// 雪\r\nrunner \"exec\"\ncommand 123", false),
    ] {
        fs::write(dir.path().join(NAME), source).unwrap();
        let expected = parse_manifest(label(), source).unwrap_err();
        let error = read_manifest(parent.as_fd(), OsStr::new(NAME), label()).unwrap_err();
        assert_eq!(error.to_string(), expected.to_string());
        let ManifestReadError::Parse(actual) = error else {
            panic!("expected a parser diagnostic, got {error}");
        };
        assert_eq!(actual, expected);
        let diagnostic = match actual {
            ManifestTextError::Syntax { diagnostic, .. } => {
                assert!(syntax);
                diagnostic
            },
            ManifestTextError::Validation(diagnostic) => {
                assert!(!syntax);
                diagnostic
            },
        };
        assert!(diagnostic.span.is_some());
        assert_eq!(
            diagnostic.source_path.as_os_str().as_bytes(),
            label().as_os_str().as_bytes()
        );
    }
}
