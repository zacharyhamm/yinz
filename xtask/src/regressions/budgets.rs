//! Check the effective resources of expensive fixtures in the same nextest
//! listing that verifies the inventory. Nextest evaluates the actual selectors,
//! including binary restrictions, regular expressions and exclusions.

use std::time::Duration;
use toml::Value;
use yinz_test_support::deadlines;

/// Each setting comes from the first matching override that specifies it.
/// Walking backwards lets an earlier rule override the result for its tests.
fn requirement(
    profile: Option<&Value>,
    tests: &str,
    field: &str,
    accepts: impl Fn(&Value) -> bool,
) -> String {
    let mut allowed = if profile.and_then(|p| p.get(field)).is_some_and(&accepts) {
        "all()".to_owned()
    } else {
        "none()".to_owned()
    };
    let rules = profile
        .and_then(|p| p.get("overrides"))
        .and_then(Value::as_array);
    for rule in rules.into_iter().flatten().rev() {
        let Some(value) = rule.get(field) else {
            continue;
        };
        let filter = rule
            .get("filter")
            .and_then(Value::as_str)
            .unwrap_or("all()");
        allowed = if accepts(value) {
            // A platform-limited rule cannot promise resources on every
            // runner. Require a sufficient fallback. A smaller limit on
            // even one platform still has to be respected.
            if rule.get("platform").is_some() {
                continue;
            }
            format!("(({filter}) | {allowed})")
        } else {
            format!("(!({filter}) & {allowed})")
        };
    }
    format!("(!({tests}) | {allowed})")
}

fn kill_time(value: &Value) -> Option<Duration> {
    let period = humantime::parse_duration(value.get("period")?.as_str()?).ok()?;
    let periods = value
        .get("terminate-after")?
        .as_integer()?
        .try_into()
        .ok()?;
    period.checked_mul(periods)
}

pub(super) fn constraints(config: &toml::Table, name: &str) -> Vec<String> {
    let profile = config
        .get("profile")
        .and_then(|profiles| profiles.get(name));
    let timeout = |tests, wait| {
        requirement(profile, tests, "slow-timeout", |value| {
            // A period alone reports slow tests without terminating them.
            value.get("terminate-after").is_none() || kill_time(value).is_some_and(|t| t > wait)
        })
    };
    let exclusive = |tests| {
        requirement(profile, tests, "threads-required", |value| {
            value.as_str() == Some("num-test-threads")
        })
    };
    if name == "default" {
        return vec![
            timeout(
                "test(web_builtin_browser_phone_flows)",
                deadlines::BROWSER + deadlines::BROWSER_SHUTDOWN,
            ),
            // Each installed plugin starts multiple sessions sequentially.
            timeout("test(/^installed_builtin_/)", Duration::from_secs(60)),
            timeout(
                "test(web_startup_unpublished_deadline_recovers)",
                Duration::from_secs(90),
            ),
            exclusive("test(claude_permission_latency)"),
            exclusive(
                "test(command_palette_creates_renames_navigates_and_confirms_closing) | \
                 test(command_palette_finds_created_tabs_and_panes)",
            ),
        ];
    }
    let updates = "test(/::client_update_real::/)";
    let bars = "test(/(compact_bar|status_bar|tab_bar)_(wasm_deno|rust_plugin)_/)";
    vec![
        timeout(
            "test(same_version_source_update_streams_to_client_and_preserves_processes)",
            deadlines::SOURCE_UPDATE + deadlines::UPDATE_SHUTDOWN,
        ),
        timeout(updates, deadlines::UPDATE + deadlines::UPDATE_SHUTDOWN),
        // A previous gate allowed eight concurrent copies of a 1.5 GB installation.
        requirement(profile, updates, "test-group", |value| {
            value
                .as_str()
                .and_then(|group| config.get("test-groups")?.get(group))
                .and_then(|group| group.get("max-threads"))
                .and_then(Value::as_integer)
                .is_some_and(|limit| (1..=4).contains(&limit))
        }),
        // Bar replays took over three minutes under load.
        timeout(bars, Duration::from_secs(180)),
        // A slow link alone can occupy a minute before any retransmission.
        timeout("test(/^link_profiles_ssh::/)", Duration::from_secs(60)),
        timeout("test(/^quic_tunnel_ssh::/)", Duration::from_secs(120)),
        exclusive(
            "test(claude_reporter_delivers_pre_tool_use_before_writing_evidence) | \
             test(daemon_hooks_use_the_registered_conversation_and_ignore_inherited_targets)",
        ),
    ]
}
