use super::*;
use crate::state::tests::{pane, report, session, settle, state, tab, Script, FIRST, TERM};
use crate::Observation;
use std::cell::{Cell, RefCell};
use yinz_plugin_protocol::ValidatedProjectMatch;

const FIVE: ElapsedMillis = ElapsedMillis::new(5000);

fn at(id: u32, cwd: &str) -> PaneInfo {
    let mut pane = pane(TerminalId::new(id), "shell", None);
    pane.process.cwd = Some(cwd.into());
    pane
}

fn remote(id: u32, host: &str, cwd: &str) -> PaneInfo {
    let mut pane = at(id, cwd);
    pane.process.host = Some(host.into());
    pane
}

fn providers(ids: &[&str]) -> Vec<ProjectProvider> {
    ids.iter()
        .map(|id| ProjectProvider {
            id: (*id).into(),
            plugin_id: 20,
            generation: 1,
            ..Default::default()
        })
        .collect()
}

fn no_host() -> Script<impl FnMut(&PluginCommand) -> Result<TypedReply>> {
    Script::new(|command| Err(anyhow!("unexpected {command:?}")))
}

/// Claims `/work` for the provider named in the command.
fn validator() -> Script<impl FnMut(&PluginCommand) -> Result<TypedReply>> {
    Script::new(|command| {
        let PluginCommand::ValidateProjectMatch(input) = command else {
            return Err(anyhow!("unexpected {command:?}"));
        };
        assert_eq!(input["generation"], 1);
        assert_eq!(input["cwd"], "/work");
        if input["result"] == json!({"root": "relative"}) {
            return Err(anyhow!("invalid root"));
        }
        Ok(TypedReply::ValidatedProjectMatch(ValidatedProjectMatch {
            root: "/work".into(),
            provider_identity: format!("[{}]", input["provider"]),
            display_name: "Work".into(),
            branch: None,
        }))
    })
}

fn metadata(root: &str, branch: Option<&str>) -> String {
    let branch = branch.map(|name| format!("{name}\n")).unwrap_or_default();
    format!("{root}\n{root}/.git\n{root}/.git\n{branch}")
}

/// The context of each Git command, checking that both halves were started together.
fn git(steps: &[ProbeStep]) -> Vec<BTreeMap<String, String>> {
    let contexts: Vec<_> = steps
        .iter()
        .filter_map(|step| match step {
            ProbeStep::Command(PluginCommand::RunCommand(argv, env, cwd, context, None, None)) => {
                assert!(env.is_empty());
                assert_eq!(cwd.to_str(), context.get("cwd").map(String::as_str));
                let expected = match context["git_probe"].as_str() {
                    METADATA => METADATA_ARGV,
                    _ => CONFIG_ARGV,
                };
                assert_eq!(argv, expected);
                Some(context.clone())
            },
            _ => None,
        })
        .collect();
    for pair in contexts.chunks(2) {
        assert_eq!(pair[0]["git_probe"], METADATA);
        assert_eq!(pair[1]["git_probe"], CONFIG);
        assert_eq!(pair[0]["git_probe_id"], pair[1]["git_probe_id"]);
    }
    contexts
}

fn asked(steps: &[ProbeStep]) -> &Identify {
    match steps {
        [ProbeStep::Identify(request)] => request,
        _ => panic!("expected one provider request, got {steps:?}"),
    }
}

fn finish(
    probes: &mut Probes,
    state: &State,
    contexts: &[BTreeMap<String, String>],
    exit: Option<i32>,
    stdout: &str,
) {
    probes.finish_git(state, exit, stdout.into(), &contexts[0]);
    probes.finish_git(state, Some(1), Vec::new(), &contexts[1]);
}

/// A state whose pane 7 is in `/work`, with that checkout's Git probe already started.
fn probing() -> (State, Probes, Instant, Vec<BTreeMap<String, String>>) {
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    let now = Instant::now();
    let mut probes = Probes::default();
    let contexts = git(&probes.resolve(&state, now));
    assert_eq!(contexts.len(), 2);
    (state, probes, now, contexts)
}

fn known<'a>(probes: &'a Probes, cwd: &str) -> Option<&'a Repository> {
    probes.repositories().get(&Location::local(cwd))
}

#[test]
fn git_results_record_named_detached_unborn_and_plain_folders() {
    for (exit, stdout, checkout, branch) in [
        (0, metadata("/work", Some("topic")), true, Some("topic")),
        (0, metadata("/work", Some("HEAD")), true, None),
        // A checkout without commits prints its identity and then fails on HEAD.
        (128, metadata("/work", Some("HEAD")), true, None),
        (128, String::new(), false, None),
    ] {
        let (state, mut probes, now, contexts) = probing();
        finish(&mut probes, &state, &contexts, Some(exit), &stdout);
        let repository = known(&probes, "/work").unwrap();
        assert_eq!(repository.root, "/work");
        assert_eq!(repository.is_checkout(), checkout);
        assert_eq!(repository.branch.as_deref(), branch);
        assert!(probes.resolve(&state, now).is_empty());
    }
}

#[test]
fn git_halves_join_by_probe_in_either_order_and_only_once() {
    let (state, mut probes, _, contexts) = probing();
    let config = b"remote.origin.url\nssh://git@example.com/work\0".to_vec();
    let mut wrong = contexts[0].clone();
    wrong.insert("git_probe_id".into(), "999".into());
    let stdout = metadata("/work", Some("main"));
    probes.finish_git(&state, Some(0), stdout.clone().into(), &wrong);
    for _ in 0..2 {
        probes.finish_git(&state, Some(0), config.clone(), &contexts[1]);
    }
    assert!(known(&probes, "/work").is_none());
    probes.finish_git(&state, Some(0), stdout.into(), &contexts[0]);
    let repository = known(&probes, "/work").unwrap().clone();
    assert_eq!(
        repository.remote.as_deref(),
        Some("ssh://git@example.com/work")
    );

    finish(&mut probes, &state, &contexts, Some(128), "");
    assert_eq!(known(&probes, "/work"), Some(&repository));
}

#[test]
fn a_failed_probe_keeps_the_known_repository_and_backs_off_thirty_seconds() {
    // No exit code is also how the driver reports a command it could not dispatch.
    let (state, mut probes, now, contexts) = probing();
    finish(&mut probes, &state, &contexts, None, "");
    assert!(known(&probes, "/work").is_none());
    for _ in 0..5 {
        assert!(probes.tick(&state, &mut no_host(), now, FIVE).is_empty());
    }
    let contexts = git(&probes.tick(&state, &mut no_host(), now, FIVE));
    assert_eq!(
        contexts.len(),
        2,
        "retry both Git queries as soon as backoff expires"
    );
    finish(
        &mut probes,
        &state,
        &contexts,
        Some(0),
        &metadata("/work", Some("main")),
    );

    let contexts = git(&probes.refresh(&state, &mut no_host(), now));
    finish(&mut probes, &state, &contexts, None, "");
    assert_eq!(
        known(&probes, "/work").unwrap().branch.as_deref(),
        Some("main")
    );
    assert!(probes.refresh(&state, &mut no_host(), now).is_empty());
}

#[test]
fn providers_run_in_order_and_fall_back_to_git_once() {
    let claim = || Ok(json!({"identity": "work", "root": "/work", "name": "Work"}));
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    for (first, advances) in [
        (claim(), false),
        (Ok(Value::Null), true),
        (Ok(json!(false)), true),
        (Err("provider failed".to_owned()), true),
        (Ok(json!({"root": "relative"})), true),
    ] {
        let start = Instant::now();
        let mut probes = Probes::new(providers(&["first", "second"]));
        let mut host = validator();
        let steps = probes.resolve(&state, start);
        let request = asked(&steps);
        assert_eq!(request.provider.id, "first");
        assert_eq!(request.cwd, "/work");
        assert_eq!(request.timeout, CHAIN_TIMEOUT);
        let now = start + Duration::from_secs(2);
        let id = request.probe;
        let steps = probes.finish_identify(&state, &mut host, || now, id, 0, first);
        if !advances {
            assert!(steps.is_empty());
            let repository = known(&probes, "/work").unwrap();
            assert_eq!(repository.provider_identity.as_deref(), Some("[\"first\"]"));
            assert_eq!(repository.display_name.as_deref(), Some("Work"));
            continue;
        }
        let request = asked(&steps);
        assert_eq!(request.provider.id, "second");
        assert_eq!((request.probe, request.attempt), (id, 1));
        assert_eq!(request.timeout, Duration::from_secs(3));
        let steps = probes.finish_identify(&state, &mut host, || now, id, 1, Ok(Value::Null));
        assert_eq!(git(&steps).len(), 2);
        assert_eq!(steps.len(), 2);
        assert!(known(&probes, "/work").is_none());
    }
}

#[test]
fn the_shared_deadline_ends_the_chain_before_or_during_validation() {
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    let claim = || Ok(json!({"identity": "work"}));
    // The second case arrives in time and is validated too late.
    for (result, arrival, validations) in [
        (Err("timed out".to_owned()), 5000, 0),
        (claim(), 5000, 0),
        (claim(), 4999, 1),
    ] {
        let start = Instant::now();
        let mut probes = Probes::new(providers(&["first", "second"]));
        let id = asked(&probes.resolve(&state, start)).probe;
        let millis = Cell::new(arrival);
        let mut host = Script::new(|_: &PluginCommand| {
            millis.set(5000);
            Ok(TypedReply::ValidatedProjectMatch(ValidatedProjectMatch {
                root: "/work".into(),
                provider_identity: "late".into(),
                display_name: "Late".into(),
                branch: None,
            }))
        });
        let clock = || start + Duration::from_millis(millis.get());
        let steps = probes.finish_identify(&state, &mut host, clock, id, 0, result);
        assert_eq!(host.commands.len(), validations);
        assert_eq!(git(&steps).len(), 2);
        assert!(known(&probes, "/work").is_none());
    }
}

/// Error log lines emitted on the calling thread while `run` runs.
fn errors_logged_during(run: impl FnOnce()) -> Vec<String> {
    thread_local! {
        static CAPTURED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }
    struct Capture;
    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Error
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                CAPTURED.with_borrow_mut(|captured| {
                    if let Some(captured) = captured {
                        captured.push(record.args().to_string());
                    }
                });
            }
        }
        fn flush(&self) {}
    }
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| log::set_logger(&Capture).expect("no other logger in this test binary"));
    CAPTURED.set(Some(Vec::new()));
    run();
    CAPTURED.take().unwrap()
}

#[test]
fn a_provider_error_is_logged_by_name_before_and_after_the_deadline() {
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    // The only provider, the first of two and the last of two.
    for (chain, failing) in [
        (&["only"][..], 0),
        (&["first", "second"][..], 0),
        (&["first", "second"][..], 1),
    ] {
        for arrival in [4999, 5000, 6000] {
            let start = Instant::now();
            let mut probes = Probes::new(providers(chain));
            let id = asked(&probes.resolve(&state, start)).probe;
            let mut host = no_host();
            for declined in 0..failing {
                let next = Ok(Value::Null);
                let steps = probes.finish_identify(&state, &mut host, || start, id, declined, next);
                assert_eq!(asked(&steps).attempt, declined + 1);
            }

            let now = start + Duration::from_millis(arrival);
            let error = Err("RPC timed out".to_owned());
            let mut steps = Vec::new();
            let logged = errors_logged_during(|| {
                steps = probes.finish_identify(&state, &mut host, || now, id, failing, error);
            });
            let has_next = failing + 1 < chain.len();
            let expired = arrival >= 5000;
            let case = format!("{chain:?} {failing} {arrival}: {logged:?}");
            let name = format!("project provider {}\n", chain[failing]);
            assert!(logged[0].contains(&name), "{case}");
            assert!(logged[0].contains("RPC timed out"), "{case}");
            // Providers that were never asked are covered by one more line.
            assert_eq!(logged.len(), 1 + usize::from(has_next && expired), "{case}");
            if has_next && expired {
                assert!(logged[1].contains("chain timed out"), "{case}");
            }
            if has_next && !expired {
                assert_eq!(asked(&steps).attempt, failing + 1);
            } else {
                assert_eq!(git(&steps).len(), 2, "{case}");
            }
            assert!(host.commands.is_empty());
        }
    }
}

#[test]
fn a_repeated_provider_result_never_answers_a_later_request() {
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    let claim = || Ok(json!({"identity": "work"}));
    for first in [
        Ok(Value::Null),
        Err("failed".to_owned()),
        Ok(json!({"root": "relative"})),
    ] {
        let now = Instant::now();
        let mut host = validator();
        let mut probes = Probes::new(providers(&["a", "b"]));
        let id = asked(&probes.resolve(&state, now)).probe;
        probes.finish_identify(&state, &mut host, || now, id, 0, first.clone());
        let validated = host.commands.len();
        for repeated in [first.clone(), claim()] {
            let steps = probes.finish_identify(&state, &mut host, || now, id, 0, repeated);
            assert!(steps.is_empty());
        }
        assert_eq!(host.commands.len(), validated);

        probes.finish_identify(&state, &mut host, || now, id, 1, claim());
        let repository = known(&probes, "/work").unwrap();
        assert_eq!(repository.provider_identity.as_deref(), Some("[\"b\"]"));

        let mut probes = Probes::new(providers(&["a", "b"]));
        let id = asked(&probes.resolve(&state, now)).probe;
        probes.finish_identify(&state, &mut host, || now, id, 0, Ok(Value::Null));
        let steps = probes.finish_identify(&state, &mut host, || now, id, 1, Ok(Value::Null));
        let contexts = git(&steps);
        let validated = host.commands.len();
        for attempt in [0, 1] {
            for repeated in [first.clone(), claim()] {
                let steps =
                    probes.finish_identify(&state, &mut host, || now, id, attempt, repeated);
                assert!(steps.is_empty());
            }
        }
        assert_eq!(host.commands.len(), validated);
        assert!(known(&probes, "/work").is_none());
        finish(&mut probes, &state, &contexts, Some(128), "");
        assert!(!known(&probes, "/work").unwrap().is_checkout());
    }
}

#[test]
fn results_for_a_moved_pane_or_replaced_providers_change_nothing() {
    let now = Instant::now();
    let claim = || Ok(json!({"identity": "old"}));
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    let mut probes = Probes::new(providers(&["first"]));
    let old = asked(&probes.resolve(&state, now)).probe;

    let steps = probes.providers_changed(&state, Vec::new(), now);
    let contexts = git(&steps);
    assert_eq!(contexts.len(), 2);
    let mut host = no_host();
    assert!(probes
        .finish_identify(&state, &mut host, || now, old, 0, claim())
        .is_empty());
    probes.finish_git(
        &state,
        Some(0),
        metadata("/work", None).into(),
        &contexts[0],
    );

    state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/other".into(),
    });
    probes.finish_git(&state, Some(1), Vec::new(), &contexts[1]);
    assert!(probes.repositories().is_empty());

    let mut probes = Probes::new(providers(&["first"]));
    let moved = asked(&probes.resolve(&state, now)).probe;
    state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/work".into(),
    });
    assert!(probes
        .finish_identify(&state, &mut host, || now, moved, 0, claim())
        .is_empty());
    assert!(host.commands.is_empty());
    // The result was consumed, so the old location is asked about again when a pane returns.
    state.observe_event(Observation::Cwd {
        pane: TERM,
        cwd: "/other".into(),
    });
    assert_eq!(asked(&probes.resolve(&state, now)).cwd, "/other");
}

#[test]
fn a_provider_reload_keeps_remote_repositories() {
    let mut state = state();
    settle(
        &mut state,
        vec![at(7, "/work"), remote(8, "builder", "/work")],
    );
    let now = Instant::now();
    let mut probes = Probes::default();
    let contexts = git(&probes.resolve(&state, now));
    let mut host = remote_host(|_| Ok(Some("main")));
    probes.refresh_remote(&state, &mut host);
    let stdout = metadata("/work", Some("topic"));
    finish(&mut probes, &state, &contexts, Some(0), &stdout);
    // The same path on two machines is two checkouts.
    let far = Location::new(Some("builder"), "/work");
    assert_eq!(probes.repositories().len(), 2);
    assert_eq!(probes.repositories()[&far].host.as_deref(), Some("builder"));
    assert_eq!(probes.repositories()[&far].branch.as_deref(), Some("main"));
    assert_eq!(
        known(&probes, "/work").unwrap().branch.as_deref(),
        Some("topic")
    );

    let steps = probes.providers_changed(&state, providers(&["first"]), now);
    assert_eq!(asked(&steps).cwd, "/work");
    assert_eq!(probes.repositories().keys().collect::<Vec<_>>(), [&far]);
}

/// Answers remote probes with a branch, with nothing yet, or with an error.
fn remote_host(
    mut branch: impl FnMut(u32) -> Result<Option<&'static str>>,
) -> Script<impl FnMut(&PluginCommand) -> Result<TypedReply>> {
    Script::new(move |command| {
        let PluginCommand::GetPaneGitProbe {
            pane_id: PaneId::Terminal(id),
            cwd,
            refresh_token: None,
        } = command
        else {
            return Err(anyhow!("unexpected {command:?}"));
        };
        Ok(TypedReply::GitProbe(branch(id.get())?.map(|branch| {
            PaneGitProbe {
                host: "builder".into(),
                cwd: cwd.clone(),
                exit_code: Some(0),
                metadata: metadata(cwd, Some(branch)).into(),
                config: Vec::new(),
            }
        })))
    })
}

fn read(commands: &[PluginCommand]) -> Vec<u32> {
    commands
        .iter()
        .map(|command| match command {
            PluginCommand::GetPaneGitProbe {
                pane_id: PaneId::Terminal(id),
                ..
            } => id.get(),
            _ => panic!("unexpected {command:?}"),
        })
        .collect()
}

#[test]
fn remote_batches_rotate_and_prefer_unknown_checkouts() {
    let mut state = state();
    settle(
        &mut state,
        (10..=16)
            .map(|id| remote(id, "builder", &format!("/work/{id}")))
            .collect(),
    );
    let mut probes = Probes::default();
    assert!(probes.resolve(&state, Instant::now()).is_empty());
    let mut first = true;
    let mut host = remote_host(move |id| match id {
        10 if first => {
            first = false;
            Ok(None)
        },
        11 => Err(anyhow!("the host went away")),
        _ => Ok(Some("main")),
    });
    for expected in [[10, 11, 12, 13], [14, 15, 16, 10], [11, 12, 13, 14]] {
        host.commands.clear();
        probes.refresh_remote(&state, &mut host);
        assert_eq!(read(&host.commands), expected);
    }
    assert_eq!(probes.repositories().len(), 6);
}

#[test]
fn at_most_eight_local_probes_start_together_with_agents_first() {
    let mut state = state();
    let mut panes: Vec<_> = (1..=9).map(|id| at(id, &format!("/work/{id}"))).collect();
    panes[8].process.terminal_command = Some("codex".into());
    panes.push(at(10, "/work/1"));
    settle(&mut state, panes);
    let now = Instant::now();
    let mut probes = Probes::default();
    let contexts = git(&probes.resolve(&state, now));
    assert_eq!(contexts.len(), 16);
    assert_eq!(contexts[0]["cwd"], "/work/9");
    assert_eq!(contexts[2]["cwd"], "/work/1");
    let rest = git(&probes.resolve(&state, now));
    assert_eq!(rest.len(), 2);
    assert_eq!(rest[0]["cwd"], "/work/8");
    assert!(probes.resolve(&state, now).is_empty());
}

/// Panes 1 to `count`, each in its own checkout whose first probe has been answered.
fn many_known(count: u32, now: Instant) -> (State, Probes) {
    let mut state = state();
    let panes = (1..=count).map(|id| at(id, &format!("/work/{id:02}")));
    settle(&mut state, panes.collect());
    let mut probes = Probes::default();
    loop {
        let contexts = git(&probes.resolve(&state, now));
        if contexts.is_empty() {
            break;
        }
        for pair in contexts.chunks(2) {
            let stdout = metadata(&pair[0]["cwd"], Some("main"));
            finish(&mut probes, &state, pair, Some(0), &stdout);
        }
    }
    assert_eq!(probes.repositories().len(), count as usize);
    (state, probes)
}

#[test]
fn each_periodic_refresh_reads_every_checkout_once_and_at_most_eight_together() {
    let now = Instant::now();
    let (state, mut probes) = many_known(20, now);
    for branch in ["topic", "other"] {
        for _ in 0..11 {
            assert!(probes.tick(&state, &mut no_host(), now, FIVE).is_empty());
        }
        let mut running = git(&probes.tick(&state, &mut no_host(), now, FIVE));
        let mut read = Vec::new();
        while !running.is_empty() {
            assert!(running.len() <= 2 * MAX_STARTED, "{} halves", running.len());
            let pair: Vec<_> = running.drain(..2).collect();
            read.push(pair[0]["cwd"].clone());
            let stdout = metadata(&pair[0]["cwd"], Some(branch));
            finish(&mut probes, &state, &pair, Some(0), &stdout);
            // The service resolves after every event.
            running.extend(git(&probes.resolve(&state, now)));
        }
        let expected: Vec<_> = (1..=20).map(|id| format!("/work/{id:02}")).collect();
        assert_eq!(read, expected);
        assert!(probes
            .repositories()
            .values()
            .all(|repository| repository.branch.as_deref() == Some(branch)));
    }
}

#[test]
fn a_refresh_goes_on_past_probes_that_never_answer_and_where_the_last_one_stopped() {
    let now = Instant::now();
    let (state, mut probes) = many_known(20, now);
    let cwds = |steps: &[ProbeStep]| -> Vec<_> {
        let contexts = git(steps);
        contexts
            .chunks(2)
            .map(|pair| pair[0]["cwd"].clone())
            .collect()
    };
    let paths = |ids: std::ops::RangeInclusive<u32>| -> Vec<_> {
        ids.map(|id| format!("/work/{id:02}")).collect()
    };
    let first = probes.refresh(&state, &mut no_host(), now);
    assert_eq!(cwds(&first), paths(1..=8));
    let busy = now + 2 * CHAIN_TIMEOUT - Duration::from_millis(1);
    assert!(probes.resolve(&state, busy).is_empty());

    // One checkout answers, and a second refresh may not put it ahead of those still waiting.
    let stdout = metadata("/work/01", Some("topic"));
    finish(&mut probes, &state, &git(&first)[..2], Some(0), &stdout);
    let next = probes.refresh(&state, &mut no_host(), busy);
    assert_eq!(cwds(&next), paths(9..=9));
    let late = now + 2 * CHAIN_TIMEOUT;
    assert_eq!(cwds(&probes.resolve(&state, late)), paths(10..=16));
    let mut last = paths(17..=20);
    last.extend(paths(1..=1));
    let later = late + 2 * CHAIN_TIMEOUT;
    assert_eq!(cwds(&probes.resolve(&state, later)), last);
}

#[test]
fn a_checkout_waiting_for_its_refresh_is_forgotten_with_its_pane_or_providers() {
    let now = Instant::now();
    let (mut state, mut probes) = many_known(9, now);
    let started = git(&probes.refresh(&state, &mut no_host(), now));
    assert_eq!(started.len(), 16);
    state.observe_event(Observation::Cwd {
        pane: TerminalId::new(9),
        cwd: "/work/01".into(),
    });
    for pair in started.chunks(2) {
        let stdout = metadata(&pair[0]["cwd"], Some("main"));
        finish(&mut probes, &state, pair, Some(0), &stdout);
    }
    assert!(probes.resolve(&state, now).is_empty());

    let (state, mut probes) = many_known(9, now);
    probes.refresh(&state, &mut no_host(), now);
    let mut contexts = git(&probes.providers_changed(&state, Vec::new(), now));
    contexts.extend(git(&probes.resolve(&state, now)));
    assert_eq!(contexts.len(), 18);
    for pair in contexts.chunks(2) {
        let stdout = metadata(&pair[0]["cwd"], Some("main"));
        finish(&mut probes, &state, pair, Some(0), &stdout);
    }
    assert!(probes.resolve(&state, now).is_empty());
}

#[test]
fn an_explicit_refresh_leaves_the_periodic_schedule_and_backoff_alone() {
    let mut state = state();
    settle(&mut state, vec![at(7, "/work"), at(8, "/broken")]);
    let now = Instant::now();
    let mut probes = Probes::default();
    let contexts = git(&probes.resolve(&state, now));
    // Locations follow pane order when neither pane runs an agent.
    let stdout = metadata("/work", Some("main"));
    finish(&mut probes, &state, &contexts[..2], Some(0), &stdout);
    for _ in 0..7 {
        assert!(probes.tick(&state, &mut no_host(), now, FIVE).is_empty());
    }
    finish(&mut probes, &state, &contexts[2..], None, "");

    let refreshed = git(&probes.refresh(&state, &mut no_host(), now));
    assert_eq!(refreshed.len(), 2);
    assert_eq!(
        known(&probes, "/work").unwrap().branch.as_deref(),
        Some("main")
    );
    let stdout = metadata("/work", Some("topic"));
    finish(&mut probes, &state, &refreshed, Some(0), &stdout);
    assert_eq!(
        known(&probes, "/work").unwrap().branch.as_deref(),
        Some("topic")
    );

    // 35 s had passed before the refresh, so the periodic one comes 25 s later and the failed
    // location 5 s after that.
    for _ in 0..4 {
        assert!(probes.tick(&state, &mut no_host(), now, FIVE).is_empty());
    }
    let periodic = git(&probes.tick(&state, &mut no_host(), now, FIVE));
    assert_eq!(
        periodic.len(),
        2,
        "refresh a known checkout after one minute"
    );
    assert_eq!(periodic[0]["cwd"], "/work");
    let retried = git(&probes.tick(&state, &mut no_host(), now, FIVE));
    assert_eq!(retried.len(), 2);
    assert_eq!(retried[0]["cwd"], "/broken");
}

#[test]
fn a_settling_rename_keeps_repositories_and_defers_the_refresh() {
    let db = crate::state::tests::backend();
    let mut state = state();
    let open = report([(0, vec![at(7, "/work"), at(8, "/broken"), at(9, "/slow")])]);
    let tabs = vec![tab(0, FIRST, true)];
    state
        .session_update(Some(session("A", open.clone(), tabs.clone())), None, &db)
        .1
        .unwrap();
    let now = Instant::now();
    let mut probes = Probes::default();
    let contexts = git(&probes.resolve(&state, now));
    let stdout = metadata("/work", Some("main"));
    finish(&mut probes, &state, &contexts[..2], Some(0), &stdout);
    finish(&mut probes, &state, &contexts[2..4], None, "");

    // The new name arrives with a pane report that names a tab nobody has described yet.
    let unmatched = report([(3, vec![at(7, "/work")])]);
    state
        .session_update(Some(session("B", unmatched, tabs.clone())), None, &db)
        .1
        .unwrap();
    assert!(state.snapshot().panes.is_none());
    let mut host = no_host();
    assert!(probes.resolve(&state, now).is_empty());
    assert!(probes.refresh(&state, &mut host, now).is_empty());
    assert!(probes.tick(&state, &mut host, now, FIVE).is_empty());
    probes.publish_locations(&state, &mut host).unwrap();
    assert!(host.commands.is_empty());
    assert!(known(&probes, "/work").is_some());
    let stdout = metadata("/slow", Some("slow"));
    finish(&mut probes, &state, &contexts[4..], Some(0), &stdout);
    assert!(known(&probes, "/slow").is_some());

    state
        .session_update(
            Some(session(
                "B",
                report([(0, vec![at(7, "/work"), at(8, "/broken")])]),
                tabs,
            )),
            None,
            &db,
        )
        .1
        .unwrap();
    let steps = git(&probes.tick(&state, &mut host, now, FIVE));
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["cwd"], "/work");
    assert!(known(&probes, "/slow").is_none());
    assert!(known(&probes, "/work").is_some());
    // Ten of the failed location's thirty seconds have passed.
    for _ in 0..3 {
        assert!(probes.tick(&state, &mut host, now, FIVE).is_empty());
    }
    let retried = git(&probes.tick(&state, &mut host, now, FIVE));
    assert_eq!(retried[0]["cwd"], "/broken");
}

#[test]
fn an_outstanding_provider_request_survives_settling() {
    let mut state = state();
    settle(&mut state, vec![at(7, "/work")]);
    let now = Instant::now();
    let mut probes = Probes::new(providers(&["first"]));
    let id = asked(&probes.resolve(&state, now)).probe;
    state.stage_panes(report([(0, vec![])]));
    let mut host = validator();
    let claim = Ok(json!({"identity": "work"}));
    probes.finish_identify(&state, &mut host, || now, id, 0, claim);
    assert!(known(&probes, "/work").is_some());
    state.settle_tabs(&[tab(0, FIRST, true)]);
    probes.resolve(&state, now);
    assert!(known(&probes, "/work").is_none());
}

#[test]
fn locations_are_published_until_accepted_and_again_after_a_provider_change() {
    let (state, mut probes, now, contexts) = probing();
    let refuse = Cell::new(true);
    let mut host = Script::new(|command: &PluginCommand| {
        assert!(matches!(command, PluginCommand::PublishProjectLocations(_)));
        if refuse.get() {
            return Err(anyhow!("stale generation"));
        }
        Ok(TypedReply::Unit(()))
    });
    let stdout = metadata("/work", Some("main"));
    finish(&mut probes, &state, &contexts, Some(0), &stdout);
    assert!(probes.publish_locations(&state, &mut host).is_err());
    refuse.set(false);
    for _ in 0..2 {
        probes.publish_locations(&state, &mut host).unwrap();
    }
    assert_eq!(host.commands.len(), 2);
    let PluginCommand::PublishProjectLocations(sent) = &host.commands[1] else {
        unreachable!();
    };
    assert_eq!(sent["providers"], json!([]));
    assert_eq!(sent["locations"]["/work"]["branch"], "main");

    probes.providers_changed(&state, Vec::new(), now);
    probes.publish_locations(&state, &mut host).unwrap();
    assert_eq!(host.commands.len(), 3);
}

#[test]
fn same_checkout_rerun_rejects_old_git_results_and_starts_only_one_pair() {
    let (mut state, mut probes, now, old) = probing();
    let mut p = at(7, "/work");
    p.process.process_serial = Some(1);
    settle(&mut state, vec![p]);
    probes.replaced(&state, TERM);
    let fresh = git(&probes.resolve(&state, now));
    assert_eq!(fresh.len(), 2);
    assert!(probes.resolve(&state, now).is_empty());
    finish(
        &mut probes,
        &state,
        &old,
        Some(0),
        &metadata("/work", Some("old")),
    );
    assert!(known(&probes, "/work").is_none());
    finish(
        &mut probes,
        &state,
        &fresh,
        Some(0),
        &metadata("/work", Some("new")),
    );
    assert_eq!(
        known(&probes, "/work").unwrap().branch.as_deref(),
        Some("new")
    );
}
