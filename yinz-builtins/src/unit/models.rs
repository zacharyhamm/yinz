use project_data::{location::Location, projects, store};
use std::{collections::BTreeMap, slice};
use yinz_plugin_sdk::{
    json, protocol,
    testing::{parent, Harness},
    types::agent::{
        launch::options,
        provider::{self, AgentProvider},
    },
    Actor, CommandType, Event, Host, Json, Plugin, PluginCommand, TypedReply,
};

struct ModelFixture {
    fixture: &'static Json,
    snapshots: slice::Iter<'static, Json>,
}

impl ModelFixture {
    fn verify_options(&mut self, providers: &[AgentProvider]) {
        let snapshot = self.snapshots.next().expect("unexpected provider delivery");
        provider::with_snapshot(providers, || {
            assert_eq!(json!(options::offered()), snapshot["offered"]);
            for cases in [&self.fixture["builtin_options"], &snapshot["options"]] {
                for (kind, expected) in cases.as_object().unwrap() {
                    assert_eq!(json!(options::effort_options(kind)), expected["efforts"]);
                    assert_eq!(json!(options::permission_modes(kind)), expected["modes"]);
                }
            }
        });
    }

    fn remember_project(&self, host: &mut Host<'_>) {
        let rows = host
            .call(
                PluginCommand::DataFetch {
                    request: store::project_list_request().in_namespace(store::SHARED),
                },
                |reply| match reply {
                    TypedReply::DataFetch(rows) => Some(rows),
                    _ => None,
                },
            )
            .unwrap();

        let registry = projects::from_rows(&rows);
        assert_eq!(json!(registry), json!({"app": self.fixture["project"]}));
        assert_eq!(
            json!(projects::for_cwd(
                &registry,
                &Location::local("/work/app/src")
            )),
            self.fixture["project"]
        );
        let plan = projects::plan_remember(&rows, "app", None, Some("next-trees"));
        if rows.truncated {
            assert_eq!(json!(plan), self.fixture["remember_incomplete"]);
            return;
        }
        assert_eq!(json!(plan), self.fixture["remember"]);
        let (_, mutations) = plan.unwrap();
        let report = host
            .call(
                PluginCommand::DataApply {
                    namespace: Some(store::SHARED.into()),
                    mutations,
                },
                |reply| match reply {
                    TypedReply::DataApply(report) => Some(report),
                    _ => None,
                },
            )
            .unwrap();
        assert_eq!(json!(report), self.fixture["apply_report"]);
    }
}

impl Plugin for ModelFixture {
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let providers = host
            .call(PluginCommand::GetAgentProviders, |reply| match reply {
                TypedReply::AgentProviders(providers) => Some(providers),
                _ => None,
            })
            .unwrap();
        self.verify_options(&providers);
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::AgentProvidersChanged(providers) => {
                self.verify_options(&providers);
                true
            },
            Event::InputReceived => {
                self.remember_project(host);
                false
            },
            _ => panic!("unexpected fixture event"),
        }
    }
}

#[test]
fn engine_free_builtin_models() {
    static FIXTURE: std::sync::LazyLock<Json> =
        std::sync::LazyLock::new(|| include_str!("fixtures/model-parity.json").parse().unwrap());
    let fixture = &*FIXTURE;
    let snapshots = fixture["snapshots"].as_array().unwrap();
    let actor = Actor {
        id: 4,
        generation: None,
    };
    let providers =
        |input: Json| protocol::decode_typed_reply(&CommandType::GetAgentProviders, input).unwrap();
    let TypedReply::AgentProviders(outer) = providers(json!([fixture["outer_provider"]])) else {
        panic!("expected provider list");
    };
    let assert_outer = || {
        assert_eq!(provider::providers(), outer);
        assert_eq!(options::effort_options("OUTER-ALIAS"), ["outer-effort"]);
        assert_eq!(options::permission_modes("OUTER-ALIAS"), ["outer-mode"]);
    };

    assert_eq!(json!(options::OFFERED), fixture["builtins"]);
    assert_eq!(
        json!({"base": options::DEFAULT_BASE, "worktree_prefix": options::WORKTREE_PREFIX}),
        fixture["defaults"]
    );
    assert_eq!(
        json!(store::project_list_request()),
        fixture["project_request"]
    );
    let owner = store::Owner::new("host-a".into(), "session-a".into());
    assert_eq!(
        json!(store::owned_rows_request("pane", &owner)),
        fixture["owned_request"]
    );

    provider::with_snapshot(&outer, || {
        let mut guest = Harness::start(
            ModelFixture {
                fixture,
                snapshots: snapshots.iter(),
            },
            parent(),
        )
        .unwrap();
        guest
            .expect(
                PluginCommand::GetAgentProviders,
                providers(snapshots[0]["providers"].clone()),
            )
            .unwrap();
        guest
            .load(actor.clone(), Default::default(), false)
            .unwrap();
        assert_outer();
        for snapshot in &snapshots[1..] {
            let TypedReply::AgentProviders(providers) = providers(snapshot["providers"].clone())
            else {
                panic!("expected provider list");
            };
            let result = guest
                .update(actor.clone(), Event::AgentProvidersChanged(providers))
                .unwrap();
            assert!(result.render_requested);
            assert_outer();
        }

        let fetch = || protocol::decode_command(fixture["project_fetch"].clone()).unwrap();
        let rows = |value| protocol::decode_typed_reply(&CommandType::DataFetch, value).unwrap();
        guest
            .expect(fetch(), rows(fixture["project_rows"].clone()))
            .unwrap();
        let apply = json!({"DataApply": {
            "namespace": "shared:yinz", "mutations": fixture["remember"]["Ok"][1]
        }});
        guest
            .expect(
                protocol::decode_command(apply).unwrap(),
                protocol::decode_typed_reply(
                    &CommandType::DataApply,
                    fixture["apply_report"].clone(),
                )
                .unwrap(),
            )
            .unwrap();
        let mut incomplete = fixture["project_rows"].clone();
        incomplete["truncated"] = json!(true);
        incomplete["next_cursor"] = json!(17);
        guest.expect(fetch(), rows(incomplete)).unwrap();

        guest.update(actor.clone(), Event::InputReceived).unwrap();
        guest.update(actor.clone(), Event::InputReceived).unwrap();
        guest.verify().unwrap();
        let commands = guest.commands();
        assert_eq!(commands.len(), 4);
        assert!(commands
            .iter()
            .all(|entry| entry.call.actor == Some(Some(actor.clone()))));

        let mut empty = Harness::start(
            ModelFixture {
                fixture,
                snapshots: snapshots[2..].iter(),
            },
            parent(),
        )
        .unwrap();
        empty
            .expect(
                PluginCommand::GetAgentProviders,
                providers(snapshots[2]["providers"].clone()),
            )
            .unwrap();
        empty
            .load(actor.clone(), Default::default(), false)
            .unwrap();
        empty.verify().unwrap();
        assert_eq!(empty.commands()[0].call.actor, Some(Some(actor.clone())));
        assert_outer();
    });
}
