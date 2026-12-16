use std::ffi::OsString;
use yinz_runtime::errors::prelude::*;

#[cfg(feature = "builtin-sdk-fixture")]
#[path = "unit/builtin_sdk_runner_fixture.rs"]
mod fixture;

type Runner = fn() -> Result<(), yinz_plugin_sdk::Error>;

// Factories must construct inert plugins until the SDK claims the protocol pipes.
static RUNNERS: &[(&str, Runner)] = &[
    #[cfg(feature = "builtin-sdk-fixture")]
    ("test-fixture", fixture::run),
];

pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let (Some(identity), None) = (args.next(), args.next()) else {
        bail!(
            "usage: yinz {} <identity> (expected exactly one builtin SDK identity)",
            yinz_builtins::BUILTIN_SDK_RUNNER_ARG
        );
    };
    let (_, run) = RUNNERS
        .iter()
        .find(|(name, _)| identity == *name)
        .with_context(|| format!("unknown builtin SDK identity {identity:?}"))?;
    run().with_context(|| format!("builtin SDK runner {identity:?}"))
}
