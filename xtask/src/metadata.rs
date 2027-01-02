//! Helper functions for querying cargo metadata
use anyhow::Context;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};
use xshell::{cmd, Cmd, Shell};

/// Get cargo metadata for the workspace
pub fn get_cargo_metadata(sh: &Shell) -> anyhow::Result<Value> {
    let cargo = crate::cargo().context("Failed to find cargo executable")?;
    let metadata_json = cmd!(sh, "{cargo} metadata --format-version 1 --no-deps")
        .read()
        .context("Failed to run cargo metadata")?;

    serde_json::from_str(&metadata_json).context("Failed to parse cargo metadata JSON")
}

/// A workspace build unifies dependencies and can supply features that a
/// library forgot to request. Check its normal build before its tests, examples
/// and benches: dev-dependencies can hide the same mistake within one package.
pub fn check_packages(sh: &Shell) -> anyhow::Result<()> {
    let _pd = sh.push_dir(crate::project_root());
    let cargo = crate::cargo()?;
    // The standalone plugin has its own lockfile. Keep the normal build
    // independent of test-support and exercise each optional API on its own.
    let manifest = "yinz-plugin-sdk/src/unit/consumer/Cargo.toml";
    cmd!(
        sh,
        "{cargo} check --locked --manifest-path {manifest} --bins"
    )
    .run()
    .context("check the standalone SDK consumer without dev-dependencies")?;
    cmd!(
        sh,
        "{cargo} check --locked --manifest-path {manifest} --all-targets"
    )
    .run()
    .context("check the SDK consumer's default examples and tests")?;
    for feature in ["ui", "markdown"] {
        cmd!(sh, "{cargo} check --locked --manifest-path {manifest} --no-default-features --features {feature} --example {feature}")
            .run()
            .with_context(|| format!("check the standalone {feature} example"))?;
    }

    let metadata = get_cargo_metadata(sh)?;
    let packages = workspace_packages(&metadata)?;
    anyhow::ensure!(!packages.is_empty(), "Cargo listed no workspace packages");
    for package in packages {
        let name = package["name"].as_str().context("Missing package name")?;
        cmd!(sh, "{cargo} check --locked -p {name}")
            .run()
            .with_context(|| format!("check {name} with only its own default features"))?;
        cmd!(sh, "{cargo} check --locked -p {name} --all-targets")
            .run()
            .with_context(|| format!("check {name}'s development targets in isolation"))?;
    }
    Ok(())
}

/// Check declared workspace dependencies and the resolved graphs for plugin consumers.
pub fn check_dependency_boundaries(sh: &Shell, workspace: &Path) -> anyhow::Result<()> {
    let _pd = sh.push_dir(workspace);
    validate_dependency_boundaries(&get_cargo_metadata(sh)?)?;

    let cargo = crate::cargo().context("Failed to find cargo executable")?;
    // Select each library separately so other workspace members cannot enable its features.
    for root in ["yinz-tile", "yinz-tile-markdown"] {
        let tree = dependency_tree_command(sh, &cargo, root, "normal,build")
            .read()
            .with_context(|| format!("Failed to resolve the {root} plugin dependency graph"))?;
        validate_plugin_graph(root, &tree)?;
    }
    Ok(())
}

fn dependency_tree_command<'a>(sh: &'a Shell, cargo: &Path, root: &str, edges: &str) -> Cmd<'a> {
    let package_format = "{p}";
    cmd!(
        sh,
        "{cargo} tree --locked -p {root} --edges {edges} --target all --prefix none --format {package_format} --color never"
    )
}

const PLUGIN_FORBIDDEN_DEPENDENCIES: &[&str] = &[
    "tokio",
    "log4rs",
    "kdl",
    "nix",
    "yinz-runtime",
    "yinz-agent-runtime",
    "yinz-plugin-authoring",
    "yinz-project-config",
];

fn validate_plugin_graph(root: &str, tree: &str) -> anyhow::Result<()> {
    validate_resolved_graph(
        root,
        tree,
        "plugin dependency graph",
        PLUGIN_FORBIDDEN_DEPENDENCIES,
    )
}

fn validate_resolved_graph(
    root: &str,
    tree: &str,
    graph: &str,
    deny_list: &[&str],
) -> anyhow::Result<()> {
    let package_names: BTreeSet<_> = tree
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    anyhow::ensure!(
        package_names.contains(root),
        "Cargo tree did not list {root} in its {graph}"
    );

    let forbidden: Vec<_> = package_names
        .into_iter()
        .filter(|name| deny_list.contains(name))
        .collect();
    anyhow::ensure!(
        forbidden.is_empty(),
        "{root} {graph} contains forbidden packages: {}",
        forbidden.join(", ")
    );
    Ok(())
}

const LIBRARY_DEPENDENCIES: &[(&str, &[&str])] = &[
    (
        "yinz-native-terminal",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-ipc",
            "yinz-cli",
            "yinz-config",
            "yinz-client",
            "yinz-session",
            "yinz-key-codec",
            "yinz-terminal",
            "yinz-test-support",
            "yinz-display",
            "yinz-sys",
        ],
    ),
    // Low-churn identities and shared key, coordinate, geometry and value types: no workspace
    // crates.
    ("yinz-core", &[]),
    // The display of `yinz open`, and a window's end of it. Both pass in the paths it needs.
    (
        "yinz-display",
        &["yinz-key-codec", "yinz-sys", "yinz-test-support"],
    ),
    // The QUIC endpoints, the remote relay and the local helper: no workspace crates, so whatever runs
    // either end can link them.
    ("yinz-tunnel", &[]),
    // Safe wrappers for operating-system calls: no workspace crates, so any crate can link it.
    ("yinz-sys", &[]),
    // The agent contracts (hooks, control, launch, providers, tracking, tool capture, program
    // status): above the core identities, below yinz-types, and free of layout or plugin
    // contracts.
    ("yinz-agent-types", &["yinz-core"]),
    // The layout contracts (layout tree, run commands, plugin locations, git plugin descriptors,
    // plugin aliases, pane tabs, multipanes): above the core identities and agent contracts,
    // below yinz-types, and free of plugin contracts.
    ("yinz-layout-types", &["yinz-core", "yinz-agent-types"]),
    // The plugin and action contracts (plugin events and commands, actions, options, keybinds,
    // hooks, context menus, the command palette, plugin data): above the core identities, agent
    // contracts and layout contracts, below yinz-types. This is the tree a plugin SDK links.
    (
        "yinz-plugin-types",
        &["yinz-core", "yinz-agent-types", "yinz-layout-types"],
    ),
    (
        "yinz-types",
        &[
            "yinz-core",
            "yinz-agent-types",
            "yinz-layout-types",
            "yinz-plugin-types",
        ],
    ),
    // The error prelude and logging traits, without the host runtime or the shared models: error
    // variants name only identities from yinz-core.
    ("yinz-errors", &["yinz-core"]),
    ("yinz-plugin-location", &["yinz-layout-types"]),
    (
        "yinz-runtime",
        &[
            "yinz-types",
            "yinz-errors",
            "yinz-agent-runtime",
            "yinz-plugin-location",
            "yinz-test-support",
            "yinz-sys",
        ],
    ),
    // Host-side agent services. No yinz-runtime: they receive paths, the binary and the
    // secure-dir helper through `AgentEnvironment`.
    (
        "yinz-agent-runtime",
        &["yinz-types", "yinz-errors", "yinz-sys"],
    ),
    // The Muse bridge takes its agent environment from the composition root.
    (
        "yinz-muse",
        &[
            "yinz-types",
            "yinz-errors",
            "yinz-agent-runtime",
            "yinz-test-support",
        ],
    ),
    ("yinz-tile", &["yinz-types", "yinz-errors"]),
    ("yinz-tile-markdown", &["yinz-tile"]),
    ("yinz-key-codec", &["yinz-core"]),
    ("yinz-host-protocol", &["yinz-types"]),
    (
        "yinz-storage",
        &["yinz-types", "yinz-runtime", "yinz-test-support"],
    ),
    (
        "yinz-project-config",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-test-support",
            "yinz-sys",
        ],
    ),
    (
        "yinz-config",
        &[
            "yinz-builtin-registry",
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-project-config",
            "yinz-test-support",
            "yinz-sys",
        ],
    ),
    (
        "yinz-plugin-protocol",
        &["yinz-test-support", "yinz-types", "yinz-sys"],
    ),
    ("yinz-builtin-registry", &[]),
    (
        "yinz-builtins",
        &[
            "project-data",
            "yinz-builtin-registry",
            "yinz-errors",
            "yinz-plugin-sdk",
            "yinz-test-support",
            "yinz-tile-markdown",
        ],
    ),
    (
        "yinz-plugin-sdk",
        &[
            "yinz-plugin-protocol",
            "yinz-tile",
            "yinz-tile-markdown",
            "yinz-types",
            "yinz-sys",
        ],
    ),
    (
        "yinz-plugin-authoring",
        &[
            "yinz-config",
            "yinz-types",
            "yinz-runtime",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-ipc",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-host-protocol",
            "yinz-sys",
        ],
    ),
    (
        "yinz-session",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-config",
            "yinz-ipc",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-cli",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-key-codec",
            "yinz-storage",
            "yinz-config",
            "yinz-ipc",
            "yinz-session",
        ],
    ),
    ("yinz-terminal-graphics", &["yinz-core"]),
    (
        "yinz-terminal",
        &[
            "yinz-types",
            "yinz-host-protocol",
            "yinz-runtime",
            "yinz-terminal-graphics",
            "yinz-test-support",
        ],
    ),
    ("yinz-process-api", &["yinz-types"]),
    (
        "yinz-process",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-ipc",
            "yinz-test-support",
            "yinz-process-api",
            "yinz-sys",
        ],
    ),
    (
        "yinz-codex",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-process",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-bus",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-storage",
            "yinz-config",
            "yinz-ipc",
            "yinz-session",
            "yinz-host-protocol",
            "yinz-process-api",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-server-os",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            // The OS backend runs accepted Bubblewrap environment launch checks.
            "yinz-project-config",
            "yinz-ipc",
            "yinz-process",
            "yinz-bus",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-routing",
        &[
            "yinz-bus",
            "yinz-types",
            "yinz-errors",
            "yinz-runtime",
            "yinz-ipc",
        ],
    ),
    (
        "yinz-panes",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-key-codec",
            "yinz-config",
            "yinz-ipc",
            "yinz-terminal",
            "yinz-bus",
            "yinz-tile",
        ],
    ),
    // The native command palette, owned by the screen. It draws with the terminal's characters
    // and frames and reads the bus's palette records, but sits beside the pane layer, not on it.
    (
        "yinz-command-palette",
        &[
            "yinz-types",
            "yinz-errors",
            "yinz-terminal",
            "yinz-bus",
            // The native agent palette shares the plugin Markdown parser and wrapping.
            "yinz-tile-markdown",
            // It also shares agent timeline, envelope, and quota presentation.
            "agent-proto",
        ],
    ),
    (
        "yinz-tab",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-key-codec",
            "yinz-config",
            "yinz-ipc",
            "yinz-terminal",
            "yinz-bus",
            "yinz-panes",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-plugin-host",
        &[
            // Read-only local account quota RPC through Codex's app-server transport.
            "yinz-codex",
            // The route decoder answers with the Rust web app's response type.
            "yinz-builtins",
            // Replays its recordings against the Rust builtin.
            "agent-service",
            "project-store",
            // The web action fixture drives the Rust web app through the SDK.
            "yinz-plugin-sdk",
            "yinz-panes",
            "yinz-terminal",
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-key-codec",
            "yinz-storage",
            "yinz-config",
            "yinz-plugin-authoring",
            "yinz-plugin-protocol",
            "yinz-ipc",
            "yinz-session",
            "yinz-process",
            "yinz-bus",
            "yinz-routing",
            "yinz-tile",
            "yinz-tile-markdown",
            "yinz-test-support",
            "project-data",
            // Native palette workers reuse the shared archive readers.
            "agent-proto",
            "yinz-sys",
        ],
    ),
    (
        "yinz-agent-control",
        &[
            "yinz-bus",
            "yinz-ipc",
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-screen",
        &[
            "yinz-agent-control",
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-storage",
            "yinz-config",
            "yinz-ipc",
            "yinz-session",
            "yinz-cli",
            "yinz-terminal",
            "yinz-host-protocol",
            "yinz-bus",
            "yinz-routing",
            "yinz-panes",
            "yinz-command-palette",
            "yinz-tab",
            "yinz-tile-utils",
            "yinz-test-support",
        ],
    ),
    (
        "yinz-pty",
        &[
            "yinz-types",
            "yinz-runtime",
            "yinz-agent-runtime",
            "yinz-storage",
            "yinz-ipc",
            "yinz-session",
            "yinz-bus",
            "yinz-test-support",
            "yinz-terminal",
        ],
    ),
    // Storage and test-support only through its own `test-support` feature.
    (
        "project-data",
        &["yinz-tile", "yinz-storage", "yinz-test-support"],
    ),
    (
        "project-store",
        &["agent-proto", "project-data", "yinz-plugin-sdk"],
    ),
];

/// Edges `LIBRARY_DEPENDENCIES` allows only as dev-dependencies. The screen's tests drive it with parsed CLI actions and the pty's tests
/// assert on IPC messages and recorded events and wait with test-support's timeouts, but neither
/// thread names those crates otherwise.
/// The PTY tests construct snapshots and exercise the injected real terminal validator.
/// The tab's tests parse KDL layouts, stand up client IPC channels, and warm clipboard helpers.
/// Builtin disk lookup uses the runtime name list; only its evaluator and config tests
/// need the interpreter and configuration crates.
/// Config watcher tests wait on effective configuration content with test-support.
/// The native terminal's production round trips feed PTY bytes through the server's real grid
/// and native producer into its consumer; the client itself never links the server emulator.
/// Its prepared-attachment tests drive a stub SSH forward with test-support's warm scripts and waits.
/// Routing's production code needs only the error prelude; its tests build thread channels.
/// Plugin host tests wrap failure toasts with the screen’s notification renderer.
const DEV_ONLY_DEPENDENCIES: &[(&str, &[&str])] = &[
    ("yinz-runtime", &["yinz-test-support"]),
    ("yinz-display", &["yinz-test-support"]),
    ("yinz-terminal", &["yinz-test-support"]),
    ("yinz-builtins", &["yinz-test-support"]),
    (
        "yinz-plugin-host",
        &[
            "agent-service",
            "project-store",
            "yinz-panes",
            "yinz-plugin-sdk",
        ],
    ),
    ("yinz-routing", &["yinz-runtime"]),
    ("yinz-muse", &["yinz-test-support"]),
    (
        "yinz-native-terminal",
        &["yinz-terminal", "yinz-test-support"],
    ),
    ("yinz-storage", &["yinz-test-support"]),
    ("yinz-project-config", &["yinz-test-support"]),
    ("yinz-config", &["yinz-test-support"]),
    ("yinz-plugin-authoring", &["yinz-test-support"]),
    ("yinz-plugin-protocol", &["yinz-test-support"]),
    ("yinz-screen", &["yinz-cli", "yinz-test-support"]),
    ("yinz-session", &["yinz-test-support"]),
    ("yinz-agent-control", &["yinz-test-support"]),
    (
        "yinz-pty",
        &[
            "yinz-ipc",
            "yinz-storage",
            "yinz-test-support",
            "yinz-terminal",
        ],
    ),
    (
        "yinz-tab",
        &["yinz-config", "yinz-ipc", "yinz-test-support"],
    ),
    ("yinz-panes", &["yinz-config", "yinz-tile"]),
];

/// The package that composes the concrete backends into the running program.
const COMPOSITION_ROOT: &str = "yinz";

/// Crates only `COMPOSITION_ROOT` may depend on, under any dependency kind or target. They hold
/// concrete backends that every other crate reaches only through a trait, so this rule covers
/// every workspace member, including those `LIBRARY_DEPENDENCIES` does not list.
const ROOT_ONLY_DEPENDENCIES: &[&str] = &["yinz-server-os"];

/// `(package, root-only crate)` pairs allowed as dev-dependencies only. The package's
/// production code still reaches the backend through its trait; only its tests build the
/// concrete one.
const ROOT_ONLY_DEV_EXCEPTIONS: &[(&str, &str)] = &[
    // Attachment tests drive the production router, screen publication and ACK gate
    // through the real socket writer and descriptor registry under forced ClientId reuse.
    // A fake backend cannot observe the writer's refusal prefix or a reused ID's sockets.
    ("yinz-server", "yinz-server-os"),
];

/// Features that exist only for other crates' tests. Enabled from a normal or build dependency,
/// one is compiled into everything that links the crate, the release binary included, and every
/// build has it on, so a `cfg(any(test, feature = "test-support"))` gate excludes nothing.
pub(super) fn is_test_feature(feature: &str) -> bool {
    matches!(feature, "test-support" | "runner-tests") || feature.ends_with("-test-support")
}

/// Crates that must build no guest-language engine and nothing that links one.
/// `yinz-config` provides the manifest validator to consumers without pulling in an engine.
/// `yinz-plugin-protocol` provides command decoding and byte positions to runners and SDKs.
const ENGINE_FREE: &[&str] = &[
    "project-store",
    "yinz-plugin-authoring",
    "yinz-config",
    "yinz-plugin-protocol",
    "yinz-plugin-sdk",
    "yinz-builtins",
];
const ENGINES: &[&str] = &[
    "yinz-steel",
    "steel-core",
    "deno_core",
    "deno_ast",
    "v8",
    "wasmi",
    "wasmi_core",
    "wasmi_wasi",
    "yinz-plugin-host",
    "yinz-bus",
    "yinz-process",
    "yinz-terminal",
];

fn workspace_packages(metadata: &Value) -> anyhow::Result<Vec<&Value>> {
    let packages = metadata["packages"]
        .as_array()
        .context("Missing packages in Cargo metadata")?;
    let members = metadata["workspace_members"]
        .as_array()
        .context("Missing workspace members in Cargo metadata")?;
    Ok(packages
        .iter()
        .filter(|p| members.contains(&p["id"]))
        // Cargo can include vendored path dependencies as implicit members.
        // Dependency boundaries describe Yinz layers, not third-party libraries.
        .filter(|p| {
            let vendored = metadata["workspace_root"]
                .as_str()
                .zip(p["manifest_path"].as_str())
                .is_some_and(|(root, manifest)| {
                    std::path::Path::new(manifest)
                        .strip_prefix(root)
                        .is_ok_and(|relative| relative.starts_with("vendor"))
                });
            !vendored
        })
        .collect())
}

fn validate_dependency_boundaries(metadata: &Value) -> anyhow::Result<()> {
    let workspace = workspace_packages(metadata)?;
    for package in workspace.iter().filter(|p| p["name"] != COMPOSITION_ROOT) {
        for dependency in package["dependencies"]
            .as_array()
            .context("Missing dependencies in Cargo metadata")?
        {
            let target = dependency["name"]
                .as_str()
                .context("Missing dependency name")?;
            let name = package["name"].as_str().context("Missing package name")?;
            // Keep the scalar reference encoder out of multi-megabyte image transfers.
            if name == "yinz-terminal-graphics" && target == "base64" && dependency["kind"] != "dev"
            {
                anyhow::bail!(
                    "use base64-simd for graphics payloads and keep base64 in dev-dependencies"
                );
            }
            let excepted =
                dependency["kind"] == "dev" && ROOT_ONLY_DEV_EXCEPTIONS.contains(&(name, target));
            if ROOT_ONLY_DEPENDENCIES.contains(&target) && !excepted {
                anyhow::bail!(
                    "{name} may not depend on {target}; only {COMPOSITION_ROOT} may (kind: {}, target: {})",
                    dependency["kind"],
                    dependency["target"]
                );
            }
        }
    }
    for package in &workspace {
        for dependency in package["dependencies"]
            .as_array()
            .context("Missing dependencies in Cargo metadata")?
        {
            let features = dependency["features"].as_array().into_iter().flatten();
            // The binary's vendored_curl feature can mask a system OpenSSL
            // dependency when this package is built by itself.
            if dependency["name"] == "isahc" {
                anyhow::ensure!(
                    features.clone().any(|f| f == "static-ssl"),
                    "{} needs isahc's static-ssl feature for standalone builds",
                    package["name"].as_str().context("Missing package name")?
                );
            }
            if dependency["kind"] == "dev" {
                continue;
            }
            if let Some(feature) = features
                .filter_map(Value::as_str)
                .find(|feature| is_test_feature(feature))
            {
                anyhow::bail!(
                    "{} may enable {}'s {feature} feature only from a dev-dependency (kind: {}, target: {})",
                    package["name"].as_str().context("Missing package name")?,
                    dependency["name"]
                        .as_str()
                        .context("Missing dependency name")?,
                    dependency["kind"],
                    dependency["target"]
                );
            }
        }
    }
    for (name, allowed) in LIBRARY_DEPENDENCIES {
        let package = workspace
            .iter()
            .find(|p| p["name"] == *name)
            .with_context(|| format!("Required library {name} is missing from the workspace"))?;
        for dependency in package["dependencies"]
            .as_array()
            .context("Missing dependencies in Cargo metadata")?
        {
            let target = dependency["name"]
                .as_str()
                .context("Missing dependency name")?;
            if workspace.iter().any(|p| p["name"] == target) && !allowed.contains(&target) {
                anyhow::bail!(
                    "{name} may not depend on {target} (kind: {}, target: {})",
                    dependency["kind"],
                    dependency["target"]
                );
            }
            let dev_only = DEV_ONLY_DEPENDENCIES
                .iter()
                .any(|(source, targets)| source == name && targets.contains(&target));
            if dev_only && dependency["kind"] != "dev" {
                anyhow::bail!(
                    "{name} may depend on {target} only as a dev-dependency (kind: {}, target: {})",
                    dependency["kind"],
                    dependency["target"]
                );
            }
        }
    }
    anyhow::ensure!(
        !workspace.iter().any(|p| p["name"] == "yinz-utils"),
        "yinz-utils must not be reintroduced"
    );
    validate_engine_free(&workspace)
}

/// Checks each `ENGINE_FREE` crate's dependencies of every kind, then the normal and build
/// dependencies of each workspace crate it builds. Only direct edges from workspace crates are
/// visible in `--no-deps` metadata.
fn validate_engine_free(workspace: &[&Value]) -> anyhow::Result<()> {
    for root in ENGINE_FREE {
        let mut pending = vec![*root];
        let mut seen = Vec::new();
        while let Some(name) = pending.pop() {
            if seen.contains(&name) {
                continue;
            }
            seen.push(name);
            let package = workspace
                .iter()
                .find(|p| p["name"] == name)
                .with_context(|| {
                    format!("Engine-free crate {name} is missing from the workspace")
                })?;
            for dependency in package["dependencies"]
                .as_array()
                .context("Missing dependencies in Cargo metadata")?
            {
                if name != *root && dependency["kind"] == "dev" {
                    continue;
                }
                let target = dependency["name"]
                    .as_str()
                    .context("Missing dependency name")?;
                if ENGINES.contains(&target) {
                    anyhow::bail!(
                        "{root} may not build {target}, a dependency of {name} (kind: {}, target: {})",
                        dependency["kind"],
                        dependency["target"]
                    );
                }
                if let Some(next) = workspace.iter().find(|p| p["name"] == target) {
                    pending.push(next["name"].as_str().context("Missing package name")?);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "unit/metadata.rs"]
mod tests;
