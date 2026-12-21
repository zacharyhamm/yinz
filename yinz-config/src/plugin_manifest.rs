//! Typed declarations for manifest plugins, validated independently of any runner.

use icu_properties::{
    props::{DefaultIgnorableCodePoint, GeneralCategory, GeneralCategoryGroup},
    CodePointMapData, CodePointSetData,
};
use kdl::{KdlDocument, KdlEntry, KdlNode};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use yinz_types::data::PermissionType;

mod leaf;
mod text;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod file;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use file::{
    inspect_manifest, read_agent_provider, read_manifest, ManifestFile, ManifestFileError,
    ManifestInspection,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod paths;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod reader;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use paths::{
    discover_manifest_path, native::*, validation::*, ManifestLinkTarget,
    ManifestPathAdmissionError, ManifestPathAuxiliaryError, ManifestPathComponent,
    ManifestPathDeclaration, ManifestPathDiscovery, ManifestPathField, ManifestPathLinkRole,
    ManifestPathOrigin, ManifestPathOutcome, ManifestPathParent, ManifestPathPhase,
    ManifestPathStep, NativePathMetadata,
};

/// Inclusive limit on the decoded UTF-8 bytes of one path or program declaration.
/// The text parser has its own input budget. Source labels and argv are outside this limit.
pub const MAX_MANIFEST_DECLARATION_BYTES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginManifest {
    pub launch: ManifestLaunch,
    pub pane: PaneDeclaration,
    pub workers: Vec<String>,
    pub permissions: Vec<PermissionType>,
    pub agent_provider: Option<String>,
    pub build: Option<ManifestCommand>,
    pub name: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestLaunch {
    Exec(ManifestCommand),
    Configured { runner: String, entrypoint: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestCommand {
    pub program: ManifestProgram,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestProgram {
    /// A slashless program name to look up at launch.
    Lookup(String),
    /// The original decoded Unix path spelling, relative to the manifest directory.
    RelativePath(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PaneDeclaration {
    #[default]
    None,
    Always,
    Unless {
        key: String,
        value: String,
    },
}

impl PaneDeclaration {
    pub fn applies(&self, configuration: &BTreeMap<String, String>) -> bool {
        match self {
            Self::None => false,
            Self::Always => true,
            Self::Unless { key, value } => configuration.get(key) != Some(value),
        }
    }
}

/// A half-open UTF-8 byte range. For text parsing it refers to the original source.
/// For borrowed validation its accuracy depends on the caller's AST spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestSpan {
    pub byte_offset: usize,
    pub byte_len: usize,
}

/// A manifest diagnostic labeled with the caller's source path.
/// Syntax diagnostics may refer to disabled declarations or trivia before AST construction.
/// Formatting clips each of the four text fields to 256 original bytes before escaping.
#[derive(Clone, PartialEq, Eq)]
pub struct ManifestError {
    pub source_path: PathBuf,
    pub field: String,
    pub expected: &'static str,
    pub detail: String,
    pub span: Option<ManifestSpan>,
    admission_reason: Option<ManifestPathAdmissionReason>,
}

impl ManifestError {
    /// The typed refusal of a decoded path or program, when admission failed.
    pub fn admission_reason(&self) -> Option<ManifestPathAdmissionReason> {
        self.admission_reason
    }
}

impl fmt::Debug for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManifestError")
            .field("source_path", &Excerpt::path(&self.source_path))
            .field("field", &Excerpt(self.field.as_bytes()))
            .field("expected", &Excerpt(self.expected.as_bytes()))
            .field("detail", &Excerpt(self.detail.as_bytes()))
            .field("span", &self.span)
            .field("admission_reason", &self.admission_reason)
            .finish()
    }
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", Excerpt::path(&self.source_path))?;
        if let Some(span) = self.span {
            write!(f, " at byte {}", span.byte_offset)?;
        }
        write!(
            f,
            ": {}: {} (expected {})",
            Excerpt(self.field.as_bytes()),
            Excerpt(self.detail.as_bytes()),
            Excerpt(self.expected.as_bytes())
        )
    }
}

impl std::error::Error for ManifestError {}

/// An error parsing or validating the supplied manifest text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestTextError {
    /// Invalid syntax or a parsing limit. Coordinates are one-based and columns count
    /// Unicode scalar values. The diagnostic includes an original-source byte range.
    Syntax {
        diagnostic: ManifestError,
        line: usize,
        column: usize,
    },
    /// An invalid live declaration or a missing required declaration.
    Validation(ManifestError),
}

impl fmt::Display for ManifestTextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax {
                diagnostic,
                line,
                column,
            } => {
                write!(f, "{diagnostic} (line {line}, column {column})")
            },
            Self::Validation(diagnostic) => diagnostic.fmt(f),
        }
    }
}

impl std::error::Error for ManifestTextError {}

impl ManifestTextError {
    /// Borrow the diagnostic included in Display. It is omitted from the source
    /// chain so formatting with context reports it once.
    pub fn diagnostic(&self) -> &ManifestError {
        match self {
            Self::Syntax { diagnostic, .. } | Self::Validation(diagnostic) => diagnostic,
        }
    }
}

struct Excerpt<'a>(&'a [u8]);

impl<'a> Excerpt<'a> {
    fn path(path: &'a Path) -> Self {
        Self(path.as_os_str().as_encoded_bytes())
    }

    fn render(&self, f: &mut fmt::Formatter<'_>, quote: bool) -> fmt::Result {
        use std::fmt::Write as _;
        const MAX_BYTES: usize = 256;
        let truncated = self.0.len() > MAX_BYTES;
        let prefix = &self.0[..self.0.len().min(MAX_BYTES)];
        if !truncated && let Ok(text) = std::str::from_utf8(prefix) {
            let chars = printable_chars(text);
            if !quote && chars.clone().all(|(_, printable)| printable) {
                return f.write_str(text);
            }
            f.write_char('"')?;
            for (ch, printable) in chars {
                if printable && !matches!(ch, '\'' | '"' | '\\') {
                    f.write_char(ch)?;
                } else {
                    write_escaped_bytes(f, ch.encode_utf8(&mut [0; 4]).as_bytes())?;
                }
            }
            return f.write_char('"');
        }
        f.write_char('"')?;
        write_escaped_bytes(f, prefix)?;
        f.write_char('"')?;
        if truncated {
            f.write_str(" [truncated]")?;
        }
        Ok(())
    }
}

fn printable_chars(text: &str) -> impl Iterator<Item = (char, bool)> + Clone + '_ {
    let mut chars = text.chars().peekable();
    let mut previous = None;
    let mut after_printable = false;
    std::iter::from_fn(move || {
        let ch = chars.next()?;
        // VS16 is visible as part of an emoji keycap only in this exact position.
        let keycap_selector = ch == '\u{fe0f}'
            && matches!(previous, Some('0'..='9' | '#' | '*'))
            && chars.peek() == Some(&'\u{20e3}');
        // Rust's debug escaping treats a combining mark in isolation. Allow visible
        // marks after a printable character while still escaping invisible controls.
        let printable = matches!(ch, '\'' | '"' | '\\')
            || ch.escape_debug().len() == 1
            || keycap_selector
            || (after_printable
                && GeneralCategoryGroup::Mark
                    .contains(CodePointMapData::<GeneralCategory>::new().get(ch))
                && !CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(ch));
        previous = Some(ch);
        after_printable = printable;
        Some((ch, printable))
    })
}

fn write_escaped_bytes(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    use std::fmt::Write as _;
    for byte in bytes.iter().copied().flat_map(std::ascii::escape_default) {
        f.write_char(char::from(byte))?;
    }
    Ok(())
}

impl fmt::Display for Excerpt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.render(f, false)
    }
}

impl fmt::Debug for Excerpt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.render(f, true)
    }
}

/// Why a decoded path or program declaration was refused before native discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestPathAdmissionReason {
    TooLong { actual_bytes: usize, limit: usize },
    EmbeddedNul,
    MalformedSpelling,
    ProgramVariantMismatch,
}

impl fmt::Display for ManifestPathAdmissionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong {
                actual_bytes,
                limit,
            } => {
                write!(f, "declaration is {actual_bytes} bytes (limit {limit})")
            },
            Self::EmbeddedNul => f.write_str("declaration contains NUL"),
            Self::MalformedSpelling => f.write_str("malformed path or program spelling"),
            Self::ProgramVariantMismatch => {
                f.write_str("spelling does not match the program variant")
            },
        }
    }
}

const RUNNER: &str = r#"runner "<nonempty name>" ("exec" or a configured runner name)"#;
const EXEC: &str = r#"command "<program>" "<arg>"... for runner "exec""#;
const CONFIGURED: &str = r#"entrypoint "<relative file path>" for a configured runner"#;
const PANE: &str = r#"bare pane or pane unless="<key>" value="<value>""#;
const WORKERS: &str = "workers followed by up to 16 unique string names of 1–128 UTF-8 bytes";
const PERMISSIONS: &str = "permissions followed by canonical PermissionType string names";
const BUILD: &str = r#"build "<program>" "<arg>"..."#;
const FIELDS: &str = "one of runner, command, entrypoint, pane, workers, permissions, \
                     agent-provider, build, name or version";
const RELATIVE_FILE: &str =
    "path must be nonempty and relative, with no NUL, trailing slash or final dot or dot-dot component";

fn expected_form(field: &str) -> &'static str {
    match field {
        "runner" => RUNNER,
        "command" => EXEC,
        "entrypoint" => CONFIGURED,
        "pane" => PANE,
        "workers" => WORKERS,
        "permissions" => PERMISSIONS,
        "agent-provider" => r#"agent-provider "<relative file path>""#,
        "build" => BUILD,
        "name" => r#"name "<string>""#,
        "version" => r#"version "<string>""#,
        _ => FIELDS,
    }
}

/// Parse a flat `plugin.kdl` manifest from UTF-8 text and validate its live declarations.
///
/// The input may contain up to 65,536 bytes, 16 simultaneously pending slashdash
/// targets and 16 simultaneously open block comments. Child blocks and type annotations
/// are forbidden, including in disabled syntax. These syntax errors point to the
/// opening delimiter before runner pairing. The caller supplies the source path
/// for diagnostics. The returned manifest owns its declarations and applies the independent
/// [decoded declaration limit](MAX_MANIFEST_DECLARATION_BYTES).
pub fn parse_manifest(
    source_path: &Path,
    source: &str,
) -> Result<PluginManifest, ManifestTextError> {
    parse_with_lines(source_path, source).map(|(manifest, _)| manifest)
}

#[derive(Default)]
pub struct DeclarationLines {
    pub runner: usize,
    pub workers: Vec<usize>,
}

/// Positions in the original source, excluding disabled declarations.
pub fn parse_with_lines(
    source_path: &Path,
    source: &str,
) -> Result<(PluginManifest, DeclarationLines), ManifestTextError> {
    let document = text::parse_document(source_path, source)?;
    let manifest =
        validate_manifest(source_path, &document).map_err(ManifestTextError::Validation)?;
    let line = |offset| text::source_location(&source[..offset]).0;
    let mut lines = DeclarationLines::default();
    for node in document.nodes() {
        match node.name().value() {
            "runner" => lines.runner = line(node.name().span().offset()),
            "workers" => {
                lines.workers = node
                    .entries()
                    .iter()
                    .map(|entry| line(entry.span().offset()))
                    .collect()
            },
            _ => {},
        }
    }
    Ok((manifest, lines))
}

/// Validate the live top-level declarations of a parsed or constructed KDL document.
///
/// The caller retains ownership and disposal of the AST on success and failure. The manifest and
/// diagnostic can both outlive the document. Child blocks are rejected without traversing them.
/// Launch annotations and child blocks use the declaration span when available
/// and the first runner's launch form if that runner is valid.
/// Paths and argv are retained as declarations for later filesystem validation and launch.
/// Each selected path or program is checked against [MAX_MANIFEST_DECLARATION_BYTES] before
/// inspecting or copying its decoded spelling.
pub fn validate_manifest(
    source_path: &Path,
    document: &KdlDocument,
) -> Result<PluginManifest, ManifestError> {
    let mut seen = HashSet::new();
    let mut runner = None;
    let mut command = None;
    let mut entrypoint = None;
    let mut pane = PaneDeclaration::default();
    let mut workers = Vec::new();
    let mut permissions = Vec::new();
    let mut agent_provider = None;
    let mut build = None;
    let mut name = None;
    let mut version = None;

    for node in document.nodes() {
        let field = node.name().value();
        let duplicate = !seen.insert(field);
        let declaration = || Declaration {
            source_path,
            node,
            expected: expected_form(field),
        };
        let checked = || declaration().check(duplicate);
        // Only a shape failure needs a possible forward lookup. Never replace
        // the earlier error with a later runner error or skip an invalid runner.
        let checked_launch = || {
            checked().map_err(|mut error| {
                if !duplicate
                    && let Some(name) = runner.or_else(|| first_runner(source_path, document))
                {
                    error.expected = if name == "exec" { EXEC } else { CONFIGURED };
                }
                error
            })
        };
        match field {
            "runner" => runner = Some(checked()?.runner()?),
            "command" => command = Some(checked_launch()?),
            "entrypoint" => entrypoint = Some(checked_launch()?),
            "pane" => pane = checked()?.pane()?,
            "workers" => workers = checked()?.workers()?,
            "permissions" => permissions = checked()?.permissions()?,
            "agent-provider" => agent_provider = Some(checked()?.relative_path()?),
            "build" => build = Some(checked()?.command()?),
            "name" => name = Some(checked()?.one_string()?.to_owned()),
            "version" => version = Some(checked()?.one_string()?.to_owned()),
            _ => return Err(declaration().error(None, "unknown manifest field")),
        }
    }

    // Pair the declarations before decoding the launch payload. The runner determines
    // which launch form to report for a missing or incompatible field.
    let runner = runner.ok_or_else(|| missing(source_path, "runner", RUNNER))?;
    let launch = if runner == "exec" {
        if let Some(entrypoint) = entrypoint {
            return Err(entrypoint.incompatible(EXEC, runner));
        }
        let command = command.ok_or_else(|| missing(source_path, "command", EXEC))?;
        ManifestLaunch::Exec(command.command()?)
    } else {
        if let Some(command) = command {
            return Err(command.incompatible(CONFIGURED, runner));
        }
        let entrypoint =
            entrypoint.ok_or_else(|| missing(source_path, "entrypoint", CONFIGURED))?;
        ManifestLaunch::Configured {
            runner: runner.to_owned(),
            entrypoint: entrypoint.relative_path()?,
        }
    };

    Ok(PluginManifest {
        launch,
        pane,
        workers,
        permissions,
        agent_provider,
        build,
        name,
        version,
    })
}

fn first_runner<'a>(source_path: &'a Path, document: &'a KdlDocument) -> Option<&'a str> {
    let declaration = Declaration {
        source_path,
        node: document.get("runner")?,
        expected: RUNNER,
    };
    declaration.check(false).ok()?.runner().ok()
}

fn missing(source_path: &Path, field: &str, expected: &'static str) -> ManifestError {
    ManifestError {
        source_path: source_path.to_owned(),
        field: field.to_owned(),
        expected,
        detail: "missing required declaration".to_owned(),
        span: None,
        admission_reason: None,
    }
}

struct Declaration<'a> {
    source_path: &'a Path,
    node: &'a KdlNode,
    expected: &'static str,
}

impl<'a> Declaration<'a> {
    fn error(&self, entry: Option<&KdlEntry>, detail: impl Into<String>) -> ManifestError {
        let span = entry
            .map(KdlEntry::span)
            .into_iter()
            .chain([self.node.span(), self.node.name().span()])
            .find(|span| !span.is_empty())
            .map(|span| ManifestSpan {
                byte_offset: span.offset(),
                byte_len: span.len(),
            });
        ManifestError {
            source_path: self.source_path.to_owned(),
            field: self.node.name().value().to_owned(),
            expected: self.expected,
            detail: detail.into(),
            span,
            admission_reason: None,
        }
    }

    fn admission_error(
        &self,
        entry: &KdlEntry,
        reason: ManifestPathAdmissionReason,
        spelling_detail: &'static str,
    ) -> ManifestError {
        let detail = match reason {
            ManifestPathAdmissionReason::EmbeddedNul
            | ManifestPathAdmissionReason::MalformedSpelling => spelling_detail.to_owned(),
            _ => reason.to_string(),
        };
        let mut diagnostic = self.error(Some(entry), detail);
        diagnostic.admission_reason = Some(reason);
        diagnostic
    }

    fn incompatible(mut self, expected: &'static str, runner: &str) -> ManifestError {
        self.expected = expected;
        self.error(None, format!("incompatible with runner {runner:?}"))
    }

    fn check(self, duplicate: bool) -> Result<Self, ManifestError> {
        if duplicate {
            return Err(self.error(None, "duplicate declaration"));
        }
        if self.node.children().is_some() {
            return Err(self.error(None, "child blocks are forbidden"));
        }
        if self.node.ty().is_some() {
            return Err(self.error(None, "node type annotations are forbidden"));
        }
        Ok(self)
    }

    fn single_entry(&self) -> Result<&'a KdlEntry, ManifestError> {
        let entries = self.node.entries();
        match entries {
            [entry] => Ok(entry),
            _ => Err(self.error(entries.get(1), "expected exactly one positional string")),
        }
    }

    fn string(&self, entry: &'a KdlEntry) -> Result<&'a str, ManifestError> {
        if entry.ty().is_some() {
            return Err(self.error(Some(entry), "value type annotations are forbidden"));
        }
        entry
            .value()
            .as_string()
            .ok_or_else(|| self.error(Some(entry), "expected a string"))
    }

    fn argument(&self, entry: &'a KdlEntry) -> Result<&'a str, ManifestError> {
        if let Some(name) = entry.name() {
            return Err(self.error(
                Some(entry),
                format!("unexpected property {:?}", name.value()),
            ));
        }
        self.string(entry)
    }

    fn one_string(&self) -> Result<&'a str, ManifestError> {
        self.argument(self.single_entry()?)
    }

    fn runner(&self) -> Result<&'a str, ManifestError> {
        let entry = self.single_entry()?;
        let runner = self.argument(entry)?;
        match runner {
            "" => Err(self.error(Some(entry), "runner name is empty")),
            "steel" => Err(self.error(
                Some(entry),
                "Steel is retired. Select a v1 runner in plugin.kdl",
            )),
            _ => Ok(runner),
        }
    }

    fn relative_path(&self) -> Result<String, ManifestError> {
        let entry = self.single_entry()?;
        let path = self.argument(entry)?;
        admit_file(path).map_err(|reason| self.admission_error(entry, reason, RELATIVE_FILE))?;
        Ok(path.to_owned())
    }

    fn command(&self) -> Result<ManifestCommand, ManifestError> {
        let Some((program_entry, arg_entries)) = self.node.entries().split_first() else {
            return Err(self.error(None, "missing program"));
        };
        let program = self.argument(program_entry)?;
        let kind = admit_program(program, None).map_err(|reason| {
            let detail = match reason {
                ManifestPathAdmissionReason::MalformedSpelling
                    if !matches!(program, "" | "." | "..") =>
                {
                    RELATIVE_FILE
                },
                _ => "program must be nonempty, contain no NUL and differ from dot and dot-dot",
            };
            self.admission_error(program_entry, reason, detail)
        })?;
        let program = match kind {
            ProgramKind::RelativePath => ManifestProgram::RelativePath(program.to_owned()),
            ProgramKind::Lookup => ManifestProgram::Lookup(program.to_owned()),
        };
        let args = arg_entries
            .iter()
            .map(|entry| {
                let arg = self.argument(entry)?;
                if arg.contains('\0') {
                    return Err(self.error(Some(entry), "arguments cannot contain NUL"));
                }
                Ok(arg.to_owned())
            })
            .collect::<Result<_, _>>()?;
        Ok(ManifestCommand { program, args })
    }

    fn pane(&self) -> Result<PaneDeclaration, ManifestError> {
        if self.node.entries().is_empty() {
            return Ok(PaneDeclaration::Always);
        }
        let mut key = None;
        let mut value = None;
        for entry in self.node.entries() {
            let Some(name) = entry.name() else {
                return Err(self.error(Some(entry), "unexpected positional argument"));
            };
            let property = name.value();
            let slot = match property {
                "unless" => &mut key,
                "value" => &mut value,
                _ => {
                    return Err(self.error(Some(entry), format!("unknown property {property:?}")));
                },
            };
            if slot.is_some() {
                return Err(self.error(Some(entry), format!("duplicate property {property:?}")));
            }
            *slot = Some(self.string(entry)?);
        }
        match (key, value) {
            (Some(key), Some(value)) => Ok(PaneDeclaration::Unless {
                key: key.to_owned(),
                value: value.to_owned(),
            }),
            _ => Err(self.error(None, "both unless and value are required")),
        }
    }

    fn workers(&self) -> Result<Vec<String>, ManifestError> {
        let mut names = Vec::new();
        for entry in self.node.entries() {
            let name = self.argument(entry)?;
            if !(1..=128).contains(&name.len()) {
                return Err(self.error(Some(entry), "worker name must be 1–128 UTF-8 bytes"));
            }
            if names.contains(&name) {
                return Err(self.error(Some(entry), format!("duplicate worker name {name:?}")));
            }
            if names.len() == 16 {
                return Err(self.error(Some(entry), "more than 16 worker names"));
            }
            names.push(name);
        }
        Ok(names.into_iter().map(str::to_owned).collect())
    }

    fn permissions(&self) -> Result<Vec<PermissionType>, ManifestError> {
        self.node
            .entries()
            .iter()
            .map(|entry| {
                let name = self.argument(entry)?;
                name.parse::<PermissionType>()
                    .ok()
                    .filter(|permission| permission.to_string() == name)
                    .ok_or_else(|| self.error(Some(entry), format!("unknown permission {name:?}")))
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProgramKind {
    Lookup,
    RelativePath,
}

fn check_spelling(spelling: &str) -> Result<(), ManifestPathAdmissionReason> {
    use ManifestPathAdmissionReason::*;
    let actual_bytes = spelling.len();
    if actual_bytes > MAX_MANIFEST_DECLARATION_BYTES {
        return Err(TooLong {
            actual_bytes,
            limit: MAX_MANIFEST_DECLARATION_BYTES,
        });
    }
    if spelling.contains('\0') {
        return Err(EmbeddedNul);
    }
    if matches!(spelling, "" | "." | "..") || spelling.starts_with('/') {
        return Err(MalformedSpelling);
    }
    Ok(())
}

fn check_file_terminal(spelling: &str) -> Result<(), ManifestPathAdmissionReason> {
    // Inspect the decoded spelling directly. Path components can discard a terminal dot.
    if matches!(spelling.rsplit('/').next(), Some("" | "." | "..")) {
        return Err(ManifestPathAdmissionReason::MalformedSpelling);
    }
    Ok(())
}

fn admit_file(spelling: &str) -> Result<(), ManifestPathAdmissionReason> {
    check_spelling(spelling)?;
    check_file_terminal(spelling)
}

fn admit_program(
    spelling: &str,
    expected: Option<ProgramKind>,
) -> Result<ProgramKind, ManifestPathAdmissionReason> {
    check_spelling(spelling)?;
    let kind = if spelling.contains('/') {
        check_file_terminal(spelling)?;
        ProgramKind::RelativePath
    } else {
        ProgramKind::Lookup
    };
    if expected.is_some_and(|expected| expected != kind) {
        return Err(ManifestPathAdmissionReason::ProgramVariantMismatch);
    }
    Ok(kind)
}

#[cfg(test)]
#[path = "unit/plugin_manifest_leaf.rs"]
mod leaf_tests;

#[cfg(test)]
#[path = "unit/plugin_manifest.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/plugin_manifest_text.rs"]
mod text_tests;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "unit/plugin_manifest_paths.rs"]
mod path_tests;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "unit/plugin_manifest_file.rs"]
mod file_tests;
