use super::*;
pub(crate) fn shared_test(data: &Path) {
    case(data, &[], |s| {
        s.start(json!({"columns":160,"rows":40}));
        s.load("yinz:shared-test", json!({}));
        s.wait("your presses: 0");
        s.key("x");
        s.view(&["your presses: 1", "total: 1"], &[])
    })
}

pub(crate) fn quit_confirmation(data: &Path) {
    case(data, &[], |s| {
        s.start(json!({}));
        s.load(
            "yinz:quit-confirmation",
            json!({"reason":"last_pane","notice":"Agent still running"}),
        );
        s.view(
            &["That was the last pane. Quit Yinz?", "Agent still running"],
            &[],
        );
        s.until("buttons", || {
            s.screen()
                .lines()
                .any(|l| l.contains("Cancel") && l.contains("Quit"))
        });
        s.key("Enter");
        s.closed("yinz:quit-confirmation");
        s.resume()
    })
}

pub(crate) fn multiple_select(data: &Path) {
    case(data, &[], |s| {
        s.start(json!({"rows":30,"columns":120}));
        let title = "Multiple Pane Select";
        let group = "GROUP ACTIONS (1 SELECTED PANE)";
        let hint = "<ESC> - cancel, <TAB> - move";
        s.key("Alt p");
        s.view(&[group, "<p> Toggle", "<Shift p> Follow Focus"], &[]);
        for (i, x) in [4, 72, 4].into_iter().enumerate() {
            if i > 0 {
                s.key("Tab")
            }
            s.until("title position", || {
                s.screen().lines().any(|l| {
                    l.split_once(title)
                        .is_some_and(|(a, _)| a.chars().count() == x)
                })
            })
        }
        s.mode("Locked");
        s.view(&[hint], &["Follow Focus", "> Toggle"]);
        s.mode("Normal");
        s.wait("<Shift p> Follow Focus");
        s.resize(16, 44);
        s.view(&["<p> Toggle", hint], &["Follow Focus"]);
        s.key("Esc");
        s.gone(title);
        s.key("Alt p");
        s.wait(group);
        s.key("Esc");
        s.gone(title);
        s.resume()
    })
}

fn rename(s: &Session, name: &str) {
    s.mode("Tab");
    s.key("r");
    s.text(name);
    s.mode("Normal")
}

fn bars(s: &Session, url: &str, n: usize) {
    s.until(url, || {
        let panes = s.panes();
        let bars: Vec<_> = panes.iter().filter(|p| p["plugin_url"] == url).collect();
        bars.len() == n
            && bars
                .iter()
                .all(|p| p["is_selectable"] == false && p["is_floating"] == false)
    })
}

pub(crate) fn status_bar(data: &Path) {
    case(data, &[], |s| {
        s.start(json!({"columns":400}));
        s.load("yinz:status-bar", json!({}));
        s.wait("LOCK");
        bars(s, "yinz:status-bar", 1);
        s.mode("Pane");
        s.wait("Fullscreen");
        s.mode("Normal");
        s.view(&["LOCK"], &["Fullscreen"]);
        s.count(1)
    })
}

pub(crate) fn tab_bar(data: &Path) {
    case(data, &[], |s| {
        let bar = "yinz:tab-bar";
        s.start(json!({"columns":240}));
        s.load(bar, json!({}));
        bars(s, bar, 1);
        rename(s, "first-tab");
        s.wait("first-tab");
        s.action("NewTab;");
        s.count(2);
        rename(s, "second-tab");
        s.action("GoToPreviousTab;");
        s.view(&["first-tab", "second-tab"], &["Default"]);
        s.mode("Tab");
        s.key("g");
        s.count(3);
        s.load(bar, json!({}));
        bars(s, bar, 2);
        rename(s, "grouped-tab");
        s.view(&["Default", "grouped-tab"], &["first-tab", "second-tab"]);
        s.key("Alt Shift h");
        s.view(&["Default", "first-tab", "second-tab"], &["grouped-tab"]);
        bars(s, bar, 2)
    })
}

pub(crate) fn compact_bar(data: &Path) {
    case(data, &[], |s| {
        let bar = "yinz:compact-bar";
        let load = |n| {
            s.load(bar, json!({"tooltip":"Ctrl y"}));
            bars(s, bar, n)
        };
        let help = |tab: &str, title: &str, id: Option<u64>| {
            let mut found = None;
            s.until(&format!("help {title} on tab {tab}"), || {
                let events = s.call("events", Value::Null);
                let tabs = events
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .find_map(|e| e["event"]["PaneUpdate"]["panes"].as_object())
                    .unwrap();
                let floats: Vec<_> = tabs
                    .iter()
                    .flat_map(|(t, ps)| ps.as_array().unwrap().iter().map(move |p| (t, p)))
                    .filter(|(_, p)| p["plugin_url"] == bar && p["is_floating"] == true)
                    .collect();
                if let [(t, p)] = floats.as_slice()
                    && *t == tab
                    && p["title"] == title
                    && p["is_selectable"] == false
                    && id.is_none_or(|i| p["id"] == i)
                {
                    found = Some(number(&p["id"]));
                }
                found.is_some()
            });
            found
        };
        s.start(json!({"columns":240}));
        rename(s, "sdk-compact-798");
        load(1);
        s.wait("sdk-compact-798");
        s.mode("Pane");
        help("0", "Pane", None);
        s.mode("Normal");
        bars(s, bar, 1);
        s.action("NewTab;");
        s.count(2);
        load(2);
        s.wait("Tooltip");
        s.key("Ctrl y");
        let id = help("1", "Normal", None);
        s.wait("Ctrl g");
        s.mode("Pane");
        help("1", "Pane", id);
        s.mode("Normal");
        s.action("GoToPreviousTab;");
        help("0", "Normal", id);
        s.key("Ctrl y");
        bars(s, bar, 2)
    })
}

pub(crate) fn project_store(data: &Path) {
    case(data, &[], |s| {
        s.start(json!({"backgroundPlugins":["yinz:project-store"]}));
        let request = |name: &str, op: &str, args: Value| {
            s.pipe(json!({"name":name,"payload":json!({"op":op,"args":args,"structured_reply":true}).to_string()}))
        };
        let mutate = |op: &str, args| request("store_mutate", op, args);
        let query = |op: &str, args| request("store_query", op, args);
        let list = || query("project_list", json!({}))["data"]["projects"].clone();
        assert_eq!(list(), json!([]));
        assert_eq!(
            mutate("project_remember", json!({"name":"work","root":"/work"}))["data"],
            "remembered work"
        );
        assert_eq!(list()[0]["root"], "/work");
        assert_eq!(
            mutate(
                "project_rename",
                json!({"name":"work","new_name":"renamed"})
            )["data"]["replaced"],
            "work"
        );
        assert_eq!(list().as_array().unwrap().len(), 1);
        assert_eq!(list()[0]["name"], "renamed");
        for (reply, error) in [
            (
                mutate("project_forget", json!({"name":"work"})),
                "unknown project work",
            ),
            (
                query("agent_run", json!({"run_id":"absent"})),
                "no such run absent",
            ),
            (query("bogus", json!({})), "unknown op bogus"),
        ] {
            assert_eq!(reply["ok"], false);
            assert!(reply["error"].as_str().unwrap().contains(error))
        }
        let runs = query("agent_runs", json!({"project":"renamed"}));
        assert_eq!(runs["data"]["count"], 0);
        assert_eq!(runs["data"]["scope"], "all sessions · renamed");
        assert_eq!(
            mutate("project_forget", json!({"name":"renamed"}))["data"],
            "forgot renamed"
        );
        assert_eq!(list(), json!([]))
    })
}

pub(crate) fn strider(data: &Path) {
    case(data, &[RunCommands], |s| {
        let home = s.fixture(
            json!({
                "project/child/inner.txt":"", "project/child/雪 notes.txt":"",
                "project/empty/.hidden":"", "project/second/found.txt":""
            }),
            json!({}),
        );
        s.start(json!({"rows":30,"columns":120}));
        s.load(
            "yinz:strider",
            json!({"caller_cwd":format!("{home}/project")}),
        );
        let project = || s.view(&["child/", "empty/", "second/", "FIND: _"], &[]);
        let pointer = || {
            for _ in 0..2 {
                let row = s
                    .screen()
                    .lines()
                    .position(|l| l.contains("second/"))
                    .unwrap();
                let col =
                    number(&s.panes().iter().find(|p| !terminal(p)).unwrap()["pane_content_x"]) + 1;
                for event in ["Press", "Release"] {
                    s.mouse(event, row as u64, col, false, false)
                }
            }
            s.view(&["found.txt"], &["second/"]);
            s.key("Left");
            project()
        };
        project();
        s.keys(&["Down", "Right"]);
        s.view(&["inner.txt", "雪 notes.txt"], &[]);
        s.text("雪");
        s.view(&["雪 notes.txt"], &["inner.txt"]);
        s.key("Esc");
        s.wait("inner.txt");
        s.key("Left");
        project();
        pointer();
        s.resize(20, 90);
        s.until("resize", || s.screen().lines().count() <= 21);
        project();
        pointer();
        s.text("chi");
        s.view(&["child/"], &["second/"]);
        s.key("Ctrl c");
        project();
        pointer();
        s.text("emp");
        s.view(&["empty/"], &["child/"]);
        s.key("Enter");
        s.view(&["FIND: _"], &["empty/", "child/"]);
        s.key("Enter");
        s.count(2);
        s.enter("printf 'IN<%s>\\n' \"${PWD##*/}\"");
        s.wait("IN<empty>")
    })
}

fn floating(s: &Session) -> Option<Value> {
    s.terminals().into_iter().find(|p| p["is_floating"] == true)
}

pub(crate) fn link(data: &Path) {
    case(data, &[RunCommands], |s| {
        s.fixture(
            json!({}),
            json!({"vi":"printf 'EDITOR<%s>\\r\\n' \"$*\"\nIFS= read -r line\n"}),
        );
        s.start(json!({"rows":36,"columns":120,"backgroundPlugins":["yinz:link"]}));
        s.action("ToggleFloatingPanes");
        s.count(2);
        let line = |p: &Value| {
            s.screen()
                .lines()
                .nth(number(&p["pane_content_y"]) as usize)
                .unwrap_or("")
                .chars()
                .skip(number(&p["pane_content_x"]) as usize)
                .collect::<String>()
        };
        s.until("floating shell", || {
            floating(s).is_some_and(|p| line(&p).contains("yinz-test>"))
        });
        let click = |path: &str| {
            s.enter(&format!("printf '\\033[2J\\033[H%s\\n' '{path}'"));
            let shell = floating(s).unwrap();
            s.until(path, || {
                line(&shell).split_whitespace().next() == Some(path)
            });
            let y = number(&shell["pane_content_y"]);
            let x = number(&shell["pane_content_x"]) + 1;
            for (row, show) in [(y + 4, false), (y, true)] {
                s.until("link hover", || {
                    s.mouse("Motion", row, x, false, false);
                    s.screen().contains("Alt <Click> - Open") == show
                })
            }
            for e in ["Press", "Release"] {
                s.mouse(e, y, x, false, true)
            }
        };
        let open = |path: &str, arg: &str| {
            click(path);
            s.wait(&format!("EDITOR<{arg}>"));
            s.count(3);
            s.key("Enter");
            s.count(2);
            s.gone("EDITOR<")
        };
        open("/usr/bin/true", "/usr/bin/true");
        open("/usr/bin/env:12:3", "/usr/bin/env");
        open("/.$SHELL", "/./bin/sh");
        s.enter("cd /usr");
        open("bin/true", "/usr/bin/true");
        click("/usr/link-test-missing");
        open("/bin/cat", "/bin/cat");
        assert!(!s
            .panes()
            .iter()
            .any(|p| p["title"].as_str().unwrap().contains("Browse: ")));
        click("/usr");
        s.until("picker", || {
            s.panes().iter().any(|p| p["title"] == "Browse: /usr")
        });
        s.count(2)
    })
}

pub(crate) fn file_finder(data: &Path) {
    for structured in [false, true] {
        case(data, &[RunCommands], |s| {
            let viewer = "printf 'VIEWER<%s>\\r\\n' \"$*\"\nIFS= read -r line\n";
            s.fixture(
                json!({
                    "project/.git/HEAD":"ref: refs/heads/main\n",
                    "project/notes one.txt":"one","project/sub/book two.md":"two"
                }),
                json!({"fzf":include_str!("fzf.sh"),"vi":viewer,"my-viewer":viewer}),
            );
            s.start(json!({"columns":120,"rows":36}));
            s.enter("cd \"$HOME/project\" && printf 'PROJECT_%s\\n' READY");
            s.wait("PROJECT_READY");
            let finders = || {
                s.terminals()
                    .into_iter()
                    .filter(|p| p["title"].as_str().unwrap().contains("Find file"))
                    .map(|p| p["id"].clone())
                    .collect::<Vec<_>>()
            };
            let focused =
                || s.terminals().len() == 2 && floating(s).is_some_and(|p| p["is_focused"] == true);
            let ready = || {
                s.until("focused finder", || {
                    focused() && finders().len() == 1 && s.screen().contains("FZF_READY")
                })
            };
            let shell = || {
                s.count(1);
                s.view(&[], &["Find file", "FZF_READY", "VIEWER<"]);
                // The terminal can disappear before the driver releases its shortcut.
                s.until("finder retired", || {
                    s.call("status", json!("yinz:file-finder"))["plugins"] == json!([])
                })
            };
            if structured {
                s.load("yinz:file-finder",json!({
                    "listing_json":json!({"kind":"file","roots":["sub"],"extensions":["md"]}).to_string(),
                    "openers_json":json!({"md":{"argv":["my-viewer","--title","{}"]}}).to_string()
                }));
                ready();
                s.enter("book two");
                s.view(&["VIEWER<--title ", "/project/sub/book two.md>"], &[]);
                s.key("Enter");
                shell();
                return;
            }
            s.key("Alt e");
            ready();
            assert!(floating(s).unwrap()["title"]
                .as_str()
                .unwrap()
                .contains("Find file — project"));
            s.key("Enter");
            shell();
            s.key("Alt e");
            ready();
            let id = floating(s).unwrap()["id"].clone();
            s.key("Alt e");
            s.text("notes one");
            s.wait("notes one");
            assert_eq!(finders(), std::slice::from_ref(&id));
            s.key("Enter");
            s.view(&["VIEWER<", "/project/notes one.txt>"], &[]);
            s.until("viewer", || focused() && finders().is_empty());
            let opened = floating(s).unwrap()["id"].clone();
            assert_ne!(opened, id);
            s.key("Alt e");
            s.text("still here");
            s.wait("still here");
            assert_eq!(floating(s).unwrap()["id"], opened);
            assert!(finders().is_empty());
            s.key("Enter");
            shell();
            s.key("Alt e");
            ready();
            s.key("Enter");
            shell();
            s.resume()
        })
    }
}
