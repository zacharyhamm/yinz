//! CLI flags for `cargo xtask`
use std::ffi::OsString;
use std::path::PathBuf;

xflags::xflags! {
    src "./src/flags.rs"

    /// Build, test and install Yinz
    cmd xtask {
        /// Show the migration notice for `cargo make`
        cmd deprecated {
            repeated _args: OsString
        }

        /// Run the local merge gate or build and test release artifacts
        cmd ci {
            /// Run Docker terminal tests
            cmd e2e {
                /// Build the E2E GNU binary in Debian slim (requires Docker)
                optional --build
                /// Run the E2E tests
                optional --test
                /// Additional arguments for `--test`
                repeated args: OsString
            }

            /// Perform cross-compiled release builds
            cmd cross {
                /// Target-triple to compile the application for
                required triple: OsString
            }

            /// Run the local merge gate on the rebased commit
            cmd check {
            }

            /// Check each package and the standalone SDK consumer in isolation.
            cmd packages {
            }

            /// Verify regression coverage in the compiled unit and integration suites.
            cmd regressions {
                /// Also run the tests listed in .config/regressions.toml.
                optional --run
            }

            /// Look for undefined behavior with Miri. `check` does not run this.
            cmd miri {
            }

            /// Verify compatibility with the latest stable GitHub release.
            cmd previous-release {
                /// Use release builds of the local binary and test.
                optional --release
                /// Run the broker test after remote-test --build instead.
                optional --remote
            }

            /// Native release build (no cross-compilation)
            cmd build-release {
            }
        }

        /// Generate the IPC and nested session protobuf contracts.
        cmd proto {
            /// Verify the checked-in files without writing to the checkout.
            optional --check
        }

        /// Generate the public plugin protocol JSON Schema and reference tables.
        cmd plugin-schema {
            /// Verify the checked-in bytes without writing.
            optional --check
        }

        /// Build a Linux source-update archive with Zig (requires installed toolchains).
        cmd source-build {
            required target: String
        }

        /// Format the workspace, build and run all unit tests and doctests
        cmd make {
            /// Build in release mode without debug symbols
            optional -r, --release
            /// Clean project before building
            optional -c, --clean
        }

        /// Install a runnable `yinz` executable and web assets
        cmd install {
            /// Install builtin files into this Yinz data directory (replaces shipped files).
            optional --data-dir path: PathBuf
            required destination: PathBuf
            /// Cargo profile to build with (e.g. `dev` for a fast, unoptimized install).
            /// Defaults to `release`.
            optional --profile name: String
            /// Build with the `release-low-mem` profile (ThinLTO with 16 codegen units
            /// instead of 8). Cannot be combined with `--profile`.
            optional --low-memory
            /// Extra arguments appended to the native `cargo build` invocation
            /// (e.g. `--no-default-features`, `--features ...`, `--offline`, `--locked`, `-j N`).
            repeated args: OsString
        }

        /// Install builtin assets and run a debug build of Yinz
        cmd run {
            /// Run with a scratch data directory (target/dev-data).
            optional --quick-run
            /// Use this data directory for installation and execution
            optional --data-dir path: PathBuf
            /// Arguments to pass to Yinz
            repeated args: OsString
        }

        /// Format the Rust workspace
        cmd format {
            /// Run `cargo fmt` in check mode
            optional --check
        }

        /// Check lint policy and run Clippy with warnings denied
        cmd lint {
            /// Apply clippy's automatic suggestions instead of only reporting them
            optional --fix
            /// Arguments to pass after `cargo clippy --`
            repeated args: OsString
        }

        /// Run unit tests and, when selection permits, doctests
        cmd test {
            /// Arguments for `cargo nextest run` (e.g. `-p yinz-screen -E 'test(resize)'`)
            repeated args: OsString
        }

        /// Run whole-app integration tests
        cmd integration-test {
            /// Run the tests one at a time instead of in parallel
            optional --serial
            /// Arguments for `cargo nextest run`
            repeated args: OsString
        }

        /// Test SSH sessions and remote panes against a containerized SSH server
        cmd remote-test {
            /// Build the GNU binary in Debian slim (requires Docker) and bring the containers up
            optional --build
            /// With --build on Linux, use a native debug binary instead of the Debian build
            optional --native
            /// With --build on Linux, compile a newer release fixture for sequential updates
            optional --update-fixtures
            /// Run the tests
            optional --test
            /// Take the containers down and remove the generated keypair
            optional --clean
            /// Additional arguments for `--test`
            repeated args: OsString
        }

        /// Run the render throughput benchmarks
        cmd bench {
            /// Arguments to pass to Criterion (e.g. `--save-baseline main`, `--sample-size 20`,
            /// or a bare filter like `frame/plain_text`)
            repeated args: OsString
        }

        /// Build the application without installing web assets
        cmd build {
            /// Build in release mode without debug symbols
            optional -r, --release
            /// Cargo profile to build with (e.g. `dev`). Mutually exclusive with `--release`
            optional --profile name: String
            /// Cargo arguments after the build flags, with an optional `--` separator
            /// (e.g. `--no-default-features`, `--features ...`, `--offline`, `--locked`, `-j N`).
            repeated args: OsString
        }
    }
}
// generated start
// The following code is generated by `xflags` macro.
// Run `env UPDATE_XFLAGS=1 cargo build` to regenerate.
#[derive(Debug)]
pub struct Xtask {
    pub subcommand: XtaskCmd,
}

#[derive(Debug)]
pub enum XtaskCmd {
    Deprecated(Deprecated),
    Ci(Ci),
    Proto(Proto),
    PluginSchema(PluginSchema),
    SourceBuild(SourceBuild),
    Make(Make),
    Install(Install),
    Run(Run),
    Format(Format),
    Lint(Lint),
    Test(Test),
    IntegrationTest(IntegrationTest),
    RemoteTest(RemoteTest),
    Bench(Bench),
    Build(Build),
}

#[derive(Debug)]
pub struct Deprecated {
    pub _args: Vec<OsString>,
}

#[derive(Debug)]
pub struct Ci {
    pub subcommand: CiCmd,
}

#[derive(Debug)]
pub enum CiCmd {
    E2e(E2e),
    Cross(Cross),
    Check(Check),
    Packages(Packages),
    Regressions(Regressions),
    Miri(Miri),
    PreviousRelease(PreviousRelease),
    BuildRelease(BuildRelease),
}

#[derive(Debug)]
pub struct E2e {
    pub args: Vec<OsString>,

    pub build: bool,
    pub test: bool,
}

#[derive(Debug)]
pub struct Cross {
    pub triple: OsString,
}

#[derive(Debug)]
pub struct Check;

#[derive(Debug)]
pub struct Packages;

#[derive(Debug)]
pub struct Regressions {
    pub run: bool,
}

#[derive(Debug)]
pub struct Miri;

#[derive(Debug)]
pub struct PreviousRelease {
    pub release: bool,
    pub remote: bool,
}

#[derive(Debug)]
pub struct BuildRelease;

#[derive(Debug)]
pub struct Proto {
    pub check: bool,
}

#[derive(Debug)]
pub struct PluginSchema {
    pub check: bool,
}

#[derive(Debug)]
pub struct SourceBuild {
    pub target: String,
}

#[derive(Debug)]
pub struct Make {
    pub release: bool,
    pub clean: bool,
}

#[derive(Debug)]
pub struct Install {
    pub destination: PathBuf,
    pub args: Vec<OsString>,

    pub data_dir: Option<PathBuf>,
    pub profile: Option<String>,
    pub low_memory: bool,
}

#[derive(Debug)]
pub struct Run {
    pub args: Vec<OsString>,

    pub quick_run: bool,
    pub data_dir: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Format {
    pub check: bool,
}

#[derive(Debug)]
pub struct Lint {
    pub args: Vec<OsString>,

    pub fix: bool,
}

#[derive(Debug)]
pub struct Test {
    pub args: Vec<OsString>,
}

#[derive(Debug)]
pub struct IntegrationTest {
    pub args: Vec<OsString>,

    pub serial: bool,
}

#[derive(Debug)]
pub struct RemoteTest {
    pub args: Vec<OsString>,

    pub build: bool,
    pub native: bool,
    pub update_fixtures: bool,
    pub test: bool,
    pub clean: bool,
}

#[derive(Debug)]
pub struct Bench {
    pub args: Vec<OsString>,
}

#[derive(Debug)]
pub struct Build {
    pub args: Vec<OsString>,

    pub release: bool,
    pub profile: Option<String>,
}

impl Xtask {
    #[allow(dead_code)]
    pub fn from_env_or_exit() -> Self {
        Self::from_env_or_exit_()
    }

    #[allow(dead_code)]
    pub fn from_env() -> xflags::Result<Self> {
        Self::from_env_()
    }

    #[allow(dead_code)]
    pub fn from_vec(args: Vec<std::ffi::OsString>) -> xflags::Result<Self> {
        Self::from_vec_(args)
    }
}
// generated end
