//! Asset checks and live Steel parity fixtures for the builtin web app.
//!
//! These run without Node so the asset tree, its import graph, the vendored
//! libraries and the HTML sinks are verified by every `cargo x test`.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use yinz_builtins::web_render as rust;
use yinz_steel::Runtime;

use crate::{asset_dir, builtin_path, install};

/// Extensions the asset loader serves and the builtin generation retains.
const SERVED_EXTENSIONS: &[&str] = &[
    "js",
    "mjs",
    "css",
    "svg",
    "png",
    "ico",
    "webmanifest",
    "shortcut",
    "json",
    "woff2",
    "txt",
];
/// Installed but deliberately unserved provenance records.
const UNSERVED_RECORDS: &[&str] = &["vendor/VENDOR.md"];
const MAX_DIRECTORY_DEPTH: usize = 6;
const MAX_SERVED_FILES: usize = 256;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;
/// Module scripts the page templates load.
const ENTRY_MODULES: &[&str] = &["app.js", "login.js"];
/// JavaScript files intentionally shipped without being imported from an entry module.
const UNREACHABLE_MODULES: &[&str] = &["sw.js"];
/// The one audited non-literal `import(`: plugin section modules, whose URLs come
/// from the normalized bootstrap. See `views/section.js`.
const AUDITED_DYNAMIC_IMPORT: (&str, &str) = (
    "views/section.js",
    "const importSection = (url) => import(url);",
);
const NON_LITERAL_IMPORT: &str = "<non-literal dynamic import>";

fn static_dir() -> PathBuf {
    asset_dir().join("web/static")
}

fn web_app_source() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../yinz-steel/src/web_app.scm");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {path:?}: {error}"))
}

/// Every regular file beneath `root`, as sorted `/`-separated relative paths.
fn tree_files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, files: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(root, &entry.path(), files);
            } else {
                assert!(kind.is_file(), "not a regular file: {:?}", entry.path());
                let relative = entry.path().strip_prefix(root).unwrap().to_owned();
                files.push(relative.to_str().unwrap().replace('\\', "/"));
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    files
}

fn read_static(relative: &str) -> String {
    let path = static_dir().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {path:?}: {error}"))
}

fn extension(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
}

fn script_files() -> Vec<String> {
    tree_files(&static_dir())
        .into_iter()
        .filter(|path| matches!(extension(path), "js" | "mjs"))
        .collect()
}

/// Scripts written for this app, excluding the audited vendor directory.
fn application_scripts() -> Vec<String> {
    script_files()
        .into_iter()
        .filter(|path| !path.starts_with("vendor/"))
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

// ------------------------------------------------------------- registry/install

#[test]
fn web_is_a_registered_builtin_that_installs_its_whole_tree() {
    let builtin = yinz_runtime::builtins::lookup("web").unwrap();
    assert_eq!(builtin.destination, yinz_builtins::Destination::Sdk);
    let source = asset_dir();
    let data = tempfile::tempdir().unwrap();
    install(&source, data.path()).unwrap();
    let installed = data.path().join("plugins/builtins");
    for root in [&source, &installed] {
        for retired in ["web.scm", "web.test.scm"] {
            assert!(!root.join(retired).exists(), "{retired} in {root:?}");
        }
    }
    let error = builtin_path(data.path(), "web").unwrap_err();
    assert!(
        error.to_string().contains("has no Scheme source"),
        "{error:#}"
    );
    let shipped = tree_files(&source.join("web"));
    assert!(shipped.contains(&"static/app.js".to_owned()));
    assert_eq!(tree_files(&installed.join("web")), shipped);
    for path in &shipped {
        assert_eq!(
            std::fs::read(installed.join("web").join(path)).unwrap(),
            std::fs::read(source.join("web").join(path)).unwrap(),
            "installed web/{path} differs from the shipped file"
        );
    }
}

// ---------------------------------------------------------------- tree checks

#[test]
fn static_tree_serves_only_allowlisted_files_within_limits() {
    let root = static_dir();
    let mut served = 0;
    let mut total = 0;
    for path in tree_files(&root) {
        let depth = path.matches('/').count();
        assert!(depth <= MAX_DIRECTORY_DEPTH, "{path} is too deep");
        if UNSERVED_RECORDS.contains(&path.as_str()) {
            continue;
        }
        assert!(
            SERVED_EXTENSIONS.contains(&extension(&path)),
            "{path} would be installed but never served"
        );
        let length = std::fs::metadata(root.join(&path)).unwrap().len();
        assert!(length <= MAX_FILE_BYTES, "{path} exceeds the file limit");
        served += 1;
        total += length;
    }
    assert!(served <= MAX_SERVED_FILES, "{served} served files");
    assert!(total <= MAX_TOTAL_BYTES, "{total} served bytes");
    for record in UNSERVED_RECORDS {
        assert!(root.join(record).is_file(), "missing record {record}");
    }
}

/// Map an absolute `/static/...` URL path to the static tree, failing on escapes.
fn static_url_exists(url: &str) -> bool {
    let Some(relative) = url.strip_prefix("/static/") else {
        return false;
    };
    let relative = Path::new(relative);
    relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        && static_dir().join(relative).is_file()
}

#[test]
fn page_and_manifest_references_exist() {
    let source = web_app_source();
    let literal = Regex::new(r#""(/static/[^"]*)""#).unwrap();
    let mut referenced = BTreeSet::new();
    for capture in literal.captures_iter(&source) {
        let url = &capture[1];
        if url == "/static/" {
            continue; // The asset mount point itself.
        }
        assert!(
            static_url_exists(url),
            "web_app.scm references missing {url}"
        );
        referenced.insert(url.to_owned());
    }
    for expected in [
        "/static/app.js",
        "/static/login.js",
        "/static/app.css",
        "/static/manifest.webmanifest",
        "/static/icon.svg",
    ] {
        assert!(
            referenced.contains(expected),
            "pages no longer load {expected}"
        );
    }
    assert!(source.contains(r#"(yinz-web-assets "/static/" "builtin:web/static")"#));
    // Every `/static/` literal inside the static tree must exist too.
    let embedded = Regex::new(r#"(/static/[^"'`)\s]+)"#).unwrap();
    for path in tree_files(&static_dir()) {
        if !matches!(extension(&path), "js" | "css" | "webmanifest") {
            continue;
        }
        let text = read_static(&path);
        for capture in embedded.captures_iter(&text) {
            assert!(
                static_url_exists(&capture[1]),
                "{path} references missing {}",
                &capture[1]
            );
        }
    }
}

fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
    assert_eq!(&bytes[12..16], b"IHDR", "PNG must start with IHDR");
    let word = |offset: usize| u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
    (word(16), word(20))
}

#[test]
fn manifest_icons_and_ios_installation_metadata_match_files() {
    let manifest: Value = serde_json::from_str(&read_static("manifest.webmanifest")).unwrap();
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["start_url"], "/");
    assert_eq!(manifest["scope"], "/");
    assert_eq!(manifest["id"], "/");
    assert!(web_app_source().contains("apple-mobile-web-app-capable"));
    assert!(web_app_source().contains("apple-touch-icon"));
    // start_url is the app page the builtin publishes.
    assert!(web_app_source().contains(r#"(yinz-web-page "/" "#));
    assert!(
        manifest
            .as_object()
            .unwrap()
            .keys()
            .all(|key| !key.to_ascii_lowercase().contains("serviceworker")),
        "manifest must not declare a service worker"
    );
    let icons = manifest["icons"].as_array().unwrap();
    assert!(icons.len() >= 3);
    for icon in icons {
        let src = icon["src"].as_str().unwrap();
        assert!(static_url_exists(src), "missing icon {src}");
        let relative = src.strip_prefix("/static/").unwrap();
        let declared = icon["type"].as_str().unwrap();
        let sizes = icon["sizes"].as_str().unwrap();
        match extension(relative) {
            "png" => {
                assert_eq!(declared, "image/png", "{src}");
                let (width, height) =
                    png_dimensions(&std::fs::read(static_dir().join(relative)).unwrap());
                assert_eq!(sizes, format!("{width}x{height}"), "{src}");
            },
            "svg" => {
                assert_eq!(declared, "image/svg+xml", "{src}");
                assert_eq!(sizes, "any", "{src}");
            },
            other => panic!("unexpected icon type {other} for {src}"),
        }
    }
    assert!(read_static("push.js").contains("register('/static/sw.js', { scope: '/'"));
    assert!(
        !read_static("sw.js").contains("caches."),
        "private content must never be cached"
    );
}

// --------------------------------------------------------------- import graph

/// Module specifiers in static/dynamic imports and re-exports, including minified code.
fn module_specifiers(source: &str) -> Vec<String> {
    let patterns = [
        // `import x from "y"`, `export { x } from "y"`, minified `from"y"`.
        r#"\bfrom\s*(?:'([^'\n]*)'|"([^"\n]*)")"#,
        // Side-effect `import "y"`.
        r#"\bimport\s*(?:'([^'\n]*)'|"([^"\n]*)")"#,
        // Dynamic `import("y")`; a non-literal argument captures nothing and fails below.
        r#"\bimport\s*\(\s*(?:'([^'\n]*)'|"([^"\n]*)"|`([^`\n]*)`)?"#,
    ];
    let mut specifiers = Vec::new();
    for pattern in patterns {
        for capture in Regex::new(pattern).unwrap().captures_iter(source) {
            let specifier = capture
                .iter()
                .skip(1)
                .flatten()
                .next()
                .map_or_else(|| NON_LITERAL_IMPORT.to_owned(), |m| m.as_str().to_owned());
            specifiers.push(specifier);
        }
    }
    specifiers
}

/// Resolve a relative specifier from `importer`, both relative to static/.
fn resolve_specifier(importer: &str, specifier: &str) -> Result<String, String> {
    if !(specifier.starts_with("./") || specifier.starts_with("../")) {
        return Err(format!("{importer} imports non-relative {specifier:?}"));
    }
    let mut parts: Vec<&str> = importer.split('/').collect();
    parts.pop();
    for part in specifier.split('/') {
        match part {
            "." => {},
            ".." => {
                parts
                    .pop()
                    .ok_or_else(|| format!("{importer} imports {specifier:?} outside static/"))?;
            },
            "" => return Err(format!("{importer} imports malformed {specifier:?}")),
            part => parts.push(part),
        }
    }
    let resolved = parts.join("/");
    if static_dir().join(&resolved).is_file() {
        Ok(resolved)
    } else {
        Err(format!("{importer} imports missing {specifier:?}"))
    }
}

/// Every module reachable from `entries`, mapped to its resolved imports.
fn import_graph(entries: &[&str]) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut graph = BTreeMap::new();
    let mut pending: Vec<String> = entries.iter().map(|entry| (*entry).to_owned()).collect();
    while let Some(module) = pending.pop() {
        if graph.contains_key(&module) {
            continue;
        }
        let imports = module_specifiers(&read_static(&module))
            .iter()
            // Only the audited section loader may import a computed URL; its
            // single occurrence is pinned by the test below.
            .filter(|specifier| {
                !(module == AUDITED_DYNAMIC_IMPORT.0 && *specifier == NON_LITERAL_IMPORT)
            })
            .map(|specifier| resolve_specifier(&module, specifier))
            .collect::<Result<Vec<_>, _>>()?;
        pending.extend(imports.iter().cloned());
        graph.insert(module, imports);
    }
    Ok(graph)
}

#[test]
fn import_graph_is_relative_confined_and_complete() {
    let graph = import_graph(ENTRY_MODULES).unwrap();
    // The vendored hooks build must import Preact through its rewritten specifier.
    assert_eq!(graph["vendor/hooks.module.js"], ["vendor/preact.module.js"]);
    assert!(graph["views/ui.js"].contains(&"vendor/htm.module.js".to_owned()));
    let reachable: BTreeSet<&str> = graph.keys().map(String::as_str).collect();
    for module in ["section-host.js", "views/section.js", "views/shell.js"] {
        assert!(reachable.contains(module), "{module} is not reachable");
    }
    for path in script_files() {
        assert!(
            reachable.contains(path.as_str()) || UNREACHABLE_MODULES.contains(&path.as_str()),
            "{path} is shipped but not imported from {ENTRY_MODULES:?}"
        );
    }
}

#[test]
fn the_only_non_literal_import_is_the_audited_section_loader() {
    let (audited, definition) = AUDITED_DYNAMIC_IMPORT;
    let call = Regex::new(r"\bimport\s*\(").unwrap();
    for path in script_files() {
        let source = read_static(&path);
        let calls: Vec<usize> = call.find_iter(&source).map(|found| found.start()).collect();
        if path != audited {
            assert!(calls.is_empty(), "{path} uses a dynamic import");
            continue;
        }
        let start = source.find(definition).expect("importSection definition");
        assert_eq!(calls.len(), 1, "{path} has more than the audited import(");
        assert!(
            (start..start + definition.len()).contains(&calls[0]),
            "{path}: import( outside importSection"
        );
        assert_eq!(
            module_specifiers(&source)
                .iter()
                .filter(|specifier| *specifier == NON_LITERAL_IMPORT)
                .count(),
            1
        );
    }
    // Outside the audited module, the same specifier still fails resolution.
    assert!(resolve_specifier("views/list.js", NON_LITERAL_IMPORT).is_err());
}

#[test]
fn import_parser_rejects_unsafe_specifiers() {
    assert_eq!(
        module_specifiers(
            "import a from './a.js';\nexport { b } from \"../b.js\";\nimport './c.js';\n\
             const d = import('./d.js');\nimport{x as y}from\"./e.js\";"
        ),
        ["./a.js", "../b.js", "./e.js", "./c.js", "./d.js"]
    );
    assert_eq!(
        module_specifiers("const e = import(name);"),
        ["<non-literal dynamic import>"]
    );
    for specifier in [
        "preact",
        "https://example.com/x.js",
        "//example.com/x.js",
        "/static/app.js",
        "../../escape.js",
        "./missing.js",
        "<non-literal dynamic import>",
    ] {
        assert!(
            resolve_specifier("views/ui.js", specifier).is_err(),
            "{specifier} must be rejected"
        );
    }
    assert_eq!(
        resolve_specifier("views/ui.js", "../vendor/preact.module.js").unwrap(),
        "vendor/preact.module.js"
    );
}

// ---------------------------------------------------------- vendor provenance

struct VendorRecord {
    packages: BTreeMap<String, (String, String)>,
    shipped: BTreeMap<String, String>,
}

/// Cells of every Markdown table row whose first cell is not a header or rule.
fn table_rows(markdown: &str) -> Vec<Vec<String>> {
    markdown
        .lines()
        .filter(|line| line.starts_with('|') && !line.starts_with("|---"))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().trim_matches('`').to_owned())
                .collect()
        })
        .collect()
}

fn parse_vendor_record(markdown: &str) -> VendorRecord {
    let mut packages = BTreeMap::new();
    let mut shipped = BTreeMap::new();
    for row in table_rows(markdown) {
        match row.as_slice() {
            [name, version, _license, tarball, _, _] if name != "Package" => {
                packages.insert(name.clone(), (version.clone(), tarball.clone()));
            },
            [file, _source, _upstream, digest] if file != "Shipped file" => {
                shipped.insert(file.clone(), digest.clone());
            },
            _ => {},
        }
    }
    VendorRecord { packages, shipped }
}

/// Check every file in a vendor directory against the digests in its VENDOR.md.
fn verify_vendor_directory(directory: &Path) -> Result<VendorRecord, String> {
    let markdown = std::fs::read_to_string(directory.join("VENDOR.md"))
        .map_err(|error| format!("read VENDOR.md: {error}"))?;
    let record = parse_vendor_record(&markdown);
    let present: BTreeSet<String> = tree_files(directory)
        .into_iter()
        .filter(|file| file != "VENDOR.md")
        .collect();
    let recorded: BTreeSet<String> = record.shipped.keys().cloned().collect();
    if present != recorded {
        return Err(format!(
            "vendor files {present:?} differ from VENDOR.md {recorded:?}"
        ));
    }
    for (file, expected) in &record.shipped {
        let bytes =
            std::fs::read(directory.join(file)).map_err(|error| format!("{file}: {error}"))?;
        let actual = sha256_hex(&bytes);
        if &actual != expected {
            return Err(format!(
                "{file} has SHA-256 {actual}, VENDOR.md records {expected}"
            ));
        }
    }
    Ok(record)
}

#[test]
fn vendored_libraries_match_their_recorded_provenance() {
    let record = verify_vendor_directory(&static_dir().join("vendor")).unwrap();
    let packages: Vec<(&str, &str, &str)> = record
        .packages
        .iter()
        .map(|(name, (version, tarball))| (name.as_str(), version.as_str(), tarball.as_str()))
        .collect();
    assert_eq!(
        packages,
        [
            (
                "@xterm/xterm",
                "6.0.0",
                "https://registry.npmjs.org/@xterm/xterm/-/xterm-6.0.0.tgz"
            ),
            (
                "htm",
                "3.1.1",
                "https://registry.npmjs.org/htm/-/htm-3.1.1.tgz"
            ),
            (
                "preact",
                "10.29.8",
                "https://registry.npmjs.org/preact/-/preact-10.29.8.tgz"
            ),
        ]
    );
    let recorded: Vec<&str> = record.shipped.keys().map(String::as_str).collect();
    assert_eq!(
        recorded,
        [
            "LICENSE-Nerd-Fonts.txt",
            "LICENSE-Terminess.txt",
            "LICENSE-htm.txt",
            "LICENSE-preact.txt",
            "LICENSE-xterm.txt",
            "TerminessNerdFontMono-Regular-extended.woff2",
            "TerminessNerdFontMono-Regular-latin.woff2",
            "hooks.module.js",
            "htm.module.js",
            "preact.module.js",
            "xterm.css",
            "xterm.mjs"
        ]
    );
    assert!(read_static("vendor/LICENSE-preact.txt").contains("The MIT License"));
    assert!(read_static("vendor/LICENSE-htm.txt").contains("Apache License"));
}

#[test]
fn vendor_verification_rejects_tampered_and_unrecorded_files() {
    let copy = |name: &str| {
        let directory = tempfile::tempdir().unwrap();
        for file in tree_files(&static_dir().join("vendor")) {
            std::fs::copy(
                static_dir().join("vendor").join(&file),
                directory.path().join(&file),
            )
            .unwrap();
        }
        assert!(
            verify_vendor_directory(directory.path()).is_ok(),
            "{name}: pristine copy"
        );
        directory
    };
    let tampered = copy("tampered");
    let target = tampered.path().join("preact.module.js");
    let mut bytes = std::fs::read(&target).unwrap();
    bytes.extend_from_slice(b"\n;globalThis.x=1;");
    std::fs::write(&target, bytes).unwrap();
    let error = verify_vendor_directory(tampered.path()).err().unwrap();
    assert!(error.contains("preact.module.js has SHA-256"), "{error}");

    let unrecorded = copy("unrecorded");
    std::fs::write(unrecorded.path().join("extra.module.js"), "export {}").unwrap();
    assert!(verify_vendor_directory(unrecorded.path()).is_err());
}

// -------------------------------------------------------------- HTML sinks

/// Tokens whose every use in shipped JavaScript must be accounted for.
const SINK_TOKENS: &[&str] = &[
    "dangerouslySetInnerHTML",
    "innerHTML",
    "outerHTML",
    "insertAdjacentHTML",
    "document.write",
    "eval(",
    "Function(",
    "import(",
    "setAttribute",
    ".style",
    "serviceWorker",
    "<script",
    "importmap",
];

/// Audited sink tokens in each vendored renderer file; absent tokens must not occur.
///
/// Preact's DOM diff is the renderer behind `dangerouslySetInnerHTML`, so its dist
/// necessarily writes `innerHTML`, and it sets attributes and `style` properties
/// from props. The application only reaches the HTML sink through `ServerHtml`
/// (checked below). Vendor files are not exempt: these counts are paired with
/// the VENDOR.md digest check, so changing any vendor file requires re-auditing
/// it and updating both records.
const VENDOR_SINKS: &[(&str, &[(&str, usize)])] = &[
    ("vendor/xterm.mjs", &[("setAttribute", 22), (".style", 120)]),
    ("vendor/hooks.module.js", &[]),
    ("vendor/htm.module.js", &[]),
    (
        "vendor/preact.module.js",
        &[
            ("dangerouslySetInnerHTML", 2),
            ("innerHTML", 3),
            ("setAttribute", 2),
            (".style", 4),
        ],
    ),
];

fn sink_counts(source: &str) -> BTreeMap<&'static str, usize> {
    SINK_TOKENS
        .iter()
        .map(|token| (*token, count(source, token)))
        .filter(|(_, found)| *found > 0)
        .collect()
}

#[test]
fn vendor_sink_tokens_match_the_audit_for_the_recorded_digests() {
    verify_vendor_directory(&static_dir().join("vendor")).unwrap();
    let audited: BTreeSet<&str> = VENDOR_SINKS.iter().map(|(path, _)| *path).collect();
    let shipped: BTreeSet<String> = script_files()
        .into_iter()
        .filter(|path| path.starts_with("vendor/"))
        .collect();
    assert_eq!(
        shipped.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        audited
    );
    for (path, expected) in VENDOR_SINKS {
        let expected: BTreeMap<&str, usize> = expected.iter().copied().collect();
        assert_eq!(sink_counts(&read_static(path)), expected, "{path}");
    }
}

#[test]
fn application_html_sink_is_only_server_html() {
    let mut sinks = Vec::new();
    for path in application_scripts() {
        for (offset, _) in read_static(&path).match_indices("dangerouslySetInnerHTML") {
            sinks.push((path.clone(), offset));
        }
    }
    let ui = read_static("views/ui.js");
    let start = ui
        .find("export function ServerHtml(")
        .expect("ServerHtml component");
    let end = start + ui[start..].find("\n}").expect("end of ServerHtml");
    assert_eq!(sinks.len(), 1, "{sinks:?}");
    let (path, offset) = &sinks[0];
    assert_eq!(path, "views/ui.js");
    assert!((start..end).contains(offset), "sink outside ServerHtml");
}

#[test]
fn application_scripts_avoid_other_dynamic_html_and_code_sinks() {
    let forbidden = [
        ("innerHTML", r"innerHTML"),
        ("outerHTML", r"outerHTML"),
        ("insertAdjacentHTML", r"insertAdjacentHTML"),
        ("document.write", r"document\s*\.\s*write"),
        ("eval", r"\beval\s*\("),
        ("Function constructor", r"\bFunction\s*\("),
        ("style property", r"\.style\b"),
        ("style attribute", r#"setAttribute\s*\(\s*['"`]style"#),
        ("inline style", r"\bstyle\s*="),
        ("string event handler", r#"\bon[a-zA-Z]+\s*=\s*["']"#),
        ("script element", r"(?i)<script"),
        ("import map", r"(?i)importmap"),
        ("javascript: URL", r"(?i)javascript:"),
    ];
    let patterns: Vec<(&str, Regex)> = forbidden
        .iter()
        .map(|(name, pattern)| (*name, Regex::new(pattern).unwrap()))
        .collect();
    for path in application_scripts() {
        let source = read_static(&path);
        for (name, pattern) in &patterns {
            if let Some(found) = pattern.find(&source) {
                panic!("{path} uses {name}: {:?}", found.as_str());
            }
        }
    }
}

// ------------------------------------------------------------ page templates

#[test]
fn page_templates_load_external_modules_without_inline_code() {
    // The builtin app's pages.
    let tags = Regex::new("<script[^>]*>").unwrap();
    let inline = Regex::new(r#"<[^>]*\s(?:style|on[a-z]+)="#).unwrap();
    for (page, module) in [("app", "/static/app.js"), ("login", "/static/login.js")] {
        let context = rust::standard_context(page, &json!({}), &[]);
        let html = rust::document(&context).unwrap().into_string();
        let external = format!(r#"<script src="{module}" type="module">"#);
        assert_eq!(
            tags.find_iter(&html)
                .map(|tag| tag.as_str())
                .collect::<Vec<_>>(),
            [CONFIG_TAG, &external],
            "pages must load only external module scripts"
        );
        assert!(html.contains(&format!("{external}</script>")), "{html}");
        assert!(html.contains("viewport-fit=cover"), "{html}");
        assert!(!html.contains("<style"), "{html}");
        assert!(!inline.is_match(&html), "{html}");
    }

    // The public Steel app's templates.
    let source = web_app_source();
    // Raw HTML is permitted only from string literals written in this file.
    for (offset, _) in source.match_indices("(yinz-html-raw") {
        let argument = source[offset + "(yinz-html-raw".len()..].trim_start();
        assert!(
            argument.starts_with('"'),
            "yinz-html-raw with a computed argument"
        );
    }
    let scripts: Vec<&str> = Regex::new(r#"\(yinz-h\s+"script"[^\n]*"#)
        .unwrap()
        .find_iter(&source)
        .map(|found| found.as_str())
        .collect();
    assert_eq!(
        scripts,
        [r#"(yinz-h "script" (hash "type" "module" "src" src))) (hash-ref context "scripts"))))"#],
        "pages must load only external module scripts"
    );
    assert!(source.contains(r#"(if (equal? page "login") "/static/login.js" "/static/app.js")"#));
    assert!(source.contains(r#"(yinz-html-json-script "yinz-config" (hash-ref context "config"))"#));
    assert!(
        Regex::new(r#""viewport" "content" "[^"]*viewport-fit=cover[^"]*""#)
            .unwrap()
            .is_match(&source)
    );
    assert!(
        !source.contains(r#""style""#),
        "templates must not use inline style"
    );
    assert!(
        !Regex::new(r#""on[a-z]+""#).unwrap().is_match(&source),
        "templates must not use inline event handlers"
    );
}

const MIB: usize = 1024 * 1024;
const HTML_LIMIT: usize = 4 * MIB;
const CONFIG_TAG: &str = r#"<script type="application/json" id="yinz-config">"#;

fn renderer_oracle() -> Runtime {
    // The public Steel app is the reference for the Rust renderer.
    let (mut runtime, _) = crate::tests::plugin_with_source(
        "web-app",
        &crate::fixture_source("testing-fixtures/web-app").unwrap(),
        json!({}),
        BTreeMap::new(),
        "",
    );
    runtime
        .eval(
            r#"
        (define (render-context configuration page)
          (set! %web-app-config (%web-app-bootstrap configuration))
          (%web-app-context page))
        (define (render-piece name input)
          (yinz-html (yinz-web-hook name input)))
        (define (render-badge input) (yinz-html (%web-app-badge input)))
        (define (render-attempt name input budget plain)
          (define result (%web-app-with-markdown-state (if (json-null? budget) #f budget) plain
            (lambda () (%web-app-html name input))))
          (list (car result) (cdr result)))
        (define (render-history input) (%web-app-page input #f))
        (define (render-reader input) (%web-app-reader input))
        (define (render-validate input)
          (%web-validate-response (yinz-web-json input)))
    "#,
        )
        .unwrap();
    runtime
}

fn invoke(runtime: &mut Runtime, name: &str, arguments: Vec<Value>) -> Value {
    runtime
        .invoke(name, arguments)
        .unwrap_or_else(|err| panic!("{name}: {err:#}"))
}

fn steel_piece(runtime: &mut Runtime, name: &str, input: &Value) -> Value {
    invoke(runtime, "render-piece", vec![json!(name), input.clone()])
}

fn bootstrap_payload(html: &str) -> (&str, &str, &str) {
    assert_eq!(html.matches("id=\"yinz-config\"").count(), 1);
    let (before, script) = html.split_once(CONFIG_TAG).unwrap();
    let (script, after) = script.split_once("</script>").unwrap();
    (before, script, after)
}

fn assert_document(rust: &str, steel: &str, config: &Value) {
    let (rust_before, rust_script, rust_after) = bootstrap_payload(rust);
    let (steel_before, steel_script, steel_after) = bootstrap_payload(steel);
    assert_eq!(rust_before, steel_before);
    assert_eq!(rust_after, steel_after);
    for script in [rust_script, steel_script] {
        assert_eq!(&serde_json::from_str::<Value>(script).unwrap(), config);
        assert!(!script.contains(['<', '>', '&', '\u{2028}', '\u{2029}']));
    }
}

#[test]
fn rust_render_documents_and_title_boundaries() {
    let mut steel = renderer_oracle();
    let assets = Regex::new(r#"(?:href|src)="(/static/[^"]+)""#).unwrap();
    let special = "a </script>&'\u{2028}\u{2029}🦀";
    for (title, expected) in [
        (Value::Null, "yinz".to_owned()),
        (json!(special), special.to_owned()),
        (json!("🦀".repeat(64)), "🦀".repeat(64)),
        (json!("🦀".repeat(65)), "yinz".to_owned()),
        (json!("é".repeat(65)), "yinz".to_owned()),
        (json!("a\n"), "yinz".to_owned()),
        (json!("a\u{0085}b"), "yinz".to_owned()),
        (json!("\u{00a0}\u{2003}"), "yinz".to_owned()),
    ] {
        for page in ["app", "login"] {
            let configuration = json!({"title": title, "poll": null, "sections": [0]});
            let context = rust::standard_context(page, &configuration, &[]);
            assert_eq!(context["title"], expected);
            assert_eq!(
                invoke(
                    &mut steel,
                    "render-context",
                    vec![configuration, json!(page)]
                ),
                context
            );
            let document = rust::document(&context).unwrap();
            let html = document.as_str();
            let reference = steel_piece(&mut steel, "document", &context);
            assert_document(html, reference.as_str().unwrap(), &context["config"]);
            let marker = if page == "login" {
                "id=\"login-form\""
            } else {
                "id=\"app\""
            };
            assert!(html.contains(marker));
            if expected == special {
                assert!(html.contains("a &lt;/script&gt;&amp;&#39;"));
                let (_, raw, _) = bootstrap_payload(html);
                for escape in [r"\u003c/script\u003e", r"\u0026", r"\u2028", r"\u2029"] {
                    assert!(raw.contains(escape), "{raw}");
                }
            }
            assert_eq!(
                assets.captures_iter(html).count(),
                if page == "login" { 5 } else { 6 }
            );
            for url in assets.captures_iter(html) {
                assert!(static_url_exists(&url[1]), "{url:?}");
            }
        }
    }
}

#[test]
fn rust_render_document_forwards_context_and_composes_nested_hooks() {
    let mut steel = renderer_oracle();
    steel.eval(r#"
        (define render-captured (hash))
        (define (render-args) render-captured)
        (define (capture name next context)
          (set! render-captured (hash-insert render-captured name context))
          (next context))
        (yinz-web-hook-wrap! "document" (lambda (next context)
          (capture "document" next (%async-get context "next" context))))
        (yinz-web-hook-wrap! "head" (lambda (next context)
          (if (hash-contains? context "head_styles")
            (cons (yinz-h "meta" (hash "name" "renderer-test" "content" "head"))
              (capture "head" next (hash-insert context "styles" (hash-ref context "head_styles"))))
            (next context))))
        (define (wrap-body name next context)
          (if (hash-contains? context "body_scripts")
            (cons (yinz-h "p" (hash "class" (string-append "custom-" name)) "wrapper")
              (capture name next (hash-insert (hash-insert context "scripts" (hash-ref context "body_scripts"))
                "config" (hash-ref context "body_config"))))
            (next context)))
        (yinz-web-hook-wrap! "shell" (lambda (next context) (wrap-body "shell" next context)))
        (yinz-web-hook-wrap! "login" (lambda (next context) (wrap-body "login" next context)))
        (define (render-default name context)
          (yinz-html ((cond ((equal? name "head") %web-app-head)
                           ((equal? name "shell") %web-app-shell)
                           (else %web-app-login)) context)))
    "#).unwrap();

    for (initial_page, page, styles, scripts, render_body) in [
        (
            "login",
            "app",
            json!(["/z.css?x=1&y=2", "/a.css"]),
            json!(["/z.js", "/a.js"]),
            rust::shell as fn(&Value) -> _,
        ),
        ("app", "login", json!([]), json!([]), rust::login),
    ] {
        let body_name = if page == "login" { "login" } else { "shell" };
        let sections = [
            json!({"id": "z", "label": "Z < &", "module": "/static/plugins/z/index.js"}),
            json!({"id": "a", "label": "A", "module": "/static/plugins/a/index.js"}),
        ];
        let config = rust::standard_context(page, &json!({"title": "a </script>&"}), &sections)
            ["config"]
            .clone();
        let mut context = rust::standard_context(page, &json!({"title": "new <title>&"}), &[]);
        context["head_styles"] = styles.clone();
        context["body_scripts"] = scripts.clone();
        context["body_config"] = config.clone();
        let mut original = rust::standard_context(initial_page, &Value::Null, &[]);
        original["next"] = context.clone();
        let reference = steel_piece(&mut steel, "document", &original);
        let captured = invoke(&mut steel, "render-args", vec![]);
        assert_eq!(captured["document"], context);
        let mut head_input = context.clone();
        head_input["styles"] = styles;
        assert_eq!(captured["head"], head_input);
        let mut body_input = context.clone();
        body_input["scripts"] = scripts;
        body_input["config"] = config.clone();
        assert_eq!(captured[body_name], body_input);
        assert_eq!(config["sections"], json!(sections));

        let reference_head = invoke(
            &mut steel,
            "render-default",
            vec![json!("head"), head_input.clone()],
        );
        let reference_body = invoke(
            &mut steel,
            "render-default",
            vec![json!(body_name), body_input.clone()],
        );
        let composed_head = |received: &Value| {
            assert_eq!(received, &context);
            let head = rust::head(&head_input)?;
            assert_eq!(head.as_str(), reference_head.as_str().unwrap());
            let mut composed =
                rust::Html::from_trusted("<meta content=\"head\" name=\"renderer-test\">".into())?;
            composed.append(&head)?;
            Ok(composed)
        };
        let composed_body = |received: &Value| {
            assert_eq!(received, &context);
            let body = render_body(&body_input)?;
            assert_document(body.as_str(), reference_body.as_str().unwrap(), &config);
            let mut composed =
                rust::Html::from_trusted(format!("<p class=\"custom-{body_name}\">wrapper</p>"))?;
            composed.append(&body)?;
            Ok(composed)
        };
        let wrong_body = |_: &Value| panic!("selected the initial page's body");
        let rendered = if page == "login" {
            rust::document_with(&context, composed_head, wrong_body, composed_body)
        } else {
            rust::document_with(&context, composed_head, composed_body, wrong_body)
        }
        .unwrap();
        let html = rendered.as_str();
        assert_document(html, reference.as_str().unwrap(), &config);
        assert!(html.contains("<title>new &lt;title&gt;&amp;</title>"));
        if page == "app" {
            assert!(html.contains("<body><p class=\"custom-shell\">wrapper</p><div id=\"app\">"));
            assert!(html.find("/z.css?x=1&amp;y=2").unwrap() < html.find("/a.css").unwrap());
            assert!(html.find("/z.js").unwrap() < html.find("/a.js").unwrap());
        } else {
            assert!(
                html.contains("<body><p class=\"custom-login\">wrapper</p><main class=\"login\">")
            );
            assert!(!html.contains("rel=\"stylesheet\""));
            assert!(!html.contains("type=\"module\""));
        }
    }
}

#[test]
fn rust_render_documents_with_replacement_title_children() {
    let mut steel = renderer_oracle();
    steel
        .eval(
            r#"
        (define (replace-title next context)
          (next (if (hash-contains? context "replacement_title")
            (hash-insert context "title" (hash-ref context "replacement_title")) context)))
        (yinz-web-hook-wrap! "head" replace-title)
        (yinz-web-hook-wrap! "login" replace-title)
    "#,
        )
        .unwrap();

    for (title, expected) in [
        (Value::Null, ""),
        (json!(false), ""),
        (json!(42.0), "42"),
        (json!(u64::MAX), "18446744073709551615"),
        (json!(["<🦀>", [false, "&", null, 7]]), "&lt;🦀&gt;&amp;7"),
    ] {
        for page in ["app", "login"] {
            let mut context = rust::standard_context(page, &Value::Null, &[]);
            context["replacement_title"] = title.clone();
            let render = |piece: fn(&Value) -> _, received: &Value| {
                let mut replaced = received.clone();
                replaced["title"] = received["replacement_title"].clone();
                piece(&replaced)
            };
            let reference = steel_piece(&mut steel, "document", &context);
            let document = rust::document_with(
                &context,
                |received| render(rust::head, received),
                rust::shell,
                |received| render(rust::login, received),
            )
            .unwrap();
            let html = document.as_str();
            assert_document(html, reference.as_str().unwrap(), &context["config"]);
            assert!(html.contains(&format!("<title>{expected}</title>")));
            if page == "login" {
                assert!(html.contains(&format!("<h1>{expected}</h1>")));
                assert!(html.contains("id=\"login-form\""));
                assert!(html.contains("/static/login.js"));
            } else {
                assert!(html.contains("id=\"app\""));
            }
        }
    }

    for title in [json!(true), json!({"html": "<b>"})] {
        let mut context = rust::standard_context("login", &Value::Null, &[]);
        context["replacement_title"] = title.clone();
        context["title"] = title;
        for (name, render) in [
            ("head", rust::head as fn(&Value) -> _),
            ("login", rust::login),
        ] {
            assert!(
                render(&context).is_err(),
                "Rust {name} accepted an invalid child"
            );
            assert!(
                steel
                    .invoke("render-piece", vec![json!(name), context.clone()])
                    .is_err(),
                "Steel {name} accepted an invalid child"
            );
        }
    }
}

#[test]
fn rust_render_document_replacement_title_depth() {
    let mut steel = renderer_oracle();
    steel
        .eval(
            r#"
        (define (replace-title next context)
          (if (hash-contains? context "replacement_title")
            (cons (yinz-h "script" (hash "src" "/wrapper.js" "type" "module"))
              (next (hash-insert context "title" (hash-ref context "replacement_title"))))
            (next context)))
        (yinz-web-hook-wrap! "head" replace-title)
        (yinz-web-hook-wrap! "login" replace-title)
    "#,
        )
        .unwrap();

    let with_title = |piece: fn(&Value) -> anyhow::Result<rust::Html>, context: &Value| {
        let mut replaced = context.clone();
        replaced["title"] = context["replacement_title"].clone();
        let mut fragment = rust::Html::from_trusted(
            r#"<script src="/wrapper.js" type="module"></script>"#.into(),
        )?;
        fragment.append(&piece(&replaced)?)?;
        Ok(fragment)
    };
    for (page, piece, render_piece, limit) in [
        ("app", "head", rust::head as fn(&Value) -> _, 60),
        ("login", "login", rust::login, 59),
    ] {
        let mut context = rust::standard_context(page, &Value::Null, &[]);
        for lists in limit..=limit + 2 {
            context["replacement_title"] =
                (0..lists).fold(json!("<depth>"), |child, _| json!([child, false]));
            let reference = steel_piece(&mut steel, piece, &context);
            let standalone = with_title(render_piece, &context).unwrap();
            if page == "login" {
                assert_document(
                    standalone.as_str(),
                    reference.as_str().unwrap(),
                    &context["config"],
                );
            } else {
                assert_eq!(standalone.as_str(), reference.as_str().unwrap());
            }

            let reference = steel.invoke("render-piece", vec![json!("document"), context.clone()]);
            let document = rust::document_with(
                &context,
                |context| with_title(rust::head, context),
                rust::shell,
                |context| with_title(rust::login, context),
            );
            if lists == limit {
                assert_document(
                    document.unwrap().as_str(),
                    reference.unwrap().as_str().unwrap(),
                    &context["config"],
                );
            } else {
                let err = reference.unwrap_err();
                assert!(format!("{err:#}").contains("HTML depth exceeds 64"));
                assert_eq!(
                    document
                        .expect_err("over-depth document must fail")
                        .to_string(),
                    "HTML depth exceeds 64",
                    "{page} with {lists} title lists"
                );
            }
        }
    }
}

#[test]
fn rust_render_document_rejects_invalid_assets_and_oversized_bootstrap_input() {
    let mut steel = renderer_oracle();
    let mut context = rust::standard_context("app", &Value::Null, &[]);
    for url in [
        "//remote",
        "/foo%2fbar",
        "/foo%5Cbar",
        "/x%7f",
        "/a b",
        "/a\\b",
        "https://host/x",
    ] {
        context["styles"] = json!([url]);
        context["scripts"] = json!([url]);
        for (name, render) in [
            ("head", rust::head as fn(&Value) -> _),
            ("shell", rust::shell),
            ("login", rust::login),
        ] {
            assert!(render(&context).is_err(), "{name}: {url}");
            let err = steel
                .invoke("render-piece", vec![json!(name), context.clone()])
                .unwrap_err();
            assert!(format!("{err:#}").contains("unsafe HTML URL"), "{err:#}");
        }
    }

    context["scripts"] = json!([]);
    let zeros = vec![0; 50_000];
    let exact = HTML_LIMIT - (32 + 32 + 50_000 * 32 + 3 + 3 + 2);
    for length in [exact, exact + 1, 2_600_000] {
        context["config"] = json!({"n": zeros, "s": "a".repeat(length)});
        assert!(serde_json::to_vec(&context["config"]).unwrap().len() < HTML_LIMIT);
        for (name, render) in [
            ("shell", rust::shell as fn(&Value) -> _),
            ("login", rust::login),
        ] {
            let reference = steel.invoke("render-piece", vec![json!(name), context.clone()]);
            if length == exact {
                let html = render(&context).unwrap();
                assert_document(
                    html.as_str(),
                    reference.unwrap().as_str().unwrap(),
                    &context["config"],
                );
            } else {
                assert!(render(&context)
                    .unwrap_err()
                    .to_string()
                    .contains("JSON script exceeds 4 MiB"));
                let err = reference.unwrap_err();
                assert!(
                    format!("{err:#}").contains("JSON script exceeds 4 MiB"),
                    "{err:#}"
                );
            }
        }
    }
}

#[test]
fn rust_render_agent_rows_badges_headers_and_details() {
    let mut steel = renderer_oracle();
    let empty_row = rust::row(&json!({})).unwrap();
    assert_eq!(
        empty_row.as_str(),
        steel_piece(&mut steel, "agent-row", &json!({}))
            .as_str()
            .unwrap()
    );
    assert!(!empty_row.as_str().contains("agent-reply"));
    let badge = json!({"text": "<&", "tone": "info\"'&"});
    assert_eq!(
        rust::badge(&badge).unwrap().as_str(),
        invoke(&mut steel, "render-badge", vec![badge.clone()])
            .as_str()
            .unwrap()
    );
    assert!(rust::badge(&badge)
        .unwrap()
        .as_str()
        .contains(r#"data-tone="info&quot;&#39;&amp;">&lt;&amp;"#));
    for (len, truncated, state, status) in [
        (159, false, "waiting", "needs input"),
        (160, false, "busy", "working"),
        (161, false, "idle", "idle"),
        (161, true, "waiting", "needs input"),
        (159, true, "waiting", "custom status"),
    ] {
        let row = json!({
            "title": "\u{2003}", "pane": "π<&", "glyph": "🦀", "provider": "Codex",
            "project": " <repo> ", "branch": "branch", "state": state, "status": status,
            "badges": [badge, null, {"tone": false, "text": "🦀"}],
            "last_reply": {"text": "é".repeat(len), "truncated": truncated},
        });
        let html = rust::row(&row).unwrap();
        assert_eq!(
            html.as_str(),
            steel_piece(&mut steel, "agent-row", &row).as_str().unwrap()
        );
        assert!(html.as_str().contains("[π&lt;&amp;] Codex"));
        assert!(html.as_str().contains(&format!(
            "<p class=\"agent-reply\">{}{}</p>",
            "é".repeat(len.min(160)),
            if truncated || len > 160 { "…" } else { "" }
        )));
        assert_eq!(
            html.as_str().contains("data-redundant-state"),
            status != "custom status"
        );
    }

    let row = json!({"provider": "Codex", "project": null, "branch": "main"});
    let html = rust::row(&row).unwrap();
    assert_eq!(
        html.as_str(),
        steel_piece(&mut steel, "agent-row", &row).as_str().unwrap()
    );
    assert!(html
        .as_str()
        .contains("<div class=\"agent-meta\">Codex · main</div>"));

    for (live, header, id) in [
        (
            json!({"host": " target<& ", "provider": "\u{00a0}", "activity": " now ",
            "glyph": "🦀", "state": " busy ", "pane": " 9 ", "status": " working "}),
            json!({"session_id": "run Ω", "task": "before", "branch": "no branch"}),
            "<dt>Run</dt><dd>Ω</dd>",
        ),
        (
            Value::Null,
            json!({"session_id": "session ", "status": "\u{2003}", "task": "<&",
            "project": " repo ", "branch": " main ", "location": "here", "started": "then"}),
            "<dt>Session</dt><dd>—</dd>",
        ),
        (Value::Null, json!({}), "<dt>Session</dt><dd>—</dd>"),
    ] {
        let context = json!({"live": live, "header": header});
        let html = rust::header(&context).unwrap();
        assert_eq!(
            html.as_str(),
            steel_piece(&mut steel, "agent-header", &context)
                .as_str()
                .unwrap()
        );
        assert!(html.as_str().contains(id));
        if live.is_object() {
            assert!(html.as_str().contains(" @target&lt;&amp;"));
            assert!(html.as_str().contains("<dd>now</dd>"));
        } else {
            assert!(html.as_str().contains("Agent · —"));
        }
    }

    for text in [json!("details\n<&'"), Value::Null] {
        let input = json!({"details": text});
        let details = rust::details(&input).unwrap();
        assert_eq!(
            details.as_str(),
            steel_piece(&mut steel, "details", &input).as_str().unwrap()
        );
    }
}

fn check_attempt(
    steel: &mut Runtime,
    name: &str,
    input: &Value,
    budget: Option<usize>,
    plain: bool,
    expected_rich: Option<bool>,
) -> Option<rust::Html> {
    let result = match name {
        "event-body" => rust::event(input, budget, plain),
        "reader" => rust::reader(input, budget, plain),
        _ => panic!("unexpected attempt {name}"),
    };
    let reference = steel.invoke(
        "render-attempt",
        vec![json!(name), input.clone(), json!(budget), json!(plain)],
    );
    if let Some(rich) = expected_rich {
        let rendered = result.unwrap();
        let reference = reference.unwrap();
        assert_eq!(rendered.used_markdown, rich, "{name}");
        assert_eq!(reference[1], rich, "{name}");
        let steel_html = reference[0].as_str().unwrap();
        assert!(
            rendered.html.as_str() == steel_html,
            "{name}: Rust HTML {} bytes, Steel HTML {} bytes",
            rendered.html.as_str().len(),
            steel_html.len()
        );
        Some(rendered.html)
    } else {
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("HTML exceeds 4 MiB"));
        let err = reference.unwrap_err();
        assert!(format!("{err:#}").contains("HTML exceeds 4 MiB"), "{err:#}");
        None
    }
}

fn string_cost(text: &str) -> usize {
    serde_json::to_string(text).unwrap().len() - 2
}

#[test]
fn rust_render_rich_literal_and_exact_json_escape_budget() {
    let mut steel = renderer_oracle();
    let input = json!({"markdown":
        "See docs/guide.md:3 and [ok](https://example.org) [no](javascript:bad).\n\n| a | b |\n| - | - |\n| `z` | w |"
    });
    let rich = check_attempt(&mut steel, "event-body", &input, None, false, Some(true)).unwrap();
    let html = rich.as_str();
    for marker in [
        "<table>",
        r#"data-file-path="docs/guide.md""#,
        r#"rel="noopener noreferrer""#,
    ] {
        assert!(html.contains(marker), "{html}");
    }
    assert!(!html.contains("href=\"javascript:"));
    let cost = string_cost(html);
    assert!(cost > html.len());
    check_attempt(
        &mut steel,
        "event-body",
        &input,
        Some(cost),
        false,
        Some(true),
    );
    let plain = check_attempt(
        &mut steel,
        "event-body",
        &input,
        Some(cost - 1),
        false,
        Some(false),
    )
    .unwrap();
    assert!(plain
        .as_str()
        .starts_with("<pre class=\"markdown\">See docs/guide.md:3"));

    for literal in [
        json!({"kind": "tool_call", "markdown": "<b>&"}),
        json!({"kind": "tool_result", "markdown": "<b>&"}),
        json!({"range": {}, "markdown": "<b>&"}),
    ] {
        let html =
            check_attempt(&mut steel, "event-body", &literal, None, false, Some(false)).unwrap();
        assert_eq!(
            html.as_str(),
            "<pre class=\"event-tool\">&lt;b&gt;&amp;</pre>"
        );
    }

    let input = json!({"header": "Header<&", "markdown": "**hello**", "tool": "literal<&\n"});
    let reader = check_attempt(&mut steel, "reader", &input, None, false, Some(true)).unwrap();
    let html = reader.as_str();
    assert!(html.starts_with("<article class=\"reader\"><h2>Header&lt;&amp;</h2>"));
    assert!(html.ends_with("<pre class=\"reader-tool\">literal&lt;&amp;\n</pre></article>"));
    let cost = string_cost(html);
    check_attempt(&mut steel, "reader", &input, Some(cost), false, Some(true));
    check_attempt(
        &mut steel,
        "reader",
        &input,
        Some(cost - 1),
        false,
        Some(false),
    );

    let mut payload = input;
    payload["navigation"] = json!({"before": 3, "after": 5});
    payload["html"] = json!("");
    payload["padding"] = json!("");
    let skeleton = serde_json::to_vec(&payload).unwrap().len();
    for (budget, expected_rich) in [(cost, true), (cost - 1, false)] {
        payload["padding"] = json!("x".repeat(HTML_LIMIT - skeleton - budget));
        let result = rust::enrich_reader(&payload, rust::reader).unwrap();
        let reference = invoke(&mut steel, "render-reader", vec![payload.clone()]);
        assert!(
            result == reference,
            "reader enrichment differs at budget {budget}"
        );
        assert_eq!(result["navigation"], payload["navigation"]);
        let html = result["html"].as_str().unwrap();
        assert_eq!(html.contains("<div class=\"markdown\">"), expected_rich);
        assert_eq!(html.contains("<pre class=\"markdown\">"), !expected_rich);
    }
}

fn expands_to(bytes: usize) -> String {
    "&".repeat(bytes / 5) + &"x".repeat(bytes % 5)
}

#[test]
fn rust_render_source_and_raw_html_limits() {
    let mut steel = renderer_oracle();
    for size in [MIB - 1, MIB, MIB + 1] {
        let input = json!({"markdown": "x".repeat(size)});
        check_attempt(
            &mut steel,
            "event-body",
            &input,
            None,
            false,
            Some(size <= MIB),
        );
    }
    for size in [HTML_LIMIT - 1, HTML_LIMIT, HTML_LIMIT + 1] {
        let plain_size = "<pre class=\"markdown\"></pre>".len();
        let literal_size = "<pre class=\"event-tool\"></pre>".len();
        let reader_size = concat!(
            "<article class=\"reader\"><h2>&lt;</h2><pre class=\"markdown\">*x*</pre>",
            "<pre class=\"reader-tool\"></pre></article>"
        )
        .len();
        for (name, input) in [
            (
                "event-body",
                json!({"markdown": expands_to(size - plain_size)}),
            ),
            (
                "event-body",
                json!({"kind": "tool_call", "markdown": expands_to(size - literal_size)}),
            ),
            (
                "event-body",
                json!({"range": {}, "markdown": expands_to(size - literal_size)}),
            ),
            (
                "reader",
                json!({"header": "<", "markdown": "*x*", "tool": expands_to(size - reader_size)}),
            ),
        ] {
            let expected = (size <= HTML_LIMIT).then_some(false);
            if let Some(html) = check_attempt(&mut steel, name, &input, None, true, expected) {
                assert_eq!(html.as_str().len(), size, "{name}");
            }
        }
        let rich_size = "<div class=\"markdown\"><p></p>\n</div>".len();
        let input = json!({"markdown": expands_to(size - rich_size)});
        let rendered = check_attempt(
            &mut steel,
            "event-body",
            &input,
            None,
            false,
            Some(size <= HTML_LIMIT),
        )
        .unwrap();
        assert_eq!(
            rendered.as_str().len(),
            if size <= HTML_LIMIT {
                size
            } else {
                size - rich_size + plain_size
            }
        );
    }

    check_attempt(
        &mut steel,
        "event-body",
        &json!({"markdown": "<".repeat(1_100_000)}),
        None,
        false,
        None,
    );
}

fn history(events: Value) -> Value {
    json!({
        "header": {"details": "history <details>", "session_id": "run r"},
        "live": null, "events": events, "before": {"revision": 4}, "after": null,
    })
}

fn history_chrome(payload: &Value) -> (rust::Html, rust::Html) {
    (
        rust::header(&json!({"live": payload["live"], "header": payload["header"]})).unwrap(),
        rust::details(&json!({"details": payload["header"]["details"]})).unwrap(),
    )
}

fn rust_history(
    payload: &Value,
    render: impl FnMut(&Value, Option<usize>, bool) -> anyhow::Result<rust::Rendered>,
) -> Value {
    let (header, details) = history_chrome(payload);
    rust::enrich_history(payload, header, details, render).unwrap()
}

fn pad_history(payload: &mut Value, fragment_budget: usize) {
    payload["padding"] = json!("");
    let mut skeleton = payload.clone();
    let (header, details) = history_chrome(payload);
    skeleton["header_html"] = json!(header.as_str());
    skeleton["details_html"] = json!(details.as_str());
    for event in skeleton["events"].as_array_mut().unwrap() {
        event["html"] = json!("");
    }
    let bytes = serde_json::to_vec(&skeleton).unwrap().len();
    payload["padding"] = json!("s".repeat(HTML_LIMIT - bytes - fragment_budget));
}

fn wrapped_event(
    input: &Value,
    budget: Option<usize>,
    plain: bool,
) -> anyhow::Result<rust::Rendered> {
    let mut effective = input.clone();
    if let Some(next) = input.get("next_text") {
        effective["markdown"] = next.clone();
    }
    let rendered = rust::event(&effective, budget, plain)?;
    let key = if rendered.used_markdown {
        "rich_pad"
    } else {
        "plain_pad"
    };
    let pad = input[key].as_str().unwrap_or_default();
    Ok(rust::Rendered {
        html: rust::Html::from_trusted(format!("{}{pad}", rendered.html.as_str()))?,
        used_markdown: rendered.used_markdown,
    })
}

fn compare_history(steel: &mut Runtime, payload: &Value, result: &Value) {
    let reference = invoke(steel, "render-history", vec![payload.clone()]);
    assert!(*result == reference, "enriched history differs");
}

#[test]
fn rust_render_history_hook_budget_and_stable_retries() {
    let mut steel = renderer_oracle();
    steel
        .eval(
            r#"
        (yinz-web-hook-wrap! "event-body" (lambda (next event)
          (define result (next (hash-insert event "markdown" (%async-get event "next_text"
            (%async-get event "markdown" "")))))
          (define rich (starts-with? (yinz-html result) "<div class=\"markdown\">"))
          (list result (%async-get event (if rich "rich_pad" "plain_pad") ""))))
    "#,
        )
        .unwrap();
    let empty = history(json!([]));
    let result = rust_history(&empty, wrapped_event);
    compare_history(&mut steel, &empty, &result);
    assert_eq!(result["events"], json!([]));
    assert_eq!(result["before"], empty["before"]);
    assert_eq!(
        result["details_html"],
        "<pre class=\"details\">history &lt;details&gt;</pre>"
    );

    for (second_pad, fallback_index) in [("", 0), ("second costs more", 1)] {
        let first = json!({"revision": 1, "markdown": "discarded", "next_text": "**first**", "rich_pad": "fixture"});
        let second = json!({"revision": 2, "markdown": "**other**", "rich_pad": format!("fixture{second_pad}")});
        let last = json!({"revision": 3, "kind": "tool_call", "markdown": "<&\n".repeat(60)});
        let initial_costs = [&first, &second, &last]
            .map(|input| string_cost(wrapped_event(input, None, false).unwrap().html.as_str()));
        assert_eq!(initial_costs[0] == initial_costs[1], fallback_index == 0);
        let plain = wrapped_event([&first, &second][fallback_index], Some(0), true).unwrap();
        let saving = initial_costs[fallback_index] - string_cost(plain.html.as_str());
        assert!(saving > 0);
        let mut payload = history(json!([first, second, last]));
        pad_history(&mut payload, initial_costs.iter().sum::<usize>() - saving);
        let result = rust_history(&payload, wrapped_event);
        compare_history(&mut steel, &payload, &result);
        assert_eq!(serde_json::to_vec(&result).unwrap().len(), HTML_LIMIT);
        for index in [0, 1, 2] {
            let event = &result["events"][index];
            assert_eq!(event["revision"], index + 1);
            assert_eq!(event["markdown"], payload["events"][index]["markdown"]);
            let html = event["html"].as_str().unwrap();
            if index == fallback_index {
                assert_eq!(html, plain.html.as_str());
            } else if index < 2 {
                assert!(html.starts_with("<div class=\"markdown\">"));
                assert!(html.contains(if index == 0 {
                    "<strong>first</strong>"
                } else {
                    "<strong>other</strong>"
                }));
            } else {
                assert!(html.starts_with("<pre class=\"event-tool\">"));
            }
        }
    }

    let mut input = json!({"markdown": "**wrapped**", "rich_pad": "wrapper output"});
    let core = rust::event(&input, None, false).unwrap();
    let budget = string_cost(core.html.as_str());
    let rich_cost = string_cost(wrapped_event(&input, None, false).unwrap().html.as_str());
    let plain_cost = string_cost(wrapped_event(&input, None, true).unwrap().html.as_str());
    for (pad, rich_expected) in [
        (0, false),
        (rich_cost - plain_cost, true),
        (rich_cost - plain_cost + 1, true),
    ] {
        input["plain_pad"] = json!("p".repeat(pad));
        let mut payload = history(json!([input]));
        pad_history(&mut payload, budget);
        let mut attempts = Vec::new();
        let result = rust_history(&payload, |input, budget, plain| {
            attempts.push((budget, plain));
            wrapped_event(input, budget, plain)
        });
        assert_eq!(attempts, [(Some(budget), false), (Some(0), true)]);
        compare_history(&mut steel, &payload, &result);
        let html = result["events"][0]["html"].as_str().unwrap();
        assert_eq!(html.starts_with("<div class=\"markdown\">"), rich_expected);
        assert_eq!(html.ends_with("wrapper output"), rich_expected);
    }

    let mut payload = history(json!([{"markdown": "**negative**"}]));
    payload["padding"] = json!("x".repeat(HTML_LIMIT));
    let result = rust_history(&payload, |input, budget, plain| {
        assert_eq!((budget, plain), (Some(0), false));
        wrapped_event(input, budget, plain)
    });
    compare_history(&mut steel, &payload, &result);
    assert!(result["events"][0]["html"]
        .as_str()
        .unwrap()
        .starts_with("<pre"));
}

#[test]
fn rust_render_enrichment_skeleton_limits_precede_callbacks() {
    let mut steel = renderer_oracle();
    steel
        .eval(
            r#"
        (define render-calls 0)
        (define (render-call-count) render-calls)
        (define (count-render next context)
          (set! render-calls (+ render-calls 1))
          (next context))
        (yinz-web-hook-wrap! "event-body" count-render)
        (yinz-web-hook-wrap! "reader" count-render)
    "#,
        )
        .unwrap();

    for (name, overhead) in [("render-history", 34), ("render-reader", 39)] {
        // Each skeleton visit counts once for a key or value, plus one extra per string value.
        for items in [Some(100_000), Some(100_001), None] {
            let mut page = history(json!([{"markdown": "**short**"}]));
            if let Some(items) = items {
                page["suppressed_result_revisions"] = json!(vec![0; items - overhead]);
            } else {
                // The reader input charges 134 bytes besides the padding contents.
                // Both inputs fit the bridge until enrichment adds HTML fields.
                page["padding"] = json!("é".repeat((64 * MIB - 134) / 2));
            }
            let payload = if name == "render-history" {
                page
            } else {
                json!({"header": "Title", "markdown": "**short**", "tool": "", "page": page})
            };
            if items.is_some() {
                assert!(serde_json::to_vec(&payload).unwrap().len() < HTML_LIMIT);
            }
            let before = invoke(&mut steel, "render-call-count", vec![])
                .as_u64()
                .unwrap();
            let reference = steel.invoke(name, vec![payload.clone()]);
            let mut calls = 0;
            let result = if name == "render-history" {
                let (header, details) = history_chrome(&payload);
                rust::enrich_history(&payload, header, details, |input, budget, plain| {
                    calls += 1;
                    rust::event(input, budget, plain)
                })
            } else {
                rust::enrich_reader(&payload, |input, budget, plain| {
                    calls += 1;
                    rust::reader(input, budget, plain)
                })
            };
            let after = invoke(&mut steel, "render-call-count", vec![])
                .as_u64()
                .unwrap();
            if items == Some(100_000) {
                assert_eq!(after - before, 1, "Steel {name}");
                assert_eq!(calls, 1, "Rust {name}");
                assert!(result.unwrap() == reference.unwrap(), "{name} differs");
            } else {
                assert_eq!(after - before, 0, "Steel {name}");
                assert_eq!(calls, 0, "Rust {name}");
                let reference_err = reference.unwrap_err();
                assert!(
                    reference_err
                        .to_string()
                        .starts_with(&format!("calling Steel function {name}:")),
                    "{reference_err:#}"
                );
                for err in [result.unwrap_err(), reference_err] {
                    assert!(
                        format!("{err:#}").contains("JSON bridge value exceeds size limit"),
                        "{err:#}"
                    );
                }
            }
        }
    }
}

#[test]
fn rust_render_http_body_limit_is_after_enrichment() {
    let mut steel = renderer_oracle();
    let markdown = "x".repeat(2_100_000);
    let payload = history(json!([{"revision": 4, "markdown": markdown}]));
    let rendered_history = rust_history(&payload, rust::event);
    compare_history(&mut steel, &payload, &rendered_history);
    assert!(
        rendered_history["events"][0]["html"]
            .as_str()
            .unwrap()
            .len()
            < HTML_LIMIT
    );
    assert!(rendered_history["events"][0]["html"]
        .as_str()
        .unwrap()
        .starts_with("<pre"));

    let reader =
        json!({"header": "Title", "markdown": markdown, "tool": "<&", "navigation": [4, 3]});
    let rendered_reader = rust::enrich_reader(&reader, rust::reader).unwrap();
    let reference = invoke(&mut steel, "render-reader", vec![reader.clone()]);
    assert!(
        rendered_reader == reference,
        "large enriched reader differs"
    );
    let fragment = rendered_reader["html"].as_str().unwrap();
    assert!(fragment.len() < HTML_LIMIT && fragment.contains("<pre class=\"markdown\">"));
    assert_eq!(rendered_reader["navigation"], reader["navigation"]);

    for rendered in [rendered_history, rendered_reader] {
        assert!(serde_json::to_vec(&rendered).unwrap().len() > HTML_LIMIT);
        let err = steel.invoke("render-validate", vec![rendered]).unwrap_err();
        assert!(
            format!("{err:#}").contains("invalid HTTP body size"),
            "{err:#}"
        );
    }

    let mut payload = history(json!([{"kind": "tool_result", "markdown": "é<&\"\n"}]));
    let fragment = rust::event(&payload["events"][0], None, false).unwrap();
    pad_history(&mut payload, string_cost(fragment.html.as_str()));
    let exact = rust_history(&payload, rust::event);
    compare_history(&mut steel, &payload, &exact);
    assert_eq!(serde_json::to_vec(&exact).unwrap().len(), HTML_LIMIT);
    let validated = invoke(&mut steel, "render-validate", vec![exact]);
    assert_eq!(validated["body"].as_str().unwrap().len(), HTML_LIMIT);
}
