//! The file finder: an fzf overlay whose selection opens in an editor, a command or a plugin.
//!
//! This module converts arguments and builds the shell scripts. [`FileFinder`] drives the panes.

mod driver;
pub use driver::FileFinder;

use serde_json::{Map, Number, Value};
use std::collections::BTreeMap;
use yinz_errors::prelude::*;
use yinz_plugin_sdk::types::{
    command::CommandToRun,
    data::FileToOpen,
    geometry::FloatingPaneCoordinates,
    internal_ids::PluginId,
    pick::{PickKind, PickOptions},
};

/// Join raw host paths without normalizing slash or dot components.
pub fn join(parent: &str, child: &str) -> String {
    if child.starts_with('/') {
        child.to_owned()
    } else if parent.ends_with('/') {
        format!("{parent}{child}")
    } else {
        format!("{parent}/{child}")
    }
}

pub fn leaf(path: &str) -> Option<&str> {
    path.rsplit('/').find(|part| !part.is_empty())
}

pub fn parent(path: &str) -> String {
    let (prefix, _) = path
        .trim_end_matches('/')
        .rsplit_once('/')
        .unwrap_or_default();
    let components = prefix
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    if path.starts_with('/') || path.is_empty() {
        format!("/{components}")
    } else {
        components
    }
}

/// Translate a raw host path into the plugin's root mount.
pub fn host_path(path: &str) -> String {
    if path.starts_with('/') {
        format!("/host{path}")
    } else {
        join("/host", path)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Listing {
    kind: PickKind,
    roots: Option<Vec<String>>,
    extensions: Option<Vec<String>>,
    hidden: bool,
    recursive: bool,
}

impl Listing {
    pub fn new(options: PickOptions, recursive: bool) -> Result<Self> {
        options
            .validate_for_request_reply_read()
            .map_err(|message| anyhow!("{message}"))?;
        Ok(Self {
            kind: options.kind,
            roots: options.roots,
            extensions: options.extensions,
            hidden: options.hidden.unwrap_or(false),
            recursive,
        })
    }

    pub fn kind(&self) -> PickKind {
        self.kind
    }
}

/// Read the standalone listing_json setting. Blank settings use the legacy script.
pub fn parse_listing(raw: &str) -> Result<Option<Listing>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    parse_structured_listing(raw)
        .map(Some)
        .context("listing_json")
}

/// Whether a finder could use this text as `listing_json`, and if not, why.
pub(crate) fn check_listing(raw: &str) -> Result<()> {
    parse_structured_listing(raw).map(drop)
}

/// The same for `openers_json`.
pub(crate) fn check_openers(raw: &str) -> Result<()> {
    parse_openers(raw).map(drop)
}

fn parse_structured_listing(raw: &str) -> Result<Listing> {
    let mut options: Map<String, Value> =
        serde_json::from_str(raw).context("expected an object")?;
    match options.remove("timeoutMs") {
        None | Some(Value::Null | Value::Bool(false)) => {},
        Some(Value::Number(number)) if nonnegative_integer(&number) => {},
        _ => return Err(anyhow!("timeoutMs must be unsigned")),
    }
    let recursive = match options.remove("recursive") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(value)) => value,
        _ => return Err(anyhow!("recursive must be boolean")),
    };
    for key in ["roots", "extensions"] {
        if options.get(key) == Some(&Value::Bool(false)) {
            options.remove(key);
        }
    }
    let options: PickOptions =
        serde_json::from_value(Value::Object(options)).context("invalid listing options")?;
    Listing::new(options, recursive)
}

fn nonnegative_integer(number: &Number) -> bool {
    number.as_u64().is_some()
        || number
            .as_f64()
            .is_some_and(|value| value.is_finite() && value >= 0.0 && value.fract() == 0.0)
}

fn setting<'a>(config: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    config.get(key).map_or("", String::as_str)
}

pub const DEFAULT_TOP: &str = "15%";
pub const DEFAULT_WIDTH: &str = "120";
pub const DEFAULT_HEIGHT: &str = "70%";

/// The overlay's placement. Blank settings use their default, and invalid ones the host's.
fn geometry(config: &BTreeMap<String, String>) -> Option<FloatingPaneCoordinates> {
    let dimension = |key, default: &str| {
        let value = setting(config, key).trim();
        Some(if value.is_empty() { default } else { value }.to_owned())
    };
    FloatingPaneCoordinates::new(
        dimension("x", ""),
        dimension("y", DEFAULT_TOP),
        dimension("width", DEFAULT_WIDTH),
        dimension("height", DEFAULT_HEIGHT),
        None,
        None,
    )
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Build the shell command using raw script paths and a mounted command cwd.
pub fn finder_command(
    config: &BTreeMap<String, String>,
    listing: Option<&Listing>,
    cwd: &str,
    output: &str,
) -> CommandToRun {
    let fzf_args = setting(config, "fzf_args");
    let script = match listing {
        Some(listing) => structured_script(listing, fzf_args, cwd, output),
        None => legacy_script(
            setting(config, "file_command").trim(),
            fzf_args.trim(),
            output,
        ),
    };
    CommandToRun {
        cwd: Some(host_path(cwd).into()),
        ..CommandToRun::new_with_args("/bin/sh", vec!["-c".to_owned(), script])
    }
}

fn legacy_script(custom: &str, fzf_args: &str, output: &str) -> String {
    let listing = if custom.is_empty() {
        r"  list() { git ls-files --cached --others --exclude-standard -z | tr '\000' '\n'; }
else
  root=$PWD
  list() { find . -type f -not -path '*/.git/*' | sed 's|^\./||'; }
fi
"
        .to_owned()
    } else {
        format!("else\n  root=$PWD\nfi\nlist() {{ {custom}; }}\n")
    };
    let arg_separator = if fzf_args.is_empty() { "" } else { " " };
    let output = quote(output);
    format!(
        r#"set -u
if root=$(git rev-parse --show-toplevel 2>/dev/null) && [ -n "$root" ]; then
  cd "$root" || exit 1
{listing}sel=$(list | fzf --prompt 'file> '{arg_separator}{fzf_args}) || exit 0
[ -n "$sel" ] || exit 0
case "$sel" in
  /*) printf '%s\n' "$sel" ;;
  *)  printf '%s/%s\n' "$root" "$sel" ;;
esac > {output}
"#
    )
}

fn structured_script(listing: &Listing, fzf_args: &str, cwd: &str, output: &str) -> String {
    let kind = match listing.kind {
        PickKind::Directory => "d",
        PickKind::File => "f",
    };
    let hidden = if listing.hidden {
        ""
    } else {
        r#"\( ! -path "$root_pattern" -name '.*' \) -prune -o "#
    };
    let suffixes = listing.extensions.as_deref().unwrap_or_default();
    let suffixes = if suffixes.is_empty() {
        String::new()
    } else {
        let patterns = suffixes
            .iter()
            .map(|suffix| format!("-iname {}", quote(&format!("*.{suffix}"))))
            .collect::<Vec<_>>()
            .join(" -o ");
        format!(r"\( {patterns} \) ")
    };
    let select =
        format!(r#"-type {kind} ! -samefile "$out" ! -samefile "$candidates" {suffixes}-print0"#);
    let expression = if listing.recursive {
        select
    } else {
        format!(r#"\( -path "$root_pattern" -o -prune \) -a \( {select} \)"#)
    };
    let roots: Vec<_> = match &listing.roots {
        Some(roots) => roots.iter().map(String::as_str).collect(),
        None => vec![cwd],
    };
    // A failed find can keep earlier candidates in the shared file, while a failed cd stops the group.
    let listings = roots
        .into_iter()
        .map(|root| {
            let root = quote(&join(cwd, root));
            format!(
                r#"(cd -P {root} && root=$PWD && root_pattern=$(printf '%s/' "$root" | sed 's/[][\\*?]/\\&/g') && root_pattern=${{root_pattern%/}} && {{ find "$root" {hidden}{expression} || [ -s "$candidates" ]; }})"#
            )
        })
        .collect::<Vec<_>>()
        .join(" &&\n");
    let candidates = quote(&format!("{output}.candidates"));
    let output = quote(output);
    format!(
        r#"set -u
out={output}
candidates={candidates}
trap 'rm -f "$candidates"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
: > "$out" || exit 10
command -v fzf >/dev/null 2>&1 || exit 11
{{ {listings}; }} > "$candidates" || exit 10
fzf {fzf_args} --no-multi --read0 --print0 --no-print-query --no-expect < "$candidates" > "$out"
status=$?
case "$status" in
  0) exit 0 ;;
  1|130) : > "$out"; exit 0 ;;
  *) : > "$out"; exit 12 ;;
esac
"#
    )
}

/// Decode an already-read selection. The caller owns read errors and file cleanup.
pub fn decode_selection(contents: &str, structured: bool) -> Result<Option<&str>> {
    if contents.is_empty() {
        return Ok(None);
    }
    if structured {
        let selection = contents
            .strip_suffix('\0')
            .context("finder output is not NUL-terminated")?;
        if !selection.starts_with('/') || selection.contains('\0') {
            return Err(anyhow!("finder must return exactly one absolute path"));
        }
        Ok(Some(selection))
    } else {
        let first = contents
            .split_once('\n')
            .map_or(contents, |(first, _)| first);
        Ok((!first.is_empty()).then_some(first))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Opener {
    Editor(FileToOpen),
    Command(CommandToRun),
    Reader(Reader),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReaderDestination {
    Id(PluginId),
    Url(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Auto,
    Message,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reader {
    pub destination: ReaderDestination,
    pub config: BTreeMap<String, String>,
    pub message: String,
    pub args: BTreeMap<String, String>,
    pub delivery: Delivery,
    pub payload: String,
    pub caller_cwd: String,
}

enum ConfiguredOpener {
    Editor,
    Command(Vec<String>),
    Reader {
        destination: ConfiguredDestination,
        config: BTreeMap<String, String>,
        message: String,
        args: BTreeMap<String, String>,
        delivery: Delivery,
    },
}

enum ConfiguredDestination {
    Id(Number),
    Url(String),
}

/// Resolve and validate opener arguments for a raw host selection.
pub fn opener(config: &BTreeMap<String, String>, kind: PickKind, file: &str) -> Result<Opener> {
    let mut structured =
        parse_openers(setting(config, "openers_json").trim()).context("openers_json")?;
    let parent = parent(file);
    let cwd = host_path(&parent);
    let editor = || Opener::Editor(FileToOpen::new(host_path(file)).with_cwd(cwd.clone().into()));
    let mut selected = None;
    for key in extension(kind, file)
        .into_iter()
        .chain([String::from("default")])
    {
        if let Some(opener) = structured.remove(&key) {
            selected = Some(opener);
            break;
        }
        if let Some(legacy) = config.get(&format!("open_{key}")) {
            let argv: Vec<String> = legacy.split_whitespace().map(str::to_owned).collect();
            return if argv.is_empty() {
                Ok(editor())
            } else {
                validate_argv(&argv).with_context(|| format!("open_{key}"))?;
                Ok(Opener::Command(custom_command(&argv, file, &cwd, false)))
            };
        }
    }
    Ok(match selected {
        Some(ConfiguredOpener::Command(argv)) => {
            Opener::Command(custom_command(&argv, file, &cwd, true))
        },
        Some(ConfiguredOpener::Reader {
            destination,
            config,
            message,
            args,
            delivery,
        }) => {
            let destination = match destination {
                ConfiguredDestination::Id(id) => ReaderDestination::Id(
                    serde_json::from_value(Value::Number(id))
                        .context("invalid selected plugin_id")?,
                ),
                ConfiguredDestination::Url(url) => ReaderDestination::Url(url),
            };
            Opener::Reader(Reader {
                destination,
                config,
                message,
                args,
                delivery,
                payload: file.to_owned(),
                caller_cwd: parent,
            })
        },
        Some(ConfiguredOpener::Editor) | None => editor(),
    })
}

fn extension(kind: PickKind, file: &str) -> Option<String> {
    if kind == PickKind::Directory {
        return None;
    }
    let (stem, suffix) = leaf(file)?.rsplit_once('.')?;
    (!stem.is_empty()).then(|| suffix.to_lowercase())
}

fn nonblank(value: &str, label: &str) -> Result<()> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(anyhow!("{label} must be nonblank and contain no NUL"));
    }
    Ok(())
}

fn validate_argv(argv: &[String]) -> Result<()> {
    nonblank(
        argv.first().context("argv must contain an executable")?,
        "executable",
    )?;
    if argv.iter().any(|value| value.contains('\0')) {
        return Err(anyhow!("argv must not contain NUL"));
    }
    Ok(())
}

fn custom_command(argv: &[String], file: &str, cwd: &str, structured: bool) -> CommandToRun {
    let path = if structured {
        argv[0].clone()
    } else {
        argv[0].replace("{}", file)
    };
    let mut args: Vec<_> = argv[1..]
        .iter()
        .map(|arg| arg.replace("{}", file))
        .collect();
    let applicable = if structured { &argv[1..] } else { argv };
    if !applicable.iter().any(|arg| arg.contains("{}")) {
        args.push(file.to_owned());
    }
    CommandToRun {
        path: path.into(),
        args,
        cwd: Some(cwd.into()),
        ..Default::default()
    }
}

fn parse_openers(raw: &str) -> Result<BTreeMap<String, ConfiguredOpener>> {
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    let map: Map<String, Value> = serde_json::from_str(raw).context("expected an object")?;
    map.into_iter()
        .map(|(key, value)| {
            if key.is_empty()
                || key.starts_with('.')
                || key.contains('\0')
                || key.to_lowercase() != key
            {
                return Err(anyhow!(
                    "expected a lowercase, nonempty extension without a leading dot"
                ));
            }
            let opener = parse_opener(value).with_context(|| format!("opener {key:?}"))?;
            Ok((key, opener))
        })
        .collect()
}

fn parse_opener(value: Value) -> Result<ConfiguredOpener> {
    if value.is_null() {
        return Ok(ConfiguredOpener::Editor);
    }
    let Value::Object(mut fields) = value else {
        return Err(anyhow!("expected argv or plugin/message fields"));
    };
    if let Some(argv) = fields.remove("argv") {
        if !fields.is_empty() {
            return Err(anyhow!("unexpected fields"));
        }
        let argv: Vec<String> =
            serde_json::from_value(argv).context("argv must contain strings")?;
        validate_argv(&argv)?;
        return Ok(ConfiguredOpener::Command(argv));
    }

    let destination = match (fields.remove("plugin_id"), fields.remove("plugin")) {
        (Some(id), None) if !fields.contains_key("config") => {
            let Value::Number(id) = id else {
                return Err(anyhow!("invalid plugin_id"));
            };
            if !nonnegative_integer(&id) || id.as_f64().is_none_or(|id| id > f64::from(u32::MAX)) {
                return Err(anyhow!("invalid plugin_id"));
            }
            ConfiguredDestination::Id(id)
        },
        (None, Some(plugin)) => {
            let url = plugin
                .as_str()
                .context("plugin destination must be a string")?;
            ConfiguredDestination::Url(plugin_destination(url)?)
        },
        _ => {
            return Err(anyhow!(
                "expected plugin with optional config, or plugin_id without config"
            ))
        },
    };
    let config = match fields.remove("config") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(config) => {
            serde_json::from_value(config).context("plugin config must map strings to strings")?
        },
    };
    let message = match fields.remove("message") {
        None => "open".to_owned(),
        Some(Value::String(message)) => message,
        Some(_) => return Err(anyhow!("message must be a string")),
    };
    nonblank(&message, "message")?;
    let args = match fields.remove("args") {
        None => BTreeMap::new(),
        Some(args) => {
            serde_json::from_value(args).context("plugin args must map strings to strings")?
        },
    };
    let delivery = match fields.remove("delivery") {
        None => Delivery::Auto,
        Some(Value::String(delivery)) if delivery == "auto" => Delivery::Auto,
        Some(Value::String(delivery)) if delivery == "message" => Delivery::Message,
        _ => return Err(anyhow!("unknown delivery")),
    };
    if !fields.is_empty() {
        return Err(anyhow!("unexpected fields"));
    }
    Ok(ConfiguredOpener::Reader {
        destination,
        config,
        message,
        args,
        delivery,
    })
}

fn plugin_destination(value: &str) -> Result<String> {
    nonblank(value, "plugin destination")?;
    if value.starts_with('/') {
        let mut url = String::from("file://");
        const HEX: &[u8] = b"0123456789ABCDEF";
        for byte in value.bytes() {
            if byte <= b' ' || byte >= 127 || b"\"#%<>?\\\x60{}".contains(&byte) {
                url.push('%');
                url.push(char::from(HEX[usize::from(byte >> 4)]));
                url.push(char::from(HEX[usize::from(byte & 15)]));
            } else {
                url.push(char::from(byte));
            }
        }
        return Ok(url);
    }
    if !value.contains(':') {
        if value.contains(['/', '\\']) || value.starts_with('.') {
            return Err(anyhow!(
                "plugin destination must be an alias or an absolute path"
            ));
        }
    } else {
        if value.contains(['?', '#']) {
            return Err(anyhow!("escape literal # and ? in plugin URL paths"));
        }
        let yinz_url =
            value.starts_with("yinz:") && value.len() > 5 && !value.starts_with("yinz://");
        let local_file_url = value.starts_with("file:/")
            && (!value.starts_with("file://")
                || value.starts_with("file:///")
                || value.starts_with("file://localhost/"));
        if !yinz_url && !local_file_url {
            return Err(anyhow!(
                "expected an alias, yinz: URL, absolute path, or absolute local file: URL"
            ));
        }
    }
    Ok(value.to_owned())
}

#[cfg(test)]
#[path = "unit/file_finder.rs"]
mod tests;
