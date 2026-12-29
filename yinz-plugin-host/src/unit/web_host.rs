use super::*;
fn host() -> (WebHost, SiteHandle) {
    let site = SiteHandle::default();
    let host = WebHost::new(Some(site.clone()));
    host.set_target(Some(PluginId::new(1)));
    (host, site)
}
fn register(host: &WebHost, generation: u64) -> Arc<Mutex<WebPending>> {
    let pending = Arc::default();
    host.register(
        PluginId::new(1),
        generation,
        Arc::clone(&pending),
        Arc::default(),
    );
    pending
}
#[test]
fn generation_ownership_retirement_and_nested_prefixes() {
    let (host, site) = host();
    let pending = register(&host, 1);
    register(&host, 2);
    let file = crate::web_assets::freeze(b"page".to_vec(), "text/plain; charset=utf-8");
    host.publish_assets(PluginId::new(1), 1, "/static/".into(), BTreeMap::new())
        .unwrap();
    host.publish_assets(
        PluginId::new(1),
        1,
        "/static/vendor/".into(),
        BTreeMap::new(),
    )
    .unwrap();
    assert!(host
        .publish_page(PluginId::new(1), 2, "/".into(), file.clone())
        .is_err());
    assert!(host
        .publish_page(PluginId::new(1), 1, "/static/x".into(), file.clone())
        .is_err());
    let snapshot = site.current().unwrap();
    let (slot, mut receiver) = ReplySlot::new();
    let clone = slot.clone();
    pending.lock().unwrap().insert(7, slot);
    host.retire(1);
    assert!(matches!(
        receiver.try_recv().unwrap(),
        WebReply::Unavailable {
            retry_after_s: 5,
            ..
        }
    ));
    assert!(clone.is_closed());
    host.publish_page(PluginId::new(1), 2, "/".into(), file)
        .unwrap();
    host.retire(1);
    assert_eq!(site.current().unwrap().generation, 2);
    assert_eq!(snapshot.assets.len(), 2);
}
#[test]
fn paths_limits_and_atomic_collision_failures() {
    let (host, site) = host();
    register(&host, 1);
    let file = crate::web_assets::freeze(vec![], "text/plain; charset=utf-8");
    for path in [
        "/api", "/api/x", "/../x", "/x//y", "/a/./b", "/UPPER", "//host",
    ] {
        assert!(
            host.publish_page(PluginId::new(1), 1, path.into(), file.clone())
                .is_err(),
            "{path}"
        );
    }
    host.publish_page(PluginId::new(1), 1, "/static/page".into(), file.clone())
        .unwrap();
    let previous = site.current().unwrap();
    assert!(host
        .publish_assets(PluginId::new(1), 1, "/static/".into(), BTreeMap::new())
        .is_err());
    assert!(Arc::ptr_eq(&previous, &site.current().unwrap()));
    for i in 0..15 {
        host.publish_page(PluginId::new(1), 1, format!("/p{i}"), file.clone())
            .unwrap();
    }
    assert!(host
        .publish_page(PluginId::new(1), 1, "/overflow".into(), file.clone())
        .is_err());
    host.publish_page(PluginId::new(1), 1, "/p0".into(), file)
        .unwrap();
}

#[test]
fn admission_caps_sweeps_duplicates_and_rejects_retired_generations() {
    let (host, _) = host();
    let pending = register(&host, 1);
    let mut receivers = Vec::new();
    for id in 0..64 {
        let (slot, receiver) = ReplySlot::new();
        host.admit(PluginId::new(1), 1, &[], None, id, slot)
            .unwrap();
        receivers.push(receiver);
    }
    let (overflow, _) = ReplySlot::new();
    assert!(matches!(
        host.admit(PluginId::new(1), 1, &[], None, 65, overflow),
        Err(WebReply::Unavailable {
            retry_after_s: 2,
            ..
        })
    ));
    drop(receivers.remove(0));
    let (duplicate, receiver) = ReplySlot::new();
    assert!(host
        .admit(PluginId::new(1), 1, &[], None, 1, duplicate)
        .is_err());
    drop(receiver);
    let (replacement, receiver) = ReplySlot::new();
    host.admit(PluginId::new(1), 1, &[], None, 65, replacement)
        .unwrap();
    assert_eq!(pending.lock().unwrap().len(), 64);
    host.retire(1);
    assert!(receiver.blocking_recv().is_ok());
    let (stale, _) = ReplySlot::new();
    assert!(host
        .admit(PluginId::new(1), 1, &[], None, 0, stale)
        .is_err());
}

#[test]
fn publication_boundaries_and_reverse_nested_prefix_order() {
    let (host, _) = host();
    register(&host, 1);
    for prefix in ["/static/vendor/", "/static/", "/other/", "/fourth/"] {
        host.publish_assets(PluginId::new(1), 1, prefix.into(), BTreeMap::new())
            .unwrap();
    }
    assert!(host
        .publish_assets(PluginId::new(1), 1, "/fifth/".into(), BTreeMap::new())
        .is_err());
    host.publish_assets(PluginId::new(1), 1, "/static/".into(), BTreeMap::new())
        .unwrap();
    for prefix in ["/api/", "/a/../", "/a//", "/no-trailing", "/a.b/"] {
        assert!(host
            .publish_assets(PluginId::new(1), 1, prefix.into(), BTreeMap::new())
            .is_err());
    }
    let page = crate::web_assets::freeze(vec![0; 512 * 1024], "text/plain; charset=utf-8");
    host.publish_page(PluginId::new(1), 1, "/".into(), page)
        .unwrap();
    let page = crate::web_assets::freeze(vec![0; 512 * 1024 + 1], "text/plain; charset=utf-8");
    assert!(host
        .publish_page(PluginId::new(1), 1, "/".into(), page)
        .is_err());
}

#[test]
fn dropped_executor_delivery_resolves_even_with_an_extra_slot_clone() {
    let (slot, mut receiver) = ReplySlot::new();
    let guard = QueuedReply::new(slot.clone());
    drop(guard);
    assert!(matches!(
        receiver.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
    assert!(slot.is_closed());
}

#[test]
fn web_startup_retirement_refreshes_only_selected_loss_and_preserves_terminal_states() {
    use yinz_types::web::{ApplicationFailure as Failure, ApplicationPhase as Phase};
    let (host, site) = host();
    let id = PluginId::new(1);
    host.configure(&yinz_bus::web::WebPluginParams {
        plugin: yinz_types::input::layout::RunPluginOrAlias::RunPlugin(Default::default()),
        site: site.clone(),
        application: Default::default(),
    });
    host.begin_load(id, 1);
    register(&host, 10);
    register(&host, 11);
    let file = crate::web_assets::freeze(b"complete".to_vec(), "text/plain; charset=utf-8");
    host.publish_page(id, 10, "/".into(), file.clone()).unwrap();
    host.loaded(id, 10);
    host.retire(11);
    assert!(host.status().unwrap().ready());
    host.failed(id, Some(1), Some(11), Failure::Initialization);
    assert!(host.status().unwrap().ready());
    host.retire(10);
    assert!(site.current().is_none());
    assert_eq!(host.status().unwrap().phase, Phase::Retrying);
    host.reset(id);
    host.begin_load(id, 2);
    register(&host, 12);
    host.publish_page(id, 12, "/".into(), file.clone()).unwrap();
    host.loaded(id, 12);
    host.retire(10);
    host.failed(id, Some(1), Some(10), Failure::Initialization);
    assert!(host.status().unwrap().ready());
    assert_eq!(site.current().unwrap().generation, 12);
    // A genuine selected failure still consumes the normal bounded recovery path.
    host.failed(id, Some(2), Some(12), Failure::Initialization);
    assert_eq!(host.status().unwrap().phase, Phase::Retrying);
    host.stop(id);
    host.retire_plugin(id);
    assert_eq!(host.status().unwrap().phase, Phase::Stopped);
}

#[test]
fn web_startup_permission_generation_load_and_retirement_guards() {
    use std::collections::HashSet;
    use yinz_types::web::{ApplicationFailure as Failure, ApplicationPhase as Phase};
    let (host, site) = host();
    let id = PluginId::new(1);
    host.configure(&yinz_bus::web::WebPluginParams {
        plugin: yinz_types::input::layout::RunPluginOrAlias::RunPlugin(Default::default()),
        site: site.clone(),
        application: Default::default(),
    });
    host.begin_load(id, 1);
    register(&host, 10);
    register(&host, 11);
    host.publish_page(
        id,
        10,
        "/".into(),
        crate::web_assets::freeze(b"selected".to_vec(), "text/plain; charset=utf-8"),
    )
    .unwrap();
    host.loaded(id, 10);
    let before = host.status().unwrap();
    host.permissions_pending(id, 1, &HashSet::from([11]));
    host.permission_denied(id, 1, 11);
    assert_eq!(host.status().unwrap(), before);
    host.permissions_pending(id, 1, &HashSet::from([10]));
    assert_eq!(host.status().unwrap().phase, Phase::PermissionBlocked);
    host.paused(true);
    assert_eq!(host.status().unwrap().phase, Phase::Paused);
    host.paused(false);
    assert_eq!(host.status().unwrap().phase, Phase::PermissionBlocked);
    host.retire(10);
    assert_ne!(host.status().unwrap().phase, Phase::PermissionBlocked);
    host.reset(id);
    host.begin_load(id, 2);
    host.publish_page(
        id,
        11,
        "/".into(),
        crate::web_assets::freeze(b"replacement".to_vec(), "text/plain; charset=utf-8"),
    )
    .unwrap();
    host.loaded(id, 11);
    let replacement = host.status().unwrap();
    host.permissions_pending(id, 1, &HashSet::from([11]));
    host.permission_denied(id, 1, 11);
    host.permissions_pending(id, 2, &HashSet::from([10]));
    host.permission_denied(id, 2, 10);
    assert_eq!(host.status().unwrap(), replacement);
    host.permissions_pending(id, 2, &HashSet::from([11]));
    host.paused(true);
    host.permission_denied(id, 2, 11);
    // Another selected request can still be queued when a coalesced denial is delivered.
    host.permissions_pending(id, 2, &HashSet::from([11]));
    host.paused(false);
    assert_eq!(host.status().unwrap().phase, Phase::Failed);
    assert_eq!(
        host.status().unwrap().failure,
        Some(Failure::PermissionDenied)
    );
    assert_eq!(
        host.pulse(std::time::Instant::now() + std::time::Duration::from_secs(120)),
        crate::web_startup::Action::None
    );
    host.stop(id);
    host.permissions_pending(id, 2, &HashSet::from([11]));
    assert_eq!(host.status().unwrap().phase, Phase::Stopped);
    assert_eq!(site.current().unwrap().generation, 11);
}

const APP: PluginId = PluginId::new(1);
const LAB: PluginId = PluginId::new(2);
const RIVAL: PluginId = PluginId::new(3);

fn section_params(site: &SiteHandle) -> yinz_bus::web::WebPluginParams {
    use yinz_types::input::layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias};
    yinz_bus::web::WebPluginParams {
        plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("web")),
            ..Default::default()
        }),
        site: site.clone(),
        application: Default::default(),
    }
}
fn page() -> StaticFile {
    crate::web_assets::freeze(b"page".to_vec(), "text/plain; charset=utf-8")
}
/// The builtin app, ready as generation 1, and two section plugins as generations 2 and 3.
fn section_host() -> (WebHost, SiteHandle) {
    let (host, site) = host();
    host.configure(&section_params(&site));
    assert!(host.sections_active());
    host.begin_load(APP, 1);
    register(&host, 1);
    host.publish_page(APP, 1, "/".into(), page()).unwrap();
    host.loaded(APP, 1);
    for (plugin, generation) in [(LAB, 2), (RIVAL, 3)] {
        instance(&host, plugin, generation);
    }
    (host, site)
}
fn instance(host: &WebHost, plugin: PluginId, generation: u64) -> Arc<AtomicBool> {
    let unavailable = Arc::<AtomicBool>::default();
    host.register(plugin, generation, Default::default(), unavailable.clone());
    unavailable
}
fn claim(host: &WebHost, plugin: PluginId, generation: u64, id: &str) -> Result<()> {
    let request = SectionRequest::new(id.into(), format!("{id} label"), "js/main.js".into())?;
    let files = [("js/main.js".to_owned(), page())].into();
    host.register_section(plugin, generation, request, files)
}
fn route(host: &WebHost, id: &str) -> Option<(PluginId, u64)> {
    host.owner(&["api", "plugins", id, "x"].map(str::to_owned))
}
fn listed(host: &WebHost) -> Vec<String> {
    let sections = host.sections(APP, 1).unwrap();
    sections.into_iter().map(|section| section.id).collect()
}

#[test]
fn web_section_fields_follow_the_frontend_rules() {
    let valid = |id: &str, label: &str, module: &str| {
        SectionRequest::new(id.into(), label.into(), module.into()).is_ok()
    };
    for id in ["a", "lab-2", &"a".repeat(32)] {
        assert!(valid(id, "Lab", "main.js"), "{id}");
    }
    for id in [
        "",
        "2lab",
        "-lab",
        "Lab",
        "la_b",
        "lab/x",
        "é",
        &"a".repeat(33),
    ] {
        assert!(!valid(id, "Lab", "main.js"), "{id}");
    }
    for label in ["é", " Lab ", &"é".repeat(32), "<b>"] {
        assert!(valid("lab", label, "main.js"), "{label}");
    }
    for label in [
        "",
        "  ",
        "\u{feff}\u{a0}",
        "a\nb",
        "a\u{85}",
        "a\u{7f}",
        &"é".repeat(33),
    ] {
        assert!(!valid("lab", label, "main.js"), "{label:?}");
    }
    for module in ["main.js", "js/Main_1.min~.js", "-.js"] {
        assert!(valid("lab", "Lab", module), "{module}");
    }
    for module in [
        "",
        ".js",
        "main.mjs",
        "main.css",
        "/main.js",
        "../main.js",
        "js//main.js",
        "js/.hidden.js",
        "a b.js",
        "main.js?x",
        "a%2fb.js",
        "é.js",
    ] {
        assert!(!valid("lab", "Lab", module), "{module}");
    }
    // The limit covers the whole URL, as the frontend measures it.
    let room = 256 - "/static/plugins/lab/".len() - ".js".len();
    assert!(valid("lab", "Lab", &format!("{}.js", "a".repeat(room))));
    assert!(!valid(
        "lab",
        "Lab",
        &format!("{}.js", "a".repeat(room + 1))
    ));
}

#[test]
fn web_section_ids_belong_to_the_first_plugin_and_refusals_change_nothing() {
    let (host, site) = section_host();
    claim(&host, LAB, 2, "lab").unwrap();
    claim(&host, RIVAL, 3, "rival").unwrap();
    let before = site.current().unwrap();
    let error = claim(&host, RIVAL, 3, "lab").unwrap_err();
    assert!(error.to_string().contains("belongs to another plugin"));
    let missing = SectionRequest::new("lab".into(), "Lab".into(), "missing.js".into()).unwrap();
    assert!(host
        .register_section(LAB, 2, missing, Default::default())
        .is_err());
    // An unknown generation, another plugin's generation and a worker never registered.
    for (plugin, generation) in [(LAB, 9), (LAB, 3)] {
        assert!(claim(&host, plugin, generation, "lab").is_err());
    }
    assert!(Arc::ptr_eq(&before, &site.current().unwrap()));
    assert_eq!((before.plugin_id, before.generation), (Some(APP), 1));
    assert_eq!(listed(&host), ["lab", "rival"]);

    let previous = host.sections(APP, 1).unwrap();
    let renamed = SectionRequest::new("lab".into(), "Renamed".into(), "new.js".into()).unwrap();
    host.register_section(LAB, 2, renamed, [("new.js".to_owned(), page())].into())
        .unwrap();
    let sections = host.sections(APP, 1).unwrap();
    assert_eq!(sections[0].id, "lab");
    assert_eq!(sections[0].label, "Renamed");
    assert_eq!(sections[0].module, "/static/plugins/lab/new.js");
    assert_ne!(sections[0].registration, previous[0].registration);
    assert_eq!(sections[1], previous[1]);
    let current = site.current().unwrap();
    assert!(current.lookup("/static/plugins/lab/new.js").is_some());
    assert!(current.lookup("/static/plugins/lab/js/main.js").is_none());

    for n in 3..=MAX_SECTIONS {
        claim(&host, LAB, 2, &format!("more-{n}")).unwrap();
    }
    assert!(claim(&host, RIVAL, 3, "ninth").is_err());
    claim(&host, LAB, 2, "lab").unwrap();
    host.release_sections(LAB);
    claim(&host, RIVAL, 3, "ninth").unwrap();
    assert_eq!(listed(&host), ["rival", "ninth"]);
}

#[test]
fn web_section_routes_reach_only_their_plugin() {
    let (host, _) = section_host();
    claim(&host, LAB, 2, "lab").unwrap();
    let owner = |path: &[&str]| {
        let segments: Vec<_> = path.iter().map(|&part| part.to_owned()).collect();
        host.owner(&segments)
    };
    assert_eq!(owner(&["api", "plugins", "lab"]), Some((LAB, 2)));
    assert_eq!(owner(&["api", "plugins", "lab", "a", "b"]), Some((LAB, 2)));
    for app in [
        &["api", "agents"][..],
        &["api", "plugins"],
        &["api", "plugins", "other"],
        &["api", "plugins", "lab/x"],
        &["api", "lab"],
        &["plugins", "lab"],
        &[],
    ] {
        assert_eq!(owner(app), Some((APP, 1)), "{app:?}");
    }
    let admit = |plugin, generation, path: [&str; 3]| {
        let (slot, _receiver) = ReplySlot::new();
        host.admit(plugin, generation, &path.map(str::to_owned), None, 1, slot)
            .is_ok()
    };
    let (section, standard) = (["api", "plugins", "lab"], ["api", "agent", "history"]);
    assert!(admit(LAB, 2, section));
    assert!(admit(APP, 1, standard));
    assert!(!admit(APP, 1, section));
    assert!(!admit(RIVAL, 3, section));
    assert!(!admit(LAB, 2, standard));
    // The section plugin still cannot publish, or read the sections.
    assert!(host.publish_page(LAB, 2, "/x".into(), page()).is_err());
    assert!(host.sections(LAB, 2).is_err());
}

#[test]
fn web_section_inspector_admission_requires_the_same_registration() {
    let (host, _) = section_host();
    let segments = ["api", "plugins", "lab", "issues", "1"].map(str::to_owned);
    let admit = |plugin, generation, registration| {
        let (slot, _receiver) = ReplySlot::new();
        host.admit(plugin, generation, &segments, registration, 1, slot)
            .is_ok()
    };
    claim(&host, LAB, 2, "lab").unwrap();
    let original = host.sections(APP, 1).unwrap();
    let expected = Some(original[0].registration.as_str());
    assert!(admit(LAB, 2, expected));
    // Even the same running instance can publish a different section at this path.
    claim(&host, LAB, 2, "lab").unwrap();
    assert!(!admit(LAB, 2, expected));
    host.release_sections(LAB);
    assert!(!admit(APP, 1, expected));
    assert!(admit(APP, 1, None));
    claim(&host, RIVAL, 3, "lab").unwrap();
    assert!(!admit(RIVAL, 3, expected));
    assert!(admit(RIVAL, 3, None));
}

#[test]
fn web_section_reload_reserves_ids_until_the_replacement_finishes() {
    let (host, site) = section_host();
    for id in ["lab", "old"] {
        claim(&host, LAB, 2, id).unwrap();
    }
    let ticket = host.retire_for_reload(LAB);
    // The retired instance's last callback reports that it is loaded, and may register again.
    host.loaded(LAB, 2);
    assert!(claim(&host, LAB, 2, "lab").is_err());
    for id in ["lab", "old"] {
        assert!(claim(&host, RIVAL, 3, id).is_err());
        assert_eq!(route(&host, id), None);
    }
    assert!(site.current().unwrap().section_assets.is_empty());
    assert!(host.status().unwrap().ready());
    // The app keeps listing them, so a page opened now can say that they are unavailable.
    assert_eq!(listed(&host), ["lab", "old"]);

    instance(&host, LAB, 4);
    claim(&host, LAB, 4, "lab").unwrap();
    assert_eq!(route(&host, "lab"), Some((LAB, 4)));
    // A late retirement of the old generation leaves the replacement's section alone.
    host.retire(2);
    host.finish_section_reload(LAB, ticket);
    assert_eq!(listed(&host), ["lab"]);
    claim(&host, RIVAL, 3, "old").unwrap();
    assert_eq!(route(&host, "old"), Some((RIVAL, 3)));
}

#[test]
fn web_section_overlapping_failed_and_unloaded_reloads_release_only_their_own_ids() {
    let (host, _) = section_host();
    claim(&host, LAB, 2, "lab").unwrap();
    let first = host.retire_for_reload(LAB);
    let second = host.retire_for_reload(LAB);
    host.finish_section_reload(LAB, first);
    assert!(claim(&host, RIVAL, 3, "lab").is_err());
    // Nothing finishes a failed reload, so the ID stays reserved until the next one.
    let third = host.retire_for_reload(LAB);
    host.finish_section_reload(LAB, second);
    host.finish_section_reload(RIVAL, third);
    assert_eq!(route(&host, "lab"), None);
    host.release_sections(LAB);
    claim(&host, RIVAL, 3, "lab").unwrap();
    host.finish_section_reload(LAB, third);
    assert_eq!(route(&host, "lab"), Some((RIVAL, 3)));
}

#[test]
fn web_section_of_an_unavailable_instance_is_listed_but_not_routed() {
    let (host, site) = section_host();
    let unavailable = instance(&host, LAB, 4);
    claim(&host, LAB, 4, "lab").unwrap();
    let sections = host.sections(APP, 1).unwrap();
    unavailable.store(true, Ordering::Release);
    assert_eq!(route(&host, "lab"), None);
    assert!(claim(&host, LAB, 4, "lab").is_err());
    // A crash retires the instance and keeps the ID, its label and its module address.
    host.retire(4);
    assert_eq!(route(&host, "lab"), None);
    assert!(site.current().unwrap().section_assets.is_empty());
    assert!(claim(&host, RIVAL, 3, "lab").is_err());
    assert_eq!(host.sections(APP, 1).unwrap(), sections);
    host.release_sections(LAB);
    assert_eq!(listed(&host), [""; 0]);
}

#[test]
fn web_section_assets_never_publish_the_app_and_outlive_its_reload() {
    let (host, site) = section_host();
    claim(&host, LAB, 2, "lab").unwrap();
    let asset = "/static/plugins/lab/js/main.js";
    assert!(site.current().unwrap().lookup(asset).is_some());
    host.reset(APP);
    host.retire_plugin(APP);
    assert!(site.current().is_none());
    host.begin_load(APP, 2);
    register(&host, 5);
    // An app that has published only an empty prefix is not ready, whatever sections serve.
    host.publish_assets(APP, 5, "/static/".into(), BTreeMap::new())
        .unwrap();
    host.loaded(APP, 5);
    assert!(site.current().unwrap().lookup(asset).is_some());
    assert!(!host.status().unwrap().ready());
    // Section prefixes also leave the app its own four.
    for prefix in ["/b/", "/c/", "/d/"] {
        host.publish_assets(APP, 5, prefix.into(), BTreeMap::new())
            .unwrap();
    }
    host.publish_page(APP, 5, "/".into(), page()).unwrap();
    assert!(host.status().unwrap().ready());
    let current = site.current().unwrap();
    assert_eq!((current.generation, current.plugin_id), (5, Some(APP)));
    assert!(current.lookup(asset).is_some());
}

#[test]
fn web_section_changes_are_announced_once_to_a_loaded_app() {
    let (host, _) = section_host();
    assert_eq!(host.sections(APP, 1).unwrap(), []);
    assert_eq!(host.take_section_notice(), None);
    claim(&host, LAB, 2, "lab").unwrap();
    claim(&host, LAB, 2, "more").unwrap();
    assert_eq!(host.take_section_notice(), Some(APP));
    assert_eq!(host.take_section_notice(), None, "once for each revision");
    assert_eq!(listed(&host), ["lab", "more"]);
    assert_eq!(host.take_section_notice(), None);
    // A plugin that stops running leaves its sections listed.
    host.retire(2);
    assert_eq!(host.take_section_notice(), None);
    assert_eq!(listed(&host), ["lab", "more"]);
    // Releasing them changes the list, although they were not live.
    host.release_sections(LAB);
    assert_eq!(host.take_section_notice(), Some(APP));
    assert_eq!(listed(&host), [""; 0]);
    host.release_sections(LAB);
    assert_eq!(host.take_section_notice(), None);
    // A replacement app reads the sections as it loads.
    host.retire_plugin(APP);
    assert_eq!(host.take_section_notice(), None);
    register(&host, 5);
    assert_eq!(host.take_section_notice(), None);
    assert_eq!(host.sections(APP, 5).unwrap(), []);
    host.loaded(APP, 5);
    assert_eq!(host.take_section_notice(), None);
    claim(&host, RIVAL, 3, "rival").unwrap();
    assert_eq!(host.take_section_notice(), Some(APP));
}

#[test]
fn web_section_registry_is_active_only_for_the_builtin_app() {
    use yinz_types::input::layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias};
    assert!(!WebHost::new(None).sections_active());
    for location in [
        RunPluginLocation::File("/custom/plugin.kdl".into()),
        RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("webby")),
    ] {
        let (host, site) = host();
        host.configure(&yinz_bus::web::WebPluginParams {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
                location,
                ..Default::default()
            }),
            ..section_params(&site)
        });
        assert!(!host.sections_active());
        register(&host, 1);
        assert_eq!(route(&host, "lab"), Some((APP, 1)));
    }
}

fn mapping(section: &str, id: &str) -> yinz_types::data::WebAgentCard {
    serde_json::from_value(serde_json::json!({
        "id":id, "key":"swamp.issue", "section":section, "badge":true,
        "label":[{"prefix":"#","field":"id"}], "link":{"page":"issues","field":"id"}
    }))
    .unwrap()
}

#[test]
fn web_agent_cards_follow_section_ownership_and_live_grants_even_for_shared_keys() {
    use yinz_types::data::PermissionType::{ReadApplicationState, RunCommands};
    let (host, _) = section_host();
    let cards = || {
        host.agent_cards(APP, Some(1))
            .into_iter()
            .map(|card| card.mapping)
            .collect::<Vec<_>>()
    };
    assert!(cards().is_empty());
    claim(&host, LAB, 2, "lab").unwrap();
    claim(&host, RIVAL, 3, "other").unwrap();
    let grants = Arc::new(Mutex::new(Some([RunCommands, ReadApplicationState].into())));
    let mut lab = mapping("lab", "issue");
    lab.inspector_label = Some("Lab".into());
    let mut other = mapping("other", "issue");
    other.inspector_label = Some("Other".into());
    assert!(host
        .register_agent_card(RIVAL, 3, lab.clone(), None)
        .is_err());
    host.register_agent_card(RIVAL, 3, other.clone(), Some(grants.clone()))
        .unwrap();
    host.register_agent_card(LAB, 2, lab.clone(), None).unwrap();
    let second = mapping("lab", "another");
    host.register_agent_card(LAB, 2, second.clone(), None)
        .unwrap();
    let mut updated = lab.clone();
    updated.badge = false;
    host.register_agent_card(LAB, 2, updated.clone(), None)
        .unwrap();
    assert_eq!(cards(), [updated.clone(), second.clone(), other.clone()]);
    assert!(host.agent_cards(APP, Some(7)).is_empty());
    assert!(host.agent_cards(RIVAL, Some(3)).is_empty());
    *grants.lock().unwrap() = Some([RunCommands].into());
    assert_eq!(cards(), [updated, second]);
    *grants.lock().unwrap() = Some([RunCommands, ReadApplicationState].into());
    let (active, directory) = host.agent_card_snapshot(APP, Some(1), true);
    let ticket = host.retire_for_reload(LAB);
    let (retired, reserved) = host.agent_card_snapshot(APP, Some(1), true);
    assert_eq!(directory, reserved);
    assert_eq!(retired, [active[2].clone()]);
    assert_eq!(cards(), std::slice::from_ref(&other));
    instance(&host, LAB, 4);
    assert!(host.register_agent_card(LAB, 4, lab.clone(), None).is_err());
    claim(&host, LAB, 4, "lab").unwrap();
    host.finish_section_reload(LAB, ticket);
    assert_eq!(cards(), std::slice::from_ref(&other));
    assert!(host.register_agent_card(LAB, 2, lab.clone(), None).is_err());
    host.register_agent_card(LAB, 4, lab.clone(), None).unwrap();
    assert_eq!(cards(), [lab, other.clone()]);
    host.release_sections(LAB);
    assert_eq!(cards(), [other]);
    host.retire(3);
    assert!(cards().is_empty());
}

#[test]
fn web_agent_card_limits_and_invalid_replacements_are_atomic() {
    let (host, _) = section_host();
    claim(&host, LAB, 2, "lab").unwrap();
    claim(&host, RIVAL, 3, "other").unwrap();
    for (plugin, generation, section) in [(LAB, 2, "lab"), (RIVAL, 3, "other")] {
        for i in 0..4 {
            let mut card = mapping(section, &i.to_string());
            card.key = format!("{section}.{i}");
            host.register_agent_card(plugin, generation, card, None)
                .unwrap();
        }
        assert!(host
            .register_agent_card(plugin, generation, mapping(section, "extra"), None)
            .is_err());
    }
    let before = host.agent_cards(APP, Some(1));
    assert_eq!(before.len(), 8);
    let third = PluginId::new(4);
    instance(&host, third, 4);
    claim(&host, third, 4, "third").unwrap();
    assert!(host
        .register_agent_card(third, 4, mapping("third", "extra"), None)
        .is_err());
    for bad in 0..14 {
        let mut card = mapping("lab", "0");
        match bad {
            0 => card.label.clear(),
            1 => card.label = vec![card.label[0].clone(); 5],
            2 => card.label[0].prefix = "\n".into(),
            3 => card.key = "bad".into(),
            4 => card.link.as_mut().unwrap().page = "../other".into(),
            5 => card.id = "x".repeat(33),
            6 => card.label[0].field.clear(),
            10 => card.inspector_label = Some(" ".into()),
            11 => card.inspector_label = Some("bad\nlabel".into()),
            12 => card.inspector_label = Some("x".repeat(33)),
            13 => {
                card.link = None;
                card.inspector_label = Some("Lab".into());
            },
            _ => {
                card.link = None;
                card.timeline = Some(yinz_types::data::WebAgentTimeline {
                    action: None,
                    run_link: bad == 7,
                    event_field: (bad == 8).then(|| "bad.key".into()),
                });
            },
        }
        assert!(host.register_agent_card(LAB, 2, card, None).is_err());
    }
    assert_eq!(host.agent_cards(APP, Some(1)), before);
}

#[test]
fn web_section_action_requires_current_mapping_owner_and_both_live_grants() {
    use yinz_types::data::PermissionType::{ReadApplicationState, RunCommands};
    let (host, _) = section_host();
    claim(&host, LAB, 2, "lab").unwrap();
    let mut card = mapping("lab", "issue");
    card.action = Some(yinz_types::data::WebCardAction {
        id: "inspect".into(),
        label: "Check issue".into(),
    });
    let grants = Arc::new(Mutex::new(Some([RunCommands, ReadApplicationState].into())));
    let register = |card| host.register_agent_card(LAB, 2, card, Some(grants.clone()));
    let current = || host.action_card(LAB, 2, "lab", "issue");
    register(card.clone()).unwrap();
    let initial = current().unwrap();
    assert!(host.action_card(RIVAL, 3, "lab", "issue").is_none());
    assert!(host.action_card(LAB, 2, "other", "issue").is_none());
    for (id, label) in [("bad/id", "Action"), ("x", " "), ("x", "bad\nlabel")] {
        let mut invalid = card.clone();
        invalid.action = Some(yinz_types::data::WebCardAction {
            id: id.into(),
            label: label.into(),
        });
        assert!(register(invalid).is_err());
        assert_eq!(current().as_ref(), Some(&initial));
    }
    register(card).unwrap();
    let replacement = current().unwrap();
    assert_eq!(replacement.registration, initial.registration);
    assert_ne!(replacement.revision, initial.revision);
    for grant in [RunCommands, ReadApplicationState] {
        *grants.lock().unwrap() = Some([grant].into());
        assert!(current().is_none());
    }
    *grants.lock().unwrap() = Some([RunCommands, ReadApplicationState].into());
    host.retire_for_reload(LAB);
    assert!(current().is_none());
}
