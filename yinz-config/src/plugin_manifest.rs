//! Typed declarations for non-Steel plugins, validated independently of any runner.

use kdl::{KdlDocument, KdlEntry, KdlNode};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use yinz_types::data::PermissionType;

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "manifest document framing in #496 will consume the leaves"
    )
)]
mod leaf;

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

/// A byte range from the caller's AST. Its accuracy depends on the input document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestSpan {
    pub byte_offset: usize,
    pub byte_len: usize,
}

/// An invalid live declaration, labeled with the source path supplied by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    pub source_path: PathBuf,
    pub field: String,
    pub expected: &'static str,
    pub detail: String,
    pub span: Option<ManifestSpan>,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.source_path.display())?;
        if let Some(span) = self.span {
            write!(f, " at byte {}", span.byte_offset)?;
        }
        write!(
            f,
            ": {}: {} (expected {})",
            self.field, self.detail, self.expected
        )
    }
}

impl std::error::Error for ManifestError {}

const RUNNER: &str = r#"runner "<nonempty name>" ("exec" or a configured runner name)"#;
const EXEC: &str = r#"command "<program>" "<arg>"... for runner "exec""#;
const CONFIGURED: &str = r#"entrypoint "<relative file path>" for a configured runner"#;
const PANE: &str = r#"bare pane or pane unless="<key>" value="<value>""#;
const WORKERS: &str = "workers followed by up to 16 unique string names of 1–128 UTF-8 bytes";
const PERMISSIONS: &str = "permissions followed by canonical PermissionType string names";
const BUILD: &str = r#"build "<program>" "<arg>"..."#;
const RELATIVE_FILE: &str =
    "path must be nonempty and relative, with no NUL, trailing slash or final dot or dot-dot component";

/// Validate the live top-level declarations of a parsed or constructed KDL document.
///
/// The caller retains ownership and disposal of the AST on success and failure. The manifest and
/// diagnostic can both outlive the document. Child blocks are rejected without traversing them.
/// Paths and argv are retained as declarations for later filesystem validation and launch.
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
        let declaration = |expected| Declaration {
            source_path,
            node,
            expected,
        };
        let checked = |expected| declaration(expected).check(duplicate);
        match field {
            "runner" => runner = Some(checked(RUNNER)?.runner()?),
            "command" => command = Some(checked(EXEC)?),
            "entrypoint" => entrypoint = Some(checked(CONFIGURED)?),
            "pane" => pane = checked(PANE)?.pane()?,
            "workers" => workers = checked(WORKERS)?.workers()?,
            "permissions" => permissions = checked(PERMISSIONS)?.permissions()?,
            "agent-provider" => {
                agent_provider =
                    Some(checked(r#"agent-provider "<relative file path>""#)?.relative_path()?);
            },
            "build" => build = Some(checked(BUILD)?.command()?),
            "name" => name = Some(checked(r#"name "<string>""#)?.one_string()?.to_owned()),
            "version" => version = Some(checked(r#"version "<string>""#)?.one_string()?.to_owned()),
            _ => {
                return Err(declaration(
                    "one of runner, command, entrypoint, pane, workers, permissions, \
                     agent-provider, build, name or version",
                )
                .error(None, "unknown manifest field"));
            },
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

fn missing(source_path: &Path, field: &str, expected: &'static str) -> ManifestError {
    ManifestError {
        source_path: source_path.to_owned(),
        field: field.to_owned(),
        expected,
        detail: "missing required declaration".to_owned(),
        span: None,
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
        }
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
            "steel" => Err(self.error(Some(entry), "use a Scheme entry file for Steel plugins")),
            _ => Ok(runner),
        }
    }

    fn relative_path(&self) -> Result<String, ManifestError> {
        let entry = self.single_entry()?;
        let path = self.argument(entry)?;
        if !is_relative_file(path) {
            return Err(self.error(Some(entry), RELATIVE_FILE));
        }
        Ok(path.to_owned())
    }

    fn command(&self) -> Result<ManifestCommand, ManifestError> {
        let Some((program_entry, arg_entries)) = self.node.entries().split_first() else {
            return Err(self.error(None, "missing program"));
        };
        let program = self.argument(program_entry)?;
        if matches!(program, "" | "." | "..") || program.contains('\0') {
            return Err(self.error(
                Some(program_entry),
                "program must be nonempty, contain no NUL and differ from dot and dot-dot",
            ));
        }
        let program = if program.contains('/') {
            if !is_relative_file(program) {
                return Err(self.error(Some(program_entry), RELATIVE_FILE));
            }
            ManifestProgram::RelativePath(program.to_owned())
        } else {
            ManifestProgram::Lookup(program.to_owned())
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

fn is_relative_file(path: &str) -> bool {
    // Inspect the decoded spelling directly. Path components can discard a terminal dot.
    !path.starts_with('/')
        && !path.contains('\0')
        && !matches!(path.rsplit('/').next(), None | Some("" | "." | ".."))
}

#[cfg(test)]
#[path = "unit/plugin_manifest_leaf.rs"]
mod leaf_tests;

#[cfg(test)]
#[path = "unit/plugin_manifest.rs"]
mod tests;
