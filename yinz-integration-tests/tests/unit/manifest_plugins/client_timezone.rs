use super::*;

#[test]
fn client_timezone_multiclient_queries_listing_disconnect_and_late_headless_palette() {
    let directory = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "zone",
        "pane\npermissions \"ReadApplicationState\"",
    );
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_timezone(Some("America/Chicago"))
        .with_config("load_plugins clear-defaults=true {}\nmirror_session false")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane {{ plugin location=\"file:{}\" {{ shared true; }}; }}; }}",
            plugin.display()
        )))
        .start();
    session.wait_until("Chicago query and listing", |grid| {
        grid.contains("TZ actor \"America/Chicago\" -21600 -18000")
            && grid.contains("listed \"America/Chicago\"")
    });
    let other = session.attach_client_with_timezone(TERMINAL_SIZE, Some("Asia/Kolkata"));
    other.wait_until("Kolkata attachment broadcast", |grid| {
        grid.contains("zones") && grid.contains("Asia/Kolkata")
    });
    other.send_stdin(b"q");
    other.wait_until("acting Kolkata query and both listing zones", |grid| {
        grid.contains("TZ actor \"Asia/Kolkata\" 19800 19800")
            && grid.lines().iter().any(|line| {
                line.contains("listed")
                    && line.contains("America/Chicago")
                    && line.contains("Asia/Kolkata")
            })
    });
    // Start the headless provider after both attachments to exercise subscription snapshots.
    let provider = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "timezone",
        "permissions \"ReadApplicationState\"",
    );
    let response = lifecycle(
        &session,
        yinz_types::cli::PluginOperation::Start,
        &provider,
        Some(std::collections::BTreeMap::from([(
            "shared".into(),
            "true".into(),
        )])),
    );
    assert!(!response.plugins.is_empty(), "{response:?}");
    other.send_stdin(b"\x1b[112;7u");
    other.send_stdin(b"tzprovider");
    other.wait_until(
        "headless provider snapshot and Kolkata palette discovery",
        |grid| grid.contains("tzprovider Asia/Kolkata Asia/Kolkata 2"),
    );
    other.send_stdin(b"\r");
    other.wait_until("palette execution timezone", |grid| {
        grid.contains("TZ execution") && grid.contains("Asia/Kolkata")
    });
    other.send_stdin(b"\x1b");
    other.quit();
    session.wait_until("disconnected subject invalidation", |grid| {
        grid.lines().iter().any(|line| {
            line.contains("zones") && line.contains("null") && !line.contains("Asia/Kolkata")
        })
    });
    let missing = session.attach_client_with_timezone(TERMINAL_SIZE, None);
    missing.wait_until("missing-report reattachment", |grid| grid.contains("zones"));
    missing.send_stdin(b"q");
    missing.wait_until("unknown client query has no server fallback", |grid| {
        grid.contains("TZ actor null null null")
    });
    missing.quit();
    session.quit();
}

/// An open palette discovers a provider as soon as its load registers it, while the load still
/// holds back the instance's events. The timezone snapshot the same load asked for must reach
/// the provider first: the palette keeps the first answer.
#[test]
fn client_timezone_snapshot_precedes_discovery_from_an_open_palette() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_timezone(Some("America/Chicago"))
        .with_config("load_plugins clear-defaults=true {}\nmirror_session false")
        .start();
    session.wait_until("shell pane", |grid| grid.contains("Pane #1"));
    session.send_stdin(b"\x1b[112;7u");
    session.send_stdin(b"tzprovider");
    session.wait_until("open palette", |grid| grid.contains("> tzprovider"));
    let provider = yinz_test_support::stage_sdk_peer(
        directory.path(),
        "timezone",
        "permissions \"ReadApplicationState\"",
    );
    let response = lifecycle(
        &session,
        yinz_types::cli::PluginOperation::Start,
        &provider,
        Some(std::collections::BTreeMap::from([(
            "shared".into(),
            "true".into(),
        )])),
    );
    assert!(!response.plugins.is_empty(), "{response:?}");
    session.wait_until("discovery after the subscription snapshot", |grid| {
        grid.contains("tzprovider America/Chicago America/Chicago 1")
    });
    session.quit();
}
