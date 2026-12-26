use super::settle_incarnation;
use yinz_runtime::envs::SessionState;
use yinz_types::{data::SessionIncarnation, input::cli_assets::CliAssets};

fn carried() -> SessionIncarnation {
    SessionIncarnation {
        id: "carried".into(),
        legacy_session: Some("older".into()),
    }
}

#[test]
fn an_update_continues_the_session_that_its_source_carries() {
    let session = SessionState::new("work".into());
    let mut assets = CliAssets {
        update_target: Some("operation".into()),
        update_source_session: Some("work".into()),
        update_incarnation: Some(carried()),
        ..Default::default()
    };
    settle_incarnation(&session, &mut assets);
    assert_eq!(session.incarnation(), carried());
    assert_eq!(assets.update_incarnation, Some(carried()));
}

#[test]
fn an_update_from_a_source_without_incarnations_names_the_source() {
    let session = SessionState::new("temporary".into());
    let own = session.incarnation().id;
    let mut assets = CliAssets {
        update_target: Some("operation".into()),
        update_source_session: Some("work".into()),
        ..Default::default()
    };
    settle_incarnation(&session, &mut assets);
    let settled = SessionIncarnation {
        id: own,
        legacy_session: Some("work".into()),
    };
    assert_eq!(session.incarnation(), settled);
    assert_eq!(assets.update_incarnation, Some(settled));
}

#[test]
fn an_ordinary_client_cannot_choose_the_incarnation() {
    let session = SessionState::new("work".into());
    let own = session.incarnation();
    for sent in [None, Some(carried())] {
        let mut assets = CliAssets {
            update_source_session: Some("older".into()),
            update_incarnation: sent,
            ..Default::default()
        };
        settle_incarnation(&session, &mut assets);
        assert_eq!(session.incarnation(), own);
        assert_eq!(assets.update_incarnation, Some(own.clone()));
    }
}
