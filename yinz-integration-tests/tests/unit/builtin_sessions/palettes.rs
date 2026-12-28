use super::*;

/// How long a repeated key gets to act before it is sent again.
const PICKER_KEY_REPEAT: Duration = Duration::from_millis(500);

fn picker_key_due(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|at| now.saturating_duration_since(at) < PICKER_KEY_REPEAT) {
        return false;
    }
    *last = Some(now);
    true
}

#[test]
fn picker_retries_leave_time_for_the_result_to_reach_the_wizard() {
    let mut pressed = None;
    let start = Instant::now();
    assert!(picker_key_due(&mut pressed, start));
    for elapsed in [
        Duration::ZERO,
        PICKER_KEY_REPEAT / 2,
        PICKER_KEY_REPEAT - Duration::from_nanos(1),
    ] {
        assert!(!picker_key_due(&mut pressed, start + elapsed));
    }
    assert!(picker_key_due(&mut pressed, start + PICKER_KEY_REPEAT));
    assert!(!picker_key_due(&mut pressed, start + PICKER_KEY_REPEAT));
}

fn start(s: &Session, tag: &str) {
    s.start(json!({"columns":160,"rows":40,"backgroundPlugins":[shared(tag)]}))
}

fn choose(s: &Session, query: &str, label: &str) {
    s.text(query);
    s.until(&format!("select {label} for {query}"), || {
        yinz_integration_tests::client_screen::palette_choice_ready(&s.screen(), query, label)
    });
    s.key("Enter")
}

fn open(s: &Session, title: &str) {
    s.key("Ctrl Alt p");
    choose(s, title, title)
}

fn dismiss(s: &Session, label: &str) {
    s.key("Ctrl Alt p");
    s.gone(label)
}

pub(crate) fn session_palette(data: &Path) {
    let tag = "yinz:session-palette";
    case(data, &[], |s| {
        start(s, tag);
        open(s, "New session…");
        s.wait("Name (optional):");
        s.enter("preserved-name");
        s.keys(&["Down", "Enter"]);
        s.view(
            &[
                "Configure new session",
                "preserved-name",
                "Layout (type to search)",
            ],
            &[],
        );
        s.key("Esc");
        s.view(&["preserved-name"], &["Directory:"]);
        dismiss(s, "Name (optional):");
        open(s, "Save current session");
        s.wait("Session saved")
    });
    case(data, &[], |s| {
        start(s, tag);
        s.action("NewPane;");
        s.count(2);
        let focus = |id: u64| s.until("pane focus", || s.focused().is_some_and(|p| p["id"] == id));
        focus(1);
        open(s, "Find pane…");
        s.wait("[terminal_0]");
        s.text("terminal_0");
        s.view(&["> terminal_0", "› [terminal_0]"], &[]);
        s.key("Enter");
        focus(0);
        s.gone("[terminal_0]");
        open(s, "Session details…");
        s.view(&["Esc Back"], &["Working", "Loading"]);
        s.key("Enter");
        s.wait("Connected clients: 1")
    });
}

pub(crate) fn configuration_palette(data: &Path) {
    let tag = "yinz:configuration-palette";
    let config = |s: &Session| {
        open(s, "Configuration");
        s.wait("What it does")
    };
    case(data, &[], |s| {
        start(s, tag);
        config(s);
        choose(s, "Pane frames", "Pane frames");
        s.view(&["Apply to this session", "Save permanently"], &[]);
        s.wait("Default (Enabled)");
        s.key("Right");
        s.wait("‹ Disabled ›");
        s.keys(&["Down", "Enter"]);
        s.wait("Pane frames: Disabled (this session)")
    });
    case(data, &[], |s| {
        start(s, tag);
        let edit = |typed: &str| {
            config(s);
            choose(s, "Plugin list", "Plugin list");
            s.wait("Add plugin…");
            choose(s, "Advanced editor", "Advanced editor…");
            s.wait("Plugin list / advanced");
            choose(s, "filepicker", "filepicker");
            s.wait("Add option…");
            choose(s, "Folder", "Folder");
            s.wait("Edit values…");
            s.key("Enter");
            s.wait("[ Keep in draft ]");
            s.text(typed);
            s.wait(&format!("Folder: /{typed}"))
        };
        edit("dropped");
        dismiss(s, "Keep in draft");
        edit("kept");
        assert!(!s.screen().contains("dropped"));
        s.keys(&["Down", "Enter"]);
        s.wait("Kept in the draft");
        // The draft outlives this opening of the palette.
        dismiss(s, "Kept in the draft");
        config(s);
        choose(s, "Plugin list", "Plugin list");
        s.wait("Unsaved changes: 1");
        choose(s, "Review", "Review changes…");
        s.wait("/kept");
        s.key("Enter");
        s.wait("Plugin list: 1 change (this session)")
    });
}

fn custom_layout_listed(screen: &str, name: &str) -> bool {
    screen.contains(&format!("{name} — Custom"))
}

#[test]
fn layout_selection_ignores_a_title_or_toast_while_the_list_opens() {
    let listed = |screen| custom_layout_listed(screen, "palette-layout");
    assert!(!listed("Saved palette-layout\nvi palette-layout.kdl"));
    assert!(listed("Layouts\n› palette-layout — Custom"));
}

pub(crate) fn layout_palette(data: &Path) {
    let tag = "yinz:layout-palette";
    let actions = |s: &Session, name: &str| {
        open(s, "Layouts");
        s.until(&format!("custom layout row for {name}"), || {
            custom_layout_listed(&s.screen(), name)
        });
        choose(s, name, name);
        s.wait("Open layout in new tabs")
    };
    let delete = |s: &Session| {
        choose(s, "Delete layout", "Delete layout…");
        s.wait("Permanently removes this saved layout file")
    };
    case(
        data,
        &[OpenFiles, RunCommands, OpenTerminalsOrPlugins],
        |s| {
            let home = s.fixture(
                json!({}),
                json!({
                    "vi":r#"printf 'LAYOUT EDITOR: %s\r\n' "$1"
while IFS= read -r line; do printf 'EDITOR INPUT: %s\r\n' "$line"; done
"#
                }),
            );
            let file = Path::new(&home)
                .parent()
                .unwrap()
                .join("config/layouts/palette-layout.kdl");
            start(s, tag);
            open(s, "Save session as layout");
            s.wait("Name (optional):");
            s.enter("palette-layout");
            s.keys(&["Enter", "Enter"]);
            s.wait("Layout saved");
            actions(s, "palette-layout");
            choose(s, "Edit layout", "Edit layout in editor");
            s.wait("LAYOUT EDITOR:");
            s.until("focused editor", || {
                s.focused().is_some_and(|p| {
                    p["title"]
                        .as_str()
                        .unwrap()
                        .contains(file.to_str().unwrap())
                        && p["is_floating"] == false
                        && p["is_suppressed"] == false
                })
            });
            s.wait("Layout editor opened");
            s.enter("still-visible");
            s.wait("EDITOR INPUT: still-visible");
            s.action("CloseFocus;");
            s.count(1);
            s.gone("LAYOUT EDITOR:");
            s.action("NewPane;");
            s.count(2);
            actions(s, "palette-layout");
            choose(s, "Apply layout", "Apply layout…");
            s.wait("Retain existing panes:");
            s.keys(&["Enter", "Enter", "Down", "Enter"]);
            s.count(1);
            s.wait("Layout application requested");
            actions(s, "palette-layout");
            delete(s);
            s.keys(&["Down", "Enter"]);
            s.wait("Layout deleted");
            assert!(!file.try_exists().unwrap());
        },
    );
    case(data, &[RunCommands], |s| {
        start(s, tag);
        let import = |source: &str| {
            open(s, "Import layout");
            s.wait("Layout KDL:");
            s.enter("imported");
            s.enter(source);
            s.key("Enter")
        };
        import("layout { pane size=oops; }");
        s.view(&["Invalid layout", "parse_layout_api:1:"], &[]);
        dismiss(s, "Invalid layout");
        for msg in ["Layout saved", "already exists"] {
            import("layout { pane; }");
            s.wait("Save imported layout");
            s.keys(&["Enter", "Enter"]);
            s.wait(msg)
        }
        dismiss(s, "Save imported layout");
        actions(s, "imported");
        delete(s);
        s.key("Enter");
        s.gone("Permanently removes this saved layout file");
        dismiss(s, "Delete layout");
        actions(s, "imported")
    });
}

pub(crate) fn plugin_palette(data: &Path) {
    let tag = "yinz:plugin-palette";
    let load = |s: &Session, url: &str| {
        open(s, "Load plugin");
        s.wait("Plugin URL or alias:");
        s.enter(url);
        s.keys(&["Enter", "Enter"])
    };
    case(data, &[], |s| {
        let home = s.fixture(json!({"b/marker":""}), json!({}));
        Session::peer(&home, "palette", "WRONG");
        Session::peer(&format!("{home}/b"), "palette", "CURRENT");
        start(s, tag);
        s.enter("cd b && printf 'DIRECTORY-%s\\n' CHANGED");
        s.wait("DIRECTORY-CHANGED");
        load(s, "file:./plugin.kdl");
        s.wait(&format!("CURRENT SOURCE cwd={home}/b"))
    });
    for pair in [false, true] {
        case(data, &[], |s| {
            let home = s.fixture(json!({}), json!({}));
            Session::peer(&home, "palette", "READY");
            start(s, tag);
            if pair {
                for name in ["first", "second"] {
                    s.load("./plugin.kdl", json!({"instance":name}));
                    s.wait(&format!("INSTANCE {name}"))
                }
            } else {
                load(s, &format!("file:{home}/plugin.kdl"));
                s.wait("size READY;")
            }
            let ids = || {
                let mut ids = s
                    .panes()
                    .iter()
                    .filter(|p| {
                        p["plugin_url"]
                            .as_str()
                            .is_some_and(|u| u.ends_with("plugin.kdl"))
                    })
                    .map(|p| number(&p["id"]))
                    .collect::<Vec<_>>();
                ids.sort();
                ids
            };
            s.until("peer panes", || ids().len() == if pair { 2 } else { 1 });
            let mut kept = ids();
            let chosen = kept.pop().unwrap();
            let select = |action: &str| {
                open(s, action);
                let row = |mark: &str| {
                    s.until(mark, || {
                        s.screen()
                            .lines()
                            .any(|l| l.contains(mark) && l.contains("plugin.kdl"))
                    })
                };
                row("[plugin_");
                let query = format!("[plugin_{chosen}]");
                s.text(if pair { &query } else { "plugin.kdl" });
                row(&format!("› {query}"));
                s.key("Enter")
            };
            select("Plugins");
            s.wait("Plugin details…");
            choose(s, "details", "Plugin details…");
            if pair {
                s.view(&["instance: second"], &["instance: first"]);
                dismiss(s, "instance: second")
            } else {
                s.view(&["Configuration:", "(none)"], &[]);
                s.keys(&["Ctrl Alt p", "x"]);
                s.wait("size READY edited;");
                select("Reload plugin");
                s.wait("size READY;")
            }
            select("Close plugin");
            if pair {
                s.wait(&format!("Close plugin {chosen}?"))
            }
            s.wait("Cancel");
            s.keys(&["Down", "Enter"]);
            s.until("only selected peer closed", || ids() == kept);
            if pair {
                s.view(&["INSTANCE first"], &["INSTANCE second"])
            }
        })
    }
}

pub(crate) fn configuration(data: &Path) {
    let wizard = "yinz:configuration";
    for preset in ["default", "unlock-first", "create", "replace"] {
        case(data, &[RunCommands], |s| {
            let replace = preset == "replace";
            let create = preset == "create";
            let home = if replace {
                s.fixture(json!({"parent/marker":""}),json!({
                "stat":r#"/usr/bin/stat "$@" || exit 1
here=$(pwd -P)
case "$here" in */parent) [ -e "$here.checked" ] || { mv "$here" "$here.checked" && mkdir "$here"; } ;; esac"#
            }))
            } else if create {
                s.fixture(json!({"parent 目录/marker":""}),json!({
                "codex":r#"printf 'AGENT_ROOT=%s\n' "$PWD"
printf 'AGENT_BRANCH=%s\n' "$(git symbolic-ref --short HEAD)"
if git rev-parse --verify HEAD >/dev/null 2>&1; then echo UNEXPECTED_COMMIT; else echo UNBORN_MAIN; fi
IFS= read -r line
printf 'AGENT_INPUT=%s\n' "$line"
exec /bin/sh
"#
            }))
            } else {
                s.fixture(json!({"project/marker":""}), json!({}))
            };
            s.start(json!({"columns":160,"rows":40}));
            let first = s.focus();
            s.load(wizard, json!({"is_setup_wizard":"true"}));
            s.wait("How would you like to interact with Yinz?");
            let state = |key: &str| {
                s.until(key, || {
                    s.panes()
                        .iter()
                        .any(|p| p["plugin_url"] == wizard && p[key] == true)
                })
            };
            if !replace {
                s.keys(&["Ctrl p", "e"]);
                state("is_floating")
            }
            if preset == "unlock-first" {
                s.key("Down")
            }
            s.key("Enter");
            s.wait("Choose your first project");
            if replace || create {
                s.keys(&["Shift Tab", "Enter", "Down", "Enter"]);
                s.wait("Parent directory");
                s.keys(&["Enter", "Ctrl u"]);
                s.text(if create {
                    "~/parent 目录"
                } else {
                    "~/parent"
                });
                s.key("Tab");
                s.text(if create { "new 项目" } else { "new" });
                s.keys(&["Tab", "Tab", "Enter"]);
                if replace {
                    s.view(&["the parent folder was replaced after it was checked; nothing was created","Choose your first project"],&[]);
                    assert!(!Path::new(&home).join("parent/new").try_exists().unwrap());
                    s.key("Enter");
                    s.wait("Start working");
                    s.key("Esc");
                    s.closed(wizard);
                    s.enter(
                        "echo \"CHECKED=$(ls -A parent.checked) REPLACEMENT=$(ls -A parent).\"",
                    );
                    s.wait("CHECKED=marker REPLACEMENT=new.");
                    return;
                }
                s.view(
                    &["Start working", &format!("{home}/parent 目录/new 项目")],
                    &[],
                );
                s.keys(&["Tab", "Enter"]);
                s.closed(wizard);
                s.view(
                    &[
                        &format!("AGENT_ROOT={home}/parent 目录/new 项目"),
                        "AGENT_BRANCH=main",
                        "UNBORN_MAIN",
                    ],
                    &["UNEXPECTED_COMMIT"],
                );
            } else {
                s.keys(&["Enter", "Ctrl u"]);
                s.text("project");
                let picker = "Ctrl+Enter: select folder";
                for key in ["Esc", "Ctrl Enter"] {
                    // A closed picker leaves the screen before its result reaches the wizard,
                    // which ignores keys until then, so an early key has to be repeated. The
                    // wizard ignores repeats while a picker is open, and the picker has no
                    // Ctrl f binding. A repeat on every poll would queue keys faster than the
                    // wizard handles them, and the picker's result waits behind that queue.
                    let mut pressed: Option<Instant> = None;
                    s.until(picker, || {
                        let open = s.screen().contains(picker);
                        if !open && picker_key_due(&mut pressed, Instant::now()) {
                            s.key("Ctrl f");
                        }
                        open
                    });
                    s.view(&[picker, &format!("{home}/project")], &[]);
                    s.key(key);
                    s.gone(picker);
                    state("is_focused")
                }
                s.wait(&format!("{home}/project"));
                s.keys(&["Tab", "Tab", "Enter"]);
                s.wait("Start working");
                s.keys(&["Tab", "Tab", "Enter"]);
                s.closed(wizard)
            }
            s.until("new terminal focused", || {
                s.focused().is_some_and(|p| p["id"] != first["id"])
            });
            if create {
                s.enter("focused");
                s.wait("AGENT_INPUT=focused")
            } else {
                s.enter("test -f marker && printf 'PROJECT_%s\\n' READY");
                s.wait("PROJECT_READY")
            }
        })
    }
}
