use super::*;
const EXIT: &str = "yinz:agent-exit";
pub(crate) fn agent_exit(data: &Path) {
    case(data, &[], |s| {
        s.start(json!({}));
        s.load(EXIT, json!({}));
        s.wait("restart agent");
        s.resize(30, 100);
        s.wait("restart agent");
        s.call("reload", json!({"path":EXIT}));
        s.wait("restart agent");
        s.key("Esc");
        s.closed(EXIT);
        s.gone("restart agent");
    });
    let inspect = |files: Value, git: &str, suffix: &str, check: &dyn Fn(&Session, &str)| {
        case(data, &[ReadFiles, RunCommands], |s| {
            let root = s.fixture(files, json!({"git":git}));
            s.start(json!({}));
            s.load(
                EXIT,
                json!({"agent_cwd":format!("{root}{suffix}"),"agent_target":"local"}),
            );
            check(s, &root)
        })
    };
    let git = include_str!("git-fixture.sh");
    for (script, path, msg) in [
        (git, "/repo", "Agent exited."),
        ("exit 128\n", "", "No usable Git worktree"),
    ] {
        inspect(json!({}), script, path, &|s, _| {
            s.wait(msg);
            assert!(!s.screen().contains("Delete worktree"))
        });
    }
    inspect(
        json!({"repo/.yinz/agent-exit.kdl":"agent_exit { unknown \"value\"; }"}),
        git,
        "/topic",
        &|s, _| {
            s.wait("agent_exit: expected default_branch");
            s.wait("Delete worktree & branch and close pane")
        },
    );
    for (markers, remove) in [
        ("", true),
        ("remote unmerged remote-merged", true),
        ("remote", true),
        ("remote unmerged", false),
        ("remote fetch-fails", true),
        ("remote unmerged fetch-fails", false),
        ("remote unmerged remote-merged missing-local", true),
        ("remote unmerged remote-merged trunk", true),
        ("remote remote-merged change-during-fetch", false),
        ("unmerged", false),
        ("dirty-tracked", false),
        ("dirty-untracked", false),
        ("dirty-staged", false),
    ] {
        let mut files = json!({});
        for marker in markers.split_whitespace() {
            files[marker] = "".into();
        }
        inspect(files, git, "/topic", &|s, root| {
            s.wait("Delete: Delete worktree & branch and close pane");
            s.key("Delete");
            s.wait("Delete again");
            if markers.is_empty() {
                s.resize(8, 24);
                s.wait("Deletion disabled");
                s.key("Delete");
                s.resize(30, 100);
                s.wait("Delete again");
                s.wait("commits merged into the local base branch");
            }
            s.key("Delete");
            if !remove {
                if markers.starts_with("remote") {
                    s.wait("Deletion failed")
                } else {
                    s.wait(if markers == "unmerged" {
                        "merged into local main"
                    } else {
                        "uncommitted changes"
                    });
                    assert!(s
                        .screen()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .contains("worktree and branch preserved"))
                }
                s.key("Esc");
            }
            s.closed(EXIT);
            // Pane updates can precede the shell render after dismissing a failure.
            s.view(&["yinz-test>"], &["Deletion failed", "Delete again"]);
            let root = Path::new(root);
            assert_eq!(
                root.join("topic").try_exists().unwrap(),
                !remove,
                "{markers}"
            );
            let status = std::process::Command::new("/usr/bin/git")
                .env_clear()
                .current_dir(root.join("repo"))
                .args(["show-ref", "--verify", "--quiet", "refs/heads/topic"])
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(i32::from(remove)), "{markers}");
            for (flag, file, content) in [
                ("dirty-tracked", "file", "dirty"),
                ("dirty-untracked", "untracked", "dirty"),
                ("dirty-staged", "file", "staged"),
                ("change-during-fetch", "during-fetch", "dirty"),
            ] {
                if markers.contains(flag) {
                    assert_eq!(
                        std::fs::read_to_string(root.join("topic").join(file)).unwrap(),
                        content
                    )
                }
            }
        });
    }
}

fn report(s: &Session, id: &Value, kind: &str, hook: Value) {
    s.call(
        "report",
        json!({"pane":{"Terminal":id},"kind":kind,"hook":hook}),
    );
}

fn claude(s: &Session) -> Value {
    let source = s.focus();
    report(
        s,
        &source["id"],
        "claude",
        json!({"hook_event_name":"SessionStart","session_id":"duplicate-source","source":"startup"}),
    );
    s.until("source agent", || {
        s.terminals()
            .iter()
            .any(|p| p["id"] == source["id"] && p["agent"]["kind"] == "claude")
    });
    source
}

pub(crate) fn agent_policy(data: &Path) {
    let logged = |s: &Session, msg: &str| {
        s.until(msg, || {
            s.call("logs", Value::Null).as_str().unwrap().contains(msg)
        })
    };
    case(data, &[], |s| {
        s.start(json!({"hooks":{"session_start":"yinz:agent-policy"}}));
        logged(s, "hook session_start")
    });
    case(
        data,
        &[RunCommands, ReadApplicationState, ReadCliPipes],
        |s| {
            let home = s.fixture(json!({}), json!({}));
            Session::peer(&home, "history", "observer");
            s.start(json!({
                "hooks":{"agent_start":"yinz:agent-policy","agent_waiting":"yinz:agent-policy","agent_idle":"yinz:agent-policy"},
                "backgroundPlugins":["./plugin.kdl"]}));
            s.until("history ready", || {
                Path::new(&home).join("history-ready").exists()
            });
            let history = || s.pipe(json!({"name":"history","payload":"","plugin":"./plugin.kdl"}));
            let id = &s.focus()["id"];
            let send = |event: &str, mut hook: Value| {
                hook["hook_event_name"] = event.into();
                hook["session_id"] = "agent-policy-session".into();
                report(s, id, "codex", hook)
            };
            send("SessionStart", json!({"source":"startup"}));
            logged(s, "hook agent_start ");
            assert_eq!(history(), json!([]));
            send(
                "PermissionRequest",
                json!({"turn_id":"turn","tool_name":"Bash","tool_input":{"command":"true"}}),
            );
            logged(s, "hook agent_waiting ");
            send("Stop", json!({"turn_id":"turn"}));
            logged(s, "hook agent_idle ");
            let entries = history();
            assert_eq!(entries.as_array().unwrap().len(), 1);
            assert_eq!(
                entries[0]["message"],
                format!("codex in pane {id}: is waiting for you")
            );
            assert_eq!(
                entries[0]["outcome"]["original"]["pane_id"],
                json!({"Terminal":id})
            );
            assert_eq!(entries[0]["outcome"]["suppressed"], false);
            s.action("NewPane;");
            s.until("focus leaves", || {
                s.focused().is_some_and(|p| p["id"] != *id)
            });
            s.key("Alt a");
            s.until("activation", || s.focused().is_some_and(|p| p["id"] == *id));
        },
    );
}

pub(crate) fn context_menu(data: &Path) {
    let menu = |s: &Session, y, x, label: &str| {
        s.until(label, || {
            use yinz_integration_tests::client_screen::HookMenu;
            match HookMenu::read(&s.screen(), &[label]) {
                HookMenu::Ready => return true,
                HookMenu::Fallback => {
                    s.key("Esc");
                    s.gone("Copy");
                },
                HookMenu::Pending => s.mouse("Press", y, x, true, false),
            }
            false
        })
    };
    for fork in [false, true] {
        for detachable in [true, false] {
            case(data, &[RunCommands], |s| {
                s.fixture(json!({}),json!({
                    "bwrap":"exit 1\n",
                    "claude":"echo DUPLICATED AGENT READY\nwhile read -r line; do :; done\n",
                    "codex":"[ \"$*\" = 'app-server daemon start' ] && exit 0\necho FORKED AGENT READY\nwhile read -r line; do :; done\n"
                }));
                s.start(json!({
                    "columns":180,"rows":36,"detachablePanes":detachable,
                    "hooks":{"context_menu":"yinz:context-menu"},
                "backgroundPlugins":[shared("yinz:agent-service")]}));
                let source = claude(s);
                menu(
                    s,
                    number(&source["pane_content_y"]) + 1,
                    number(&source["pane_content_x"]) + 1,
                    "Duplicate agent",
                );
                s.view(&["Duplicate agent", "Fork agent"], &[]);
                s.key("Down");
                if fork {
                    s.key("Down")
                }
                s.key("Enter");
                if fork {
                    s.wait("forking claude");
                    s.keys(&["Tab", "Enter"]);
                    s.wait("FORKED AGENT READY")
                } else {
                    s.wait("DUPLICATED AGENT READY")
                }
                assert!(s.terminals().iter().any(|p| p["id"] == source["id"]));
            })
        }
    }
    case(data, &[], |s| {
        s.start(json!({"hooks":{"context_menu":"yinz:context-menu"}}));
        menu(s, 5, 10, "Close");
        s.keys(&["Down", "Enter"]);
        s.count(2);
        s.key("Esc");
        s.gone("Close")
    });
    case(data, &[], |s| {
        let told = |kind: &str, content: &str| {
            s.until(kind, || {
                let events = s.call("events", Value::Null);
                events.as_array().unwrap().iter().any(|event| {
                    event["type"] == kind && event["event"].as_str().unwrap().contains(content)
                })
            })
        };
        s.start(json!({"hooks":{"context_menu":"yinz:context-menu"}}));
        s.enter("clear; printf 'https://example.%s/a\\n' test");
        s.wait("https://example.test/a");
        let pane = s.focus();
        let (y, x) = (
            number(&pane["pane_content_y"]),
            number(&pane["pane_content_x"]) + 3,
        );
        menu(s, y, x, "Copy URL");
        s.view(&["Copy URL", "Open URL"], &[]);
        s.keys(&["Down", "Enter"]);
        // "https://example.test/a" in the OSC 52 write.
        told("ClientClipboard", "aHR0cHM6Ly9leGFtcGxlLnRlc3QvYQ==");
        s.gone("Copy URL");
        s.mouse("Press", y, x, true, false);
        s.wait("Open URL");
        s.keys(&["Down", "Down", "Enter"]);
        told("ClientOpenUrl", "https://example.test/a");
    });
    case(data, &[RunCommands], |s| {
        s.fixture(
            json!({}),
            json!({"vi":"printf 'EDITOR<%s>\\r\\n' \"$*\"\nIFS= read -r line\n"}),
        );
        s.start(json!({
            "columns":120,"rows":36,
            "hooks":{"context_menu":"yinz:context-menu"},
            "backgroundPlugins":["yinz:link"]}));
        s.enter("cd /usr; clear; printf '%s\\n' bin/env:12");
        s.wait("bin/env:12");
        let pane = s.focus();
        let (y, x) = (
            number(&pane["pane_content_y"]),
            number(&pane["pane_content_x"]) + 3,
        );
        // This is a link only once the plugin has listed the new folder, and an open menu stays as
        // it is. Close one that came too early and ask again.
        s.until("the path's row", || {
            let screen = s.screen();
            if screen.contains("Open bin/env:12") {
                return true;
            }
            if screen.contains("Close pane") {
                s.key("Esc");
                s.gone("Close pane");
            }
            s.mouse("Press", y, x, true, false);
            false
        });
        s.keys(&["Down", "Enter"]);
        s.wait("EDITOR<");
        s.view(&["/usr/bin/env>"], &[]);
    })
}

pub(crate) fn new_agent(data: &Path) {
    let stub = |name: &str| {
        format!(
            r#"[ "$*" = 'app-server daemon start' ] && exit 0
[ "$1" = app-server ] && exit 1
printf '{name} STARTED <%s>\r\n' "$(git branch --show-current 2>/dev/null)"
while IFS= read -r line; do printf '{name} GOT <%s>\r\n' "$line"; done
"#
        )
    };
    let start = |s: &Session| {
        s.fixture(
            json!({}),
            json!({"claude":stub("CLAUDE"),"codex":stub("CODEX")}),
        );
        s.start(json!({"columns":180,"rows":40,
                "backgroundPlugins":[shared("yinz:agent-service")]}));
    };
    let launcher = "yinz:new-agent";
    let title = "Create and switch branch";
    case(data, &[RunCommands], |s| {
        start(s);
        s.load(launcher, json!({}));
        s.wait(title);
        s.keys(&["Tab", "Enter"]);
        s.view(&["<Enter> choose", "Cursor"], &[]);
        s.keys(&["Down", "Enter"]);
        s.view(&["Claude"], &["Cursor", "Codex"]);
        s.key("Esc");
        s.gone(title);
        s.count(1);
        s.resume()
    });
    case(data, &[RunCommands], |s| {
        start(s);
        s.enter("git init -q -b main && git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m first && printf 'REPOSITORY_%s\\n' READY");
        s.wait("REPOSITORY_READY");
        s.load(launcher, json!({}));
        s.wait(title);
        s.keys(&["Tab"; 8]);
        s.key("Enter");
        s.enter("topic");
        s.keys(&["Tab"; 4]);
        s.wait("<Enter> create");
        s.key("Enter");
        s.wait("CODEX STARTED <topic>");
        s.gone(title);
        s.count(2);
        s.enter("to the agent");
        s.wait("CODEX GOT <to the agent>")
    });
    case(data, &[RunCommands], |s| {
        start(s);
        claude(s);
        s.load(launcher, json!({"duplicate_focused":"true"}));
        s.wait("CLAUDE STARTED");
        s.count(2);
        s.closed(launcher);
        s.enter("to the duplicate");
        s.wait("CLAUDE GOT <to the duplicate>")
    });
}
