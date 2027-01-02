//! Executable for manifest host and opt-in protocol conformance tests.
#![forbid(unsafe_code)]

mod clients;
mod commands;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod delivery;
mod external;
mod finder;
mod network;
mod notifications;
mod observers;
mod peers;
mod sections;
mod services;
mod site;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod native {
    use std::{
        env,
        io::{self, Read, Write},
        os::{
            fd::{AsFd, AsRawFd},
            unix::net::UnixStream,
        },
        process::{Child, Command},
        sync::mpsc,
        time::Duration,
    };
    use yinz_plugin_sdk::{
        json, run,
        types::data::EventType,
        types::pick::{PickKind, PickOptions},
        Actor, Capabilities, Error, Event, Frame, Host, Job, PermissionType, Plugin,
        PluginCommand as C, TaskId, Worker, Workers,
    };
    struct CallbackCheck;
    impl Plugin for CallbackCheck {
        fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
            h.command(C::Subscribe([EventType::InputReceived].into()))
                .unwrap();
            let ids = h.get_plugin_ids().unwrap();
            assert_eq!(ids.client_id.get(), h.actor().id);
            assert_eq!(ids.plugin_id.get(), h.context().plugin.id);
            let raw = h.call_raw(C::GetPluginIds).unwrap();
            assert_eq!(raw, json!(ids));
            assert_eq!(
                raw.get("session_incarnation").is_some(),
                ids.session_incarnation.is_some()
            );
            assert_eq!(h.raw_json(json!("GetPluginIds")).unwrap(), raw);
            for reply in [
                h.command(C::GetFocusedPaneInfo).map(drop),
                h.call_raw(C::GetDisconnectTargets).map(drop),
                h.raw_json(json!("GetSessionList")).map(drop),
                h.command(C::GetPluginIdsForUrl("plugin".into())).map(drop),
                h.call_raw(C::GetPluginIdsForUrl("plugin".into())).map(drop),
                h.raw_json(json!({"GetPluginIdsForUrl":"plugin"})).map(drop),
            ] {
                assert!(
                    matches!(reply, Err(Error::Host(reason)) if reason.contains("ReadApplicationState"))
                );
            }
            for invalid in [
                json!("Unknown"),
                json!({"Subscribe":["TabUpdate","Unknown"]}),
            ] {
                assert!(matches!(h.raw_json(invalid), Err(Error::Host(_))));
            }
            assert!(matches!(h.command(C::GetYinzVersion).unwrap(),
                yinz_plugin_sdk::TypedReply::String(version) if !version.is_empty()));
            h.log(if ids.session_incarnation.is_some() {
                "bundled"
            } else {
                "external"
            });
        }
    }

    struct ActionCheck;
    impl Plugin for ActionCheck {
        fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
            use yinz_plugin_sdk::{
                types::{
                    data::{ExpectedBindings, InputMode, RebindOutcome},
                    input::actions::Action,
                },
                TypedReply,
            };
            let Event::ModeUpdate(mode) = event else {
                panic!("expected mode")
            };
            assert_eq!(mode.mode, InputMode::Locked);
            assert_eq!(
                mode.keybinds[0].1[0].1,
                [Action::Copy, Action::NoOp, Action::Quit]
            );
            let rebind = C::RebindKeysGuarded {
                keys_to_rebind: vec![(mode.mode, "Ctrl x".parse().unwrap(), vec![Action::Copy])],
                keys_to_unbind: vec![],
                write_config_to_disk: false,
                expected: Box::new(ExpectedBindings::from(&mode)),
            };
            assert_eq!(
                h.command(rebind.clone()).unwrap(),
                TypedReply::Rebind(RebindOutcome::Conflict {
                    reason: "mode changed".into()
                })
            );
            let conflict = json!({"Conflict":{"reason":"mode changed"}});
            assert_eq!(h.call_raw(rebind.clone()).unwrap(), conflict);
            assert_eq!(h.raw_json(json!(rebind)).unwrap(), conflict);
            assert!(h
                .raw_json(json!({"RunAction":[{"SkipConfirm":{"action":"Future"}},{}]}))
                .is_err());
            h.command(C::RunAction(
                Action::SearchInput {
                    input: vec![0, 255, 128],
                },
                Default::default(),
            ))
            .unwrap();
            assert_eq!(
                h.raw_json(json!("GetLayoutDir")).unwrap(),
                json!("/layouts")
            );
            h.log("guarded callbacks complete");
            false
        }
    }

    struct Manifest;
    struct Echo;
    impl Plugin for Manifest {
        fn register_workers(workers: &mut Workers) -> Result<(), Error> {
            workers.register("echo", || Echo)
        }
        fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
            h.command(C::Subscribe(
                [EventType::ConfigWasWrittenToDisk, EventType::CustomMessage].into(),
            ))
            .unwrap();
        }
        fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
            match event {
                Event::ConfigWasWrittenToDisk => {
                    h.command(C::Subscribe([EventType::TabUpdate].into()))
                        .unwrap();
                    h.post_worker("echo", "reverse", "rust").unwrap();
                },
                Event::TabUpdate(_) => h.log(&format!(
                    "SDK parent received tabs for client {}",
                    h.actor().id
                )),
                Event::CustomMessage(name, payload) if name == "answer" && payload == "tsur" => h
                    .log(&format!(
                        "SDK parent received tsur for client {} generation {}",
                        h.actor().id,
                        h.context().plugin.generation
                    )),
                _ => {},
            }
            false
        }
    }
    impl Worker for Echo {
        fn message(&mut self, name: &str, payload: &str, h: &mut Host<'_>) -> Result<Job, Error> {
            if name == "native" {
                let actor = h.actor().clone();
                return h
                    .run_command(request(), move |h, result| {
                        assert_eq!(h.actor(), &actor);
                        assert_eq!(result.exit_code, Some(-7));
                        assert_eq!(result.stdout.len(), 5 << 20);
                        assert!(result.stdout.iter().all(|b| *b == 255));
                        assert_eq!(result.stderr, [0, 128, 255]);
                        h.post_plugin("received", "native")
                    })
                    .map(Job::Pending);
            }
            if name == "run" {
                return h
                    .run_command(request(), |h, result| {
                        assert_eq!(result.exit_code, Some(2));
                        assert!(result.stdout.is_empty());
                        h.post_plugin("failed", &String::from_utf8(result.stderr).unwrap())
                    })
                    .map(Job::Pending);
            }
            if name == "next" {
                h.post_plugin("next", payload)?;
                return Ok(Job::Complete);
            }
            assert_eq!(name, "reverse");
            // All four attempts must fail locally before this client's timer
            // and reply can proceed with the parent's registration intact.
            for result in [
                h.command(C::Subscribe([EventType::Timer].into())).map(drop),
                h.command(C::Unsubscribe([EventType::Timer].into()))
                    .map(drop),
                h.raw_json(json!({"Subscribe": ["Timer"]})).map(drop),
                h.raw_json(json!({"Unsubscribe": ["Timer"]})).map(drop),
            ] {
                assert!(matches!(result, Err(Error::Local(reason))
                    if reason.contains("parent") && reason.contains("generation-tagged replies")));
            }
            let answer = payload.chars().rev().collect::<String>();
            h.sleep(Duration::ZERO, move |h| h.post_plugin("answer", &answer))
                .map(Job::Pending)
        }
    }

    struct Fixture<'a> {
        mode: String,
        clients: Vec<Actor>,
        child: &'a mut Option<Child>,
        slots: [i32; 2],
    }
    impl Plugin for Fixture<'_> {
        const CAPABILITIES: Capabilities = Capabilities {
            render: true,
            ..Capabilities::NONE
        };
        fn update(&mut self, _: Event, h: &mut Host<'_>) -> bool {
            if self.mode == "wait" {
                let (_hold, rx) = mpsc::channel::<()>();
                io::stderr().write_all(b"waiting!").unwrap();
                io::stderr().flush().unwrap();
                let _ = rx.recv_timeout(Duration::from_secs(35));
                panic!("fixture lifetime expired");
            }
            if self.mode == "inherited" {
                assert!(self.child.is_none());
                *self.child = Some(
                    Command::new(env::current_exe().unwrap())
                        .arg("helper")
                        .args(self.slots.map(|n| n.to_string()))
                        .spawn()
                        .unwrap(),
                );
            }
            let ids = h.get_plugin_ids().unwrap();
            assert_eq!(ids.plugin_id.get(), h.context().plugin.id);
            assert_eq!(ids.client_id.get(), h.actor().id);
            assert_eq!(ids.max_session_name_bytes, Some(81));
            self.clients.push(h.actor().clone());
            if matches!(self.mode.as_str(), "stdout" | "panic") {
                print!("first ");
                println!("line");
                io::stdout().write_all(b"direct ").unwrap();
                h.output().write_all(&vec![b'x'; 256 * 1024]).unwrap();
                h.log("diagnostic");
                eprintln!("separate");
                print!(" tail");
                assert_ne!(self.mode, "panic", "after callback");
            }
            true
        }
        fn render(&mut self, rows: usize, columns: usize, h: &mut Host<'_>) -> String {
            assert_eq!((rows, columns), (3, 4));
            if self.clients.contains(h.actor()) {
                "settled".into()
            } else {
                "absent".into()
            }
        }
        fn retire_client(&mut self, a: Actor) {
            self.clients.retain(|c| c != &a)
        }
    }
    impl Drop for Fixture<'_> {
        fn drop(&mut self) {
            if self.mode == "setup" {
                println!("destructor")
            }
        }
    }

    #[derive(Default)]
    struct Drain(Vec<TaskId>);
    impl Plugin for Drain {
        fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
            match event {
                Event::InputReceived => {
                    let actor = h.actor().clone();
                    self.0.push(
                        h.run_command(request(), move |h, result| {
                            assert_eq!(h.actor(), &actor);
                            assert_eq!(result.stdout, [actor.id as u8, 0, 255]);
                            assert_eq!(result.stderr, [128]);
                            print!("callback/{}", actor.id);
                            Ok(())
                        })
                        .unwrap(),
                    );
                },
                Event::RunCommandResult(..) => print!("update/{}/", h.actor().id),
                _ => panic!("unexpected drain event"),
            }
            false
        }
        fn unload(&mut self, h: &mut Host<'_>) {
            assert_eq!(self.0.len(), 2);
            for id in self.0.drain(..) {
                h.await_unload(id).unwrap();
            }
        }
    }

    struct Deferred<'a> {
        frame: &'a mut String,
        picker: Option<TaskId>,
        command: Option<TaskId>,
    }
    struct Marker(&'static str);
    impl Drop for Marker {
        fn drop(&mut self) {
            print!("{}", self.0);
        }
    }
    fn request() -> C {
        C::RunCommand(
            vec!["inert".into()],
            Default::default(),
            "/".into(),
            Default::default(),
            None,
            None,
        )
    }
    fn write(h: &mut Host<'_>, n: u8) -> Result<(), Error> {
        h.command(C::Write(vec![n]))?;
        Ok(())
    }
    impl Plugin for Deferred<'_> {
        const CAPABILITIES: Capabilities = Capabilities {
            render: true,
            ..Capabilities::NONE
        };
        fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
            match event {
                Event::CustomMessage(tag, value) => match tag.as_str() {
                    "large-context" => {
                        // A typed result can return this context even though
                        // a compact JSON failure would exceed the opaque limit.
                        let context = "x".repeat((4 << 20) - 64);
                        let result = h.raw_json(
                            json!({"RunCommand":[["inert"],{},"/",{"k":context},null,null]}),
                        );
                        result.unwrap();
                    },
                    "render" | "refresh" | "command-result" => {
                        *self.frame = value;
                        if tag == "refresh" {
                            h.request_render();
                        } else {
                            return true;
                        }
                    },
                    "run" => {
                        let label = value.parse::<u8>().unwrap();
                        h.run_command(request(), move |h, result| {
                            assert_eq!(result.stdout, [255]);
                            write(h, label)?;
                            h.defer(move |h| write(h, label + 10))?;
                            Ok(())
                        })
                        .unwrap();
                    },
                    "permissions" => {
                        for _ in 0..4 {
                            h.wait_for_permissions(
                                vec![PermissionType::ReadApplicationState],
                                |h, result| {
                                    print!("{result:?}");
                                    write(h, 20)
                                },
                            )
                            .unwrap();
                        }
                    },
                    "permission" => {
                        h.wait_for_permissions(
                            vec![PermissionType::ReadApplicationState],
                            move |h, result| {
                                assert_eq!(result, Ok(yinz_plugin_sdk::PermissionStatus::Granted));
                                h.command(C::CliPipeOutput("permission".into(), value))?;
                                Ok(())
                            },
                        )
                        .unwrap();
                    },
                    "sleep" => {
                        h.sleep(Duration::ZERO, |h| write(h, 30)).unwrap();
                    },
                    "fail" => {
                        h.defer(|_| Err(Error::Local("once".into()))).unwrap();
                    },
                    "pick" => {
                        let marker = Marker("drop-pick");
                        self.picker = Some(
                            h.pick(
                                PickOptions {
                                    kind: PickKind::File,
                                    roots: None,
                                    extensions: None,
                                    hidden: None,
                                    timeout_ms: None,
                                },
                                move |_, _| {
                                    print!("invoked-picker");
                                    drop(marker);
                                    Ok(())
                                },
                            )
                            .unwrap(),
                        );
                    },
                    "cleanup" => {
                        let marker = Marker("drop-command");
                        self.command = Some(
                            h.run_command(request(), move |h, _| {
                                print!("command/");
                                drop(marker);
                                write(h, 40)
                            })
                            .unwrap(),
                        );
                    },
                    _ => panic!("unexpected message"),
                },
                Event::RunCommandResult(..) | Event::WebRequestResult(..) => {
                    print!("update/");
                    return true;
                },
                Event::Timer(_) => print!("timer"),
                Event::PermissionRequestResult(_) => print!("ordinary"),
                _ => panic!("unexpected event"),
            }
            false
        }
        fn permission_result(&mut self, _: yinz_plugin_sdk::Permission, _: &mut Host<'_>) {
            print!("private/");
        }
        fn render_frame(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> Frame {
            let text = self.frame.clone();
            print!("render/{text}");
            match text.as_str() {
                "near-limit-command" => Frame::Pending(
                    h.run_command(
                        C::RunCommand(
                            vec!["/usr/bin/true".into()],
                            Default::default(),
                            "/".into(),
                            [("k".into(), "x".repeat((4 << 20) - 135))].into(),
                            None,
                            None,
                        ),
                        |h, result| {
                            assert_eq!(result.exit_code, Some(0));
                            h.finish_frame("done")
                        },
                    )
                    .unwrap(),
                ),
                "now" | "over" => Frame::Pending(h.defer(move |h| h.finish_frame(text)).unwrap()),
                "X" | "Y" => Frame::Pending(
                    h.run_command(request(), move |h, _| h.finish_frame(text))
                        .unwrap(),
                ),
                "web" => Frame::Pending(
                    h.web_request(
                        C::WebRequest(
                            "https://example.invalid".into(),
                            yinz_plugin_sdk::types::data::HttpVerb::Get,
                            Default::default(),
                            vec![],
                            Default::default(),
                            None,
                            None,
                        ),
                        |h, result| {
                            let frame = if result.status == 400 {
                                assert!(result.headers.is_empty());
                                String::from_utf8(result.body).unwrap()
                            } else {
                                assert_eq!(result.status, 200);
                                assert_eq!(result.headers["header"], "value");
                                format!("received {} bytes", result.body.len())
                            };
                            h.finish_frame(frame)
                        },
                    )
                    .unwrap(),
                ),
                _ => Frame::Ready(text),
            }
        }
        fn unload(&mut self, h: &mut Host<'_>) {
            assert!(
                matches!(h.await_unload(self.picker.unwrap()),Err(Error::Local(message)) if message.contains("picker"))
            );
            h.await_unload(self.command.unwrap()).unwrap();
            print!("marked");
        }
    }

    fn helper() -> io::Result<()> {
        // Only an open descriptor has an entry, such as stdin.
        let descriptors = std::path::Path::new(if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        });
        assert!(descriptors.join("0").symlink_metadata().is_ok());
        for slot in env::args().skip(2) {
            assert!(descriptors.join(slot).symlink_metadata().is_err());
        }
        assert_eq!(io::stdin().read(&mut [0])?, 0);
        io::stdout().write_all(b"from child")?;
        io::stdout().flush()?;
        let mut barrier = UnixStream::connect(env::var_os("SDK_BARRIER").unwrap())?;
        barrier.set_read_timeout(Some(Duration::from_secs(30)))?;
        barrier.write_all(b"R")?;
        let mut release = [0];
        barrier.read_exact(&mut release)?;
        assert_eq!(release, *b"X");
        Ok(())
    }
    pub fn main() -> Result<(), Box<dyn std::error::Error>> {
        match env::args().nth(1).as_deref() {
            Some("delivery") => return Ok(run(super::delivery::Recorder::default())?),
            Some("batch") => return Ok(run(super::observers::Batch::default())?),
            Some("reentry") => return Ok(run(super::observers::Reentry::default())?),
            Some("permission-observer") => {
                return Ok(run(super::observers::Permission::default())?)
            },
            Some("agent-harness") => return Ok(run(super::external::Agent::default())?),
            Some(
                mode @ ("site"
                | "sections"
                | "annotations"
                | "publisher"
                | "custom"
                | "unpublished"
                | "unpublishable"
                | "permission-peer"
                | "permission-selected"),
            ) => {
                return Ok(run(super::site::Site {
                    mode: mode.into(),
                    pending: Default::default(),
                })?)
            },
            Some(mode @ ("web-section" | "web-section-failed" | "web-section-none")) => {
                let mut peer = super::sections::Sections::default();
                peer.fail = mode == "web-section-failed";
                peer.without = mode == "web-section-none";
                return Ok(run(peer)?);
            },
            Some("observer") => return Ok(run(super::notifications::Observer::default())?),
            Some("policy") => return Ok(run(super::notifications::Policy::default())?),
            #[cfg(feature = "ui")]
            Some("image") => return Ok(run(super::clients::Image::<false>::default())?),
            #[cfg(feature = "ui")]
            Some("once") => return Ok(run(super::clients::Image::<true>::default())?),
            Some("zone") => return Ok(run(super::clients::Zone::<true>::default())?),
            Some("timezone") => return Ok(run(super::clients::Zone::<false>::default())?),
            Some(host @ ("alpha" | "beta")) => {
                return Ok(run(super::clients::Rerun {
                    host: host.into(),
                    ..Default::default()
                })?)
            },
            Some("held-picker") => return Ok(run(super::finder::ExitPicker::default())?),
            Some("failed-picker") => return Ok(run(super::finder::FailedPicker)?),
            Some("palette-version") => {
                return Ok(run(super::finder::Version(env::args().nth(2).unwrap()))?)
            },
            Some("picker") => return Ok(run(super::finder::Picker::<false>::default())?),
            Some("focused") => return Ok(run(super::finder::Picker::<true>::default())?),
            Some("reader") => return Ok(run(super::finder::Reader::default())?),
            Some("query") => return Ok(run(super::finder::Query::default())?),
            Some("background") => return Ok(run(super::finder::Background::default())?),
            Some(version @ ("original" | "replacement")) => {
                return Ok(run(super::clients::Shared(version.into()))?)
            },
            Some("probe") => return Ok(run(super::peers::Probe::default())?),
            Some("guard") => return Ok(run(super::peers::Guard(false))?),
            Some("close-guard") => return Ok(run(super::peers::CloseGuard(false))?),
            Some("guarded-closer") => return Ok(run(super::peers::GuardedCloser(false))?),
            Some("watch") => return Ok(run(super::peers::Watch("before departure".into()))?),
            Some("pipe-pane") => return Ok(run(super::peers::PipePane::default())?),
            Some("network") => return Ok(run(super::network::Network::default())?),
            Some("save-then-launch") => return Ok(run(super::network::SaveThenLaunch)?),
            Some("redraw") => return Ok(run(super::clients::Redraw::default())?),
            Some("failed") => return Err("notification policy failed to start".into()),
            Some("unresponsive") => return Ok(run(super::notifications::Policy(0, true))?),
            Some("named-command") => return Ok(run(super::peers::NamedCommand::default())?),
            Some("default-key") => return Ok(run(super::peers::DefaultKey)?),
            Some("owner") => return Ok(run(super::peers::Owner::default())?),
            Some("menu-publisher") => return Ok(run(super::clients::MenuPublisher::default())?),
            Some("key-action") => return Ok(run(super::clients::KeyAction::default())?),
            Some("samplebot" | "late") => return Ok(run(super::clients::ProviderPane::default())?),
            Some("tab-child") => return Ok(run(super::clients::TabChild::default())?),
            Some("subscriptions" | "both" | "startup-keys") => {
                return Ok(run(super::peers::Subscriber(env::args().nth(1).unwrap()))?)
            },
            Some("registrations") => return Ok(run(super::peers::Registrations)?),
            Some("scratch" | "poison") => return Ok(run(super::peers::Scratch::<false>)?),
            Some("saver") => return Ok(run(super::peers::Saver::default())?),
            Some("blocked-close" | "scratch-pane") => {
                return Ok(run(super::peers::Scratch::<true>)?)
            },
            Some("size" | "ordered") => return Ok(run(super::peers::Size::default())?),
            Some("events" | "bindings" | "mode" | "theme") => {
                return Ok(run(super::peers::Events::default())?)
            },
            Some("storage") => return Ok(run(super::peers::Storage::default())?),
            Some("pane-events") => return Ok(run(super::peers::Subscriber("PaneUpdate".into()))?),
            Some("ready" | "cwd") => return Ok(run(super::peers::Ready::default())?),
            Some("keys") => return Ok(run(super::peers::Subscriber("InitialKeybinds".into()))?),
            Some("reports") => {
                return Ok(run(super::peers::Subscriber("PaneRenderReport".into()))?)
            },
            Some("placed") => return Ok(run(super::peers::Placement::<true>)?),
            Some("paneless") => return Ok(run(super::peers::Placement::<false>)?),
            Some("load-error") => return Ok(run(super::peers::Marker("fail:failed load".into()))?),
            Some("idle") => return Ok(run(super::peers::Marker("idle".into()))?),
            Some("web-restart") => return Ok(run(super::peers::WebRestart)?),
            Some("marker") => return Ok(run(super::peers::Marker(env::args().nth(2).unwrap()))?),
            Some(
                mode @ ("peer-failure" | "hold" | "owned" | "crash" | "claims" | "layout-import"),
            ) => return Ok(run(super::peers::BridgeProbe(mode.into()))?),
            Some("hook-pane") => return Ok(run(super::peers::TabReporter::<true>("hook".into()))?),
            Some("exit-hook") => {
                return Ok(run(super::peers::TabReporter::<false>(String::new()))?)
            },
            Some("report-tab") => {
                return Ok(run(super::peers::TabReporter::<true>(
                    env::args().nth(2).unwrap(),
                ))?)
            },
            Some("actor-batch" | "actor-pipe") => {
                return Ok(run(super::peers::ActorProbe::default())?)
            },
            Some("recipient") => {
                return Ok(run(super::peers::Recipient::<false>(
                    env::args().nth(2).unwrap_or_default(),
                ))?)
            },
            Some("declared") => {
                return Ok(run(super::peers::Recipient::<true>(
                    env::args().nth(2).unwrap_or_default(),
                ))?)
            },
            Some("layout-writer") => return Ok(run(super::commands::LayoutWriter::default())?),
            Some("commands") => return Ok(run(super::commands::Commands::default())?),
            Some(kind @ ("fixture-agent" | "secondary-agent")) => {
                return Ok(run(super::observers::Provider {
                    kind: kind.to_owned(),
                    saw_secondary: false,
                })?)
            },
            Some("caller") => return Ok(run(super::peers::Caller::default())?),
            Some("service") => return Ok(run(super::peers::Service)?),
            Some("agents") => return Ok(run(super::external::Agents::default())?),
            Some("transport") => {
                let mut peer = super::external::Transport::default();
                peer.page = env::args().nth(2);
                return Ok(run(peer)?);
            },
            _ => {},
        }
        // Bound the life of this single-use executable, even if the host never ends it.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(45));
            std::process::abort();
        });
        let mode = env::args().nth(1).unwrap();
        if mode == "service-check" {
            return Ok(run(super::services::Services::default())?);
        }
        if mode == "action-check" {
            return Ok(run(ActionCheck)?);
        }
        if mode == "callback-check" {
            return Ok(run(CallbackCheck)?);
        }
        if mode == "drain" {
            return Ok(run(Drain::default())?);
        }
        if mode == "manifest-sdk" {
            return Ok(run(Manifest)?);
        }
        if mode == "deferred" {
            let mut frame = String::from("now");
            run(Deferred {
                frame: &mut frame,
                picker: None,
                command: None,
            })?;
            return Ok(());
        }
        if mode == "helper" {
            return Ok(helper()?);
        }
        // Probe exactly the two lowest free slots the SDK's first two
        // try_clone_to_owned calls will use. Close both before handoff.
        let slots = if mode == "inherited" {
            let a = io::stdin().as_fd().try_clone_to_owned()?;
            let b = io::stdout().as_fd().try_clone_to_owned()?;
            [a.as_raw_fd(), b.as_raw_fd()]
        } else {
            [0, 0]
        };
        let mut child = None;
        let result = run(Fixture {
            mode,
            clients: vec![],
            child: &mut child,
            slots,
        });
        if let Some(mut child) = child {
            assert!(child.wait()?.success());
        }
        result?;
        Ok(())
    }
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    native::main()
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    panic!("SDK conformance requires Linux or macOS")
}
