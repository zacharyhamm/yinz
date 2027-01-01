use super::*;
use yinz_types::data::{CommandType, SessionInfo, SessionListSnapshot};
use yinz_types::internal_ids::TabPosition;

#[path = "session_save.rs"]
mod session_save_tests;

fn project(kind: CommandType, reply: Result<TypedReply>) -> crate::response::DecodedResponse {
    crate::response::granted(&kind, reply.unwrap()).unwrap()
}

#[test]
fn pane_and_session_replies_only_send_agent_settings_to_builtins() {
    use super::super::queries::pane_info_reply;
    let mut pane = yinz_types::data::PaneInfo::default();
    pane.process.agent_settings = yinz_types::agent::AgentSettings::new(Some("opus"), Some("high"));
    pane.process.session_usage = Some(serde_json::from_str(r#"{"total_tokens":42}"#).unwrap());
    for builtin in [false, true] {
        let mut session = SessionInfo::new("live".into());
        session
            .panes
            .panes
            .insert(TabPosition::new(0), vec![pane.clone()]);
        let direct = project(
            CommandType::GetPaneInfo,
            pane_info_reply(Some(pane.clone()), builtin),
        )
        .expect_json();
        let list = project(
            CommandType::GetSessionList,
            session_list_reply(
                SessionListSnapshot {
                    live_sessions: vec![session],
                    ..Default::default()
                },
                builtin,
            ),
        )
        .expect_json();
        let mut expected = serde_json::json!(pane);
        if !builtin {
            expected
                .as_object_mut()
                .unwrap()
                .remove("agent_settings")
                .unwrap();
            expected
                .as_object_mut()
                .unwrap()
                .remove("session_usage")
                .unwrap();
        }
        assert_eq!(direct, expected);
        assert_eq!(list["live_sessions"][0]["panes"]["panes"]["0"][0], expected);
    }
}

#[test]
fn pane_paths_that_are_not_utf8_are_readable_in_pane_and_session_replies() {
    use super::super::queries::pane_info_reply;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use yinz_types::data::PaneInfo;
    use yinz_types::pane_tabs::{
        PaneTabDescriptor, PaneTabInfo, PaneTabLoadState, PaneTabsId, PaneTabsInfo,
    };

    let pane_with_cwd = |cwd: &OsStr| PaneInfo {
        process: yinz_types::data::PaneInfoProcess {
            target: yinz_types::command::PaneTarget::Bubblewrap { root: cwd.into() },
            ..Default::default()
        },
        pane_tabs: Some(PaneTabsInfo {
            id: PaneTabsId(1),
            pane_id: PaneId::default(),
            overlay_group: true,
            tabs: vec![PaneTabInfo {
                descriptor: PaneTabDescriptor {
                    metadata: Default::default(),
                    label: "Files".into(),
                    location: "yinz:strider".into(),
                    configuration: Default::default(),
                    initial_cwd: Some(cwd.into()),
                },
                plugin_id: None,
                terminal_id: None,
                state: PaneTabLoadState::Unloaded,
            }],
            active: 0,
            bar_focused: vec![],
        }),
        ..Default::default()
    };
    let raw = pane_with_cwd(OsStr::from_bytes(b"/work/\xff"));
    let readable = pane_with_cwd(OsStr::new("/work/\u{fffd}"));
    let valid = pane_with_cwd(OsStr::new("/work/λ"));
    for (pane, expected) in [(&raw, &readable), (&valid, &valid)] {
        assert_eq!(
            project(
                CommandType::GetPaneInfo,
                pane_info_reply(Some(pane.clone()), false)
            )
            .expect_json(),
            serde_json::json!(expected)
        );
    }

    let sessions = |odd: PaneInfo| {
        [("odd", odd), ("peer", valid.clone())].map(|(name, pane)| {
            let mut session = SessionInfo::new(name.into());
            session.panes.panes.insert(TabPosition::new(0), vec![pane]);
            session
        })
    };
    let reply = project(
        CommandType::GetSessionList,
        session_list_reply(
            SessionListSnapshot {
                live_sessions: sessions(raw).into(),
                ..Default::default()
            },
            false,
        ),
    )
    .expect_json();
    let expected = sessions(readable);
    assert_eq!(
        reply,
        serde_json::json!({"live_sessions": expected, "resurrectable_sessions": []})
    );
}

#[test]
fn session_list_projects_each_age_independently_and_skips_unrepresentable_peers() {
    let mut live = SessionInfo::new("live".into());
    live.creation_time = Duration::new(19, 314);
    let mut live_sessions = vec![live];
    if let Ok(overflow) = usize::try_from(u64::from(u32::MAX) + 1) {
        let mut invalid = SessionInfo::new("out-of-range".into());
        invalid.tabs.push(yinz_types::data::TabInfo {
            tab_id: yinz_types::internal_ids::TabId::new(overflow),
            ..Default::default()
        });
        live_sessions.push(invalid);
    }
    let reply = project(
        CommandType::GetSessionList,
        session_list_reply(
            SessionListSnapshot {
                live_sessions,
                resurrectable_sessions: vec![("dead".into(), Duration::new(41, 999))],
            },
            false,
        ),
    )
    .expect_json();
    assert_eq!(reply["live_sessions"].as_array().unwrap().len(), 1);
    assert_eq!(reply["live_sessions"][0]["name"], "live");
    assert_eq!(
        reply["live_sessions"][0]["creation_time"],
        serde_json::json!({"secs":19,"nanos":0})
    );
    assert_eq!(
        reply["resurrectable_sessions"],
        serde_json::json!([["dead",{"secs":41,"nanos":0}]])
    );
}

/// A bulk delete may report success only after a complete scan. An unreadable inventory
/// directory is the error rather than an empty inventory; a missing one is empty.
#[cfg(unix)]
#[test]
fn dead_session_inventory_reports_unreadable_directories() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let sock_dir = root.path().join("sock");
    let cache_dir = root.path().join("cache");
    assert_eq!(
        super::dead_sessions(&sock_dir, &cache_dir).unwrap(),
        Vec::<SessionName>::new()
    );
    std::fs::create_dir_all(cache_dir.join("dead")).unwrap();
    std::fs::create_dir_all(&sock_dir).unwrap();
    assert_eq!(
        super::dead_sessions(&sock_dir, &cache_dir).unwrap(),
        vec![SessionName::new("dead")]
    );
    for unreadable in [&cache_dir, &sock_dir] {
        let set_mode = |mode| {
            std::fs::set_permissions(unreadable, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        set_mode(0o000);
        // A privileged user reads the directory regardless; there is nothing to observe.
        let refused = std::fs::read_dir(unreadable).is_err();
        let result = super::dead_sessions(&sock_dir, &cache_dir);
        set_mode(0o755);
        if refused {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains(&unreadable.display().to_string()), "{error}");
        }
    }
}
