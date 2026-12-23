use std::ffi::{OsStr, OsString};
use yinz_runtime::errors::prelude::*;

#[cfg(feature = "builtin-sdk-fixture")]
#[path = "unit/builtin_sdk_runner_fixture.rs"]
mod fixture;

type Runner = fn() -> Result<(), yinz_plugin_sdk::Error>;

pub(crate) fn factory(identity: &OsStr) -> Option<Runner> {
    RUNNERS
        .iter()
        .find_map(|(name, run)| (identity == *name).then_some(*run))
}

// Factories must construct inert plugins until the SDK claims the protocol pipes.
static RUNNERS: &[(&str, Runner)] = &[
    ("context-menu", || {
        yinz_plugin_sdk::run(yinz_builtins::context_menu::ContextMenu::default())
    }),
    ("layout-palette", || {
        use yinz_config::layout_diagnostics::{format_error, format_source};
        yinz_plugin_sdk::run(yinz_builtins::layout_palette::LayoutPalette::new(
            format_error,
            format_source,
        ))
    }),
    ("agent-exit", || {
        yinz_plugin_sdk::run(yinz_builtins::agent_exit::AgentExit::default())
    }),
    ("agent-policy", || {
        yinz_plugin_sdk::run(yinz_builtins::agent_policy::AgentPolicy)
    }),
    ("configuration", || {
        yinz_plugin_sdk::run(yinz_builtins::configuration::Configuration::default())
    }),
    ("configuration-palette", || {
        yinz_plugin_sdk::run(yinz_builtins::configuration_palette::ConfigurationPalette)
    }),
    ("file-finder", || {
        yinz_plugin_sdk::run(yinz_builtins::file_finder::FileFinder::default())
    }),
    ("host-command", || {
        yinz_plugin_sdk::run(yinz_builtins::host_command::HostCommand)
    }),
    ("link", || {
        yinz_plugin_sdk::run(yinz_builtins::link::Link::default())
    }),
    ("multiple-select", || {
        yinz_plugin_sdk::run(yinz_builtins::multiple_select::MultipleSelect::default())
    }),
    ("new-agent", || {
        use yinz_agent_runtime::launch::{command_in_context, plan};
        yinz_plugin_sdk::run(yinz_builtins::new_agent::NewAgent::new(
            plan,
            command_in_context,
        ))
    }),
    ("plugin-palette", || {
        yinz_plugin_sdk::run(yinz_builtins::plugin_palette::PluginPalette)
    }),
    ("session-palette", || {
        yinz_plugin_sdk::run(yinz_builtins::session_palette::SessionPalette::default())
    }),
    ("strider", || {
        yinz_plugin_sdk::run(yinz_builtins::strider::Strider::default())
    }),
    ("web", || {
        yinz_plugin_sdk::run(yinz_builtins::web::Web::new(
            yinz_server::decode_web_request,
        ))
    }),
    ("shared-test", || {
        yinz_plugin_sdk::run(yinz_builtins::shared_test::SharedTest::default())
    }),
    ("agent-service", || {
        yinz_plugin_sdk::run(agent_service::AgentService::default())
    }),
    ("project-store", || {
        yinz_plugin_sdk::run(project_store::ProjectStorePlugin::default())
    }),
    ("status-bar", || {
        yinz_plugin_sdk::run(yinz_builtins::status_bar::StatusBar::default())
    }),
    ("compact-bar", || {
        yinz_plugin_sdk::run(yinz_builtins::compact_bar::CompactBar::default())
    }),
    ("tab-bar", || {
        yinz_plugin_sdk::run(yinz_builtins::tab_bar::TabBar::default())
    }),
    ("quit-confirmation", || {
        yinz_plugin_sdk::run(yinz_builtins::quit_confirmation::QuitConfirmation::default())
    }),
    #[cfg(feature = "builtin-sdk-fixture")]
    ("test-fixture", fixture::run::<false>),
    #[cfg(feature = "builtin-sdk-fixture")]
    ("test-fixture-conditional", fixture::run::<true>),
];

pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let (Some(identity), None) = (args.next(), args.next()) else {
        bail!(
            "usage: yinz {} <identity> (expected exactly one builtin SDK identity)",
            yinz_builtins::BUILTIN_SDK_RUNNER_ARG
        );
    };
    let run =
        factory(&identity).with_context(|| format!("unknown builtin SDK identity {identity:?}"))?;
    run().with_context(|| format!("builtin SDK runner {identity:?}"))
}
