//! Key bindings: the modes, the keys of one mode and the form of one key.

use super::{
    action,
    actions::{bare, ActionFields},
    choice_field,
    format::{chords, clip_marked, count, plain},
    input, message, plugins,
    search::Searched,
    section::{Changed, Opened, Site},
    show,
    table::{self, Row},
    text::{self, MODES},
    typed,
    write::Question,
};
use crate::configuration_drafts::{is_chord_node, key, Draft, DraftNode, NodeId};
use serde_json::{json, Value};
use std::rc::Rc;
use yinz_plugin_sdk::{
    palette::{self, escape_literal, Field, Form, Request, Response, Values},
    types::{configuration::Node, data::KeyWithModifier},
    Error, Host,
};

/// Actions that no form can give the values they need.
const NOT_OFFERED: [&str; 2] = ["OverrideLayout", "RunMacro"];
const ALL_MODES: &str = "Every mode except Locked";
const STAY: &str = "Stay in this mode";
const NORMAL: &str = "Go to Normal mode";
const VALUE_CHARS: usize = 60;

const KEY_HELP: &str = "Press F2, then the key. You can also type it, such as Ctrl b or Alt Left.";

fn mode_label(name: &str) -> &str {
    text::mode(name).map_or(name, |mode| mode.label)
}

/// A mode with its keys. Every mode has a row, also one without keys.
pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[]),
        site.section.help,
        &[
            ("Mode", Some(18), 2),
            ("When it is active", None, 2),
            ("Keys", Some(6), 1),
        ],
        move |host| {
            let site = opened.clone();
            let opened = site.listing(host)?;
            let mut rows = site.commands(host, &opened)?;
            for mode in &MODES {
                let node = opened.entry(mode.name);
                let searched = Searched::new(mode.label, &[mode.name], &[], mode.help);
                let cells = [mode.label, mode.help, &keys(node).count().to_string()];
                let below = site.clone();
                rows.push(Row::entry(mode.name, &cells, searched, move |host, _| {
                    mode_page(host, &below, mode.name)
                }));
                for binding in keys(node) {
                    let actions = describe(&binding);
                    let label = format!("{}: {}", mode.label, chords(&binding));
                    let id = format!("{}:{}", mode.name, key(&binding));
                    let row = Row::entry(
                        &id,
                        &[&label, &actions, ""],
                        searched_binding(&label, &binding),
                        open_binding(&site, mode.name, &binding),
                    );
                    rows.push(row.found());
                }
            }
            Ok(rows)
        },
    )
}

/// The keys of a mode. A binding of several keys gives one for each, as each is separate to
/// the user.
fn keys(mode: Option<&DraftNode>) -> impl Iterator<Item = Node> + '_ {
    let bindings = mode.into_iter().flat_map(DraftNode::children);
    let bindings = bindings.map(DraftNode::node);
    let bindings = bindings.filter(|node| node.name == "bind");
    bindings.flat_map(|binding| {
        let chords = binding.arguments.clone().into_iter();
        chords.map(move |chord| Node {
            arguments: vec![chord],
            ..binding.clone()
        })
    })
}

fn describe(binding: &Node) -> String {
    let actions = binding.children.iter().map(text::action_label);
    actions.collect::<Vec<_>>().join(", ")
}

fn searched_binding(label: &str, binding: &Node) -> Searched {
    let actions = describe(binding);
    let mut names = vec![actions.as_str()];
    names.extend(binding.children.iter().map(|action| action.name.as_str()));
    let help = explained(binding);
    let keys = binding.arguments.iter().filter_map(Value::as_str);
    Searched::new(label, &[], &names, help).with_chords(keys)
}

/// The explanation of the action that a key is for.
fn explained(binding: &Node) -> &'static str {
    let (main, _) = split(&binding.children);
    let named = main.and_then(|main| text::action(&main.name));
    named.map_or("", |named| named.help)
}

fn open_binding(
    site: &Site,
    mode: &str,
    binding: &Node,
) -> impl Fn(&mut Host<'_>, Request) -> Response + 'static {
    let (site, mode, name) = (site.clone(), mode.to_owned(), key(binding));
    move |host, request| {
        let opened = site.open(host, request.scope().view)?;
        let binding = find(&opened.draft, &mode, &name);
        let binding = binding.ok_or_else(|| message("The key is no longer bound"))?;
        binding_form(&opened, &mode, &binding, &Values::new())
    }
}

/// The keys of one mode.
pub(super) fn mode_page(host: &mut Host<'_>, site: &Site, mode: &str) -> Response {
    let (label, mode) = (mode_label(mode).to_owned(), mode.to_owned());
    let named = text::mode(&mode);
    let opened = site.clone();
    table::list(
        host,
        &site.title(&[&label]),
        named.map_or("", |mode| mode.help),
        // An action with its values takes the room, so that its explanation is not in the table.
        // It shows below the table for the highlighted key, because many keys share one.
        &[
            ("Key", Some(18), 2),
            ("Action", Some(80), 2),
            ("What it does", None, 3),
        ],
        move |host| {
            let site = opened.clone();
            let opened = site.listing(host)?;
            let mut rows = site.unsaved_rows(None);
            let (add, to_mode) = (site.clone(), mode.clone());
            let help = "Choose what the key does, then press it.";
            rows.push(Row::top(
                "add",
                "Add key binding…",
                help,
                move |host, request| {
                    let (site, mode, to) = (add.clone(), to_mode.clone(), request.scope().view);
                    let title = site.title(&[mode_label(&mode), "choose an action"]);
                    pick_action(host, &title, &site.clone(), move |host, name| {
                        let opened = site.open(host, to)?;
                        new_form(&opened, &mode, name)
                    })
                },
            ));
            for binding in keys(opened.entry(&mode)) {
                let label = chords(&binding);
                let cells = [label.as_str(), &describe(&binding), explained(&binding)];
                rows.push(Row::entry(
                    &key(&binding),
                    &cells,
                    searched_binding(&label, &binding),
                    open_binding(&site, &mode, &binding),
                ));
            }
            let removed = opened.removed(host).into_iter();
            let removed = removed.filter(|removed| removed.path[1] == mode);
            rows.extend(removed.map(|removed| removed.row(&site, &removed.label(&opened))));
            Ok(rows)
        },
    )
}

/// A list of every action. `chosen` gets the name of one.
pub(super) fn pick_action(
    host: &mut Host<'_>,
    title: &str,
    site: &Site,
    chosen: impl Fn(&mut Host<'_>, &str) -> Response + 'static,
) -> Response {
    let (site, chosen) = (site.clone(), Rc::new(chosen));
    table::list(
        host,
        title,
        "",
        &[("Action", Some(30), 1), ("What it does", None, 3)],
        move |host| {
            let opened = site.listing(host)?;
            let templates = &opened.draft.snapshot().actions;
            let mut names: Vec<_> = templates.iter().map(|node| node.name.as_str()).collect();
            let offered =
                |name: &&str| !text::RETIRED.contains(name) && !NOT_OFFERED.contains(name);
            names.retain(offered);
            // Actions without a text come last.
            let place = |name: &str| {
                let mut actions = text::ACTIONS.iter();
                actions
                    .position(|action| action.name == name)
                    .unwrap_or(usize::MAX)
            };
            names.sort_by_key(|name| place(name));
            names.dedup();
            let rows = names.into_iter().map(|name| {
                let label = text::action_label(&bare(name));
                let help = text::action(name).map_or("", |action| action.help);
                let (chosen, picked) = (chosen.clone(), name.to_owned());
                Row::entry(
                    &format!("action:{name}"),
                    &[&label, help],
                    Searched::new(&label, &[name], &[], help),
                    move |host, _| chosen(host, &picked),
                )
            });
            Ok(rows.collect())
        },
    )
}

/// The main action and the mode that the key goes to with it. Nothing if there are other actions.
fn split(actions: &[Node]) -> (Option<&Node>, Option<&Node>) {
    let switches = |node: &&Node| node.name == "SwitchToMode";
    match actions {
        [one] => (Some(one), None),
        [main, switch] | [switch, main] if switches(&switch) && !switches(&main) => {
            (Some(main), Some(switch))
        },
        _ => (None, None),
    }
}

fn find(draft: &Draft, mode: &str, name: &str) -> Option<Node> {
    keys(mode_node(draft, mode)).find(|node| key(node) == name)
}

fn mode_node<'a>(draft: &'a Draft, mode: &str) -> Option<&'a DraftNode> {
    let mut modes = draft.root()?.children().iter();
    modes.find(|node| node.node().name == mode)
}

fn chord(node: &Node) -> Option<KeyWithModifier> {
    node.arguments.first()?.as_str()?.parse().ok()
}

/// The form of the key that a search result names by its mode, its binding there and its place
/// in the binding.
pub(super) fn form(opened: &Opened, [mode, index, chord]: [usize; 3]) -> Response {
    let mode = opened.entries().get(mode);
    let entry = mode.and_then(|mode| mode.children().get(index));
    let (Some(mode), Some(entry)) = (mode, entry) else {
        return Err(message("The key is no longer bound"));
    };
    let mut binding = entry.node();
    let chord = binding.arguments.get(chord).cloned();
    binding.arguments = chord.into_iter().collect();
    binding_form(opened, &mode.node().name, &binding, &Values::new())
}

/// How most keys of a mode end, so that a new one works like them.
fn usual_end(opened: &Opened, mode: &str) -> &'static str {
    let (mut all, mut leave) = (0, 0);
    for binding in keys(mode_node(&opened.draft, mode)) {
        if let (Some(main), switch) = split(&binding.children)
            && main.name != "SwitchToMode"
        {
            all += 1;
            leave += usize::from(switch.is_some_and(goes_to_normal));
        }
    }
    if leave * 2 > all {
        NORMAL
    } else {
        STAY
    }
}

fn goes_to_normal(switch: &Node) -> bool {
    let mode = switch.arguments.first().and_then(Value::as_str);
    mode.is_some_and(|mode| mode.eq_ignore_ascii_case("normal"))
}

fn end_text(switch: Option<&Node>) -> String {
    match switch {
        None => STAY.into(),
        Some(switch) if goes_to_normal(switch) => NORMAL.into(),
        Some(switch) => {
            let mode = switch
                .arguments
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("Go to {} mode", mode_label(mode))
        },
    }
}

fn new_form(opened: &Opened, mode: &str, name: &str) -> Response {
    let editor = Editor {
        opened: opened.clone(),
        mode: mode.into(),
        old: None,
        main: Some(bare(name)),
        switch: None,
        others: vec![],
        switch_first: false,
    };
    let typed = Values::from([("then".to_owned(), usual_end(opened, mode).to_owned())]);
    let label = text::action_label(&bare(name));
    let title = opened.site.title(&[mode_label(mode), &label]);
    let help = text::action(name).map_or("", |action| action.help);
    show(editor.form(&title, help, &typed)?)
}

/// `typed` holds what the user typed before choosing another action.
fn binding_form(opened: &Opened, mode: &str, binding: &Node, typed: &Values) -> Response {
    let (main, switch) = split(&binding.children);
    let editor = Editor {
        opened: opened.clone(),
        mode: mode.into(),
        old: Some(binding.clone()),
        main: main.cloned(),
        switch: switch.cloned(),
        others: if main.is_none() {
            binding.children.clone()
        } else {
            vec![]
        },
        switch_first: switch.is_some() && binding.children[0].name == "SwitchToMode",
    };
    let title = opened.site.title(&[mode_label(mode), &chords(binding)]);
    show(editor.form(&title, "", typed)?)
}

/// The form of one key. A change of its action opens another one.
#[derive(Clone)]
struct Editor {
    opened: Opened,
    mode: String,
    /// The binding of this one key, unless it is new.
    old: Option<Node>,
    /// The action to edit, unless the binding has several.
    main: Option<Node>,
    switch: Option<Node>,
    others: Vec<Node>,
    switch_first: bool,
}

impl Editor {
    fn form(self, title: &str, help: &str, typed: &Values) -> Result<Form, Error> {
        let opened = self.opened.clone();
        let snapshot = opened.draft.snapshot();
        let plugins = plugins::names(snapshot, &opened.site.client);
        let action = self.main.as_ref();
        let action = action.map(|main| ActionFields::new(main, snapshot, plugins));
        let mut fields = self.key_fields(typed)?;
        if let Some(action) = &action {
            fields.extend(action.fields(typed)?);
        }
        if self
            .main
            .as_ref()
            .is_some_and(|main| main.name != "SwitchToMode")
        {
            let current = end_text(self.switch.as_ref());
            let mut options = vec![STAY.to_owned(), NORMAL.to_owned()];
            if !options.contains(&current) {
                options.push(current.clone());
            }
            let initial = typed.get("then").filter(|text| options.contains(text));
            let initial = initial.cloned().unwrap_or(current);
            fields.push(choice_field("then", "Afterwards", options, &initial)?);
        }
        let mut lines = self.lines(action.as_ref());
        if !help.is_empty() {
            lines.insert(0, help.to_owned());
        }
        let editor = Rc::new(self);
        let change = {
            let (editor, action) = (editor.clone(), action.clone());
            move |draft: &mut Draft, values: &Values| editor.change(draft, action.as_ref(), values)
        };
        let Some(old) = &editor.old else {
            let mut form = opened.form(title, fields, change);
            form.description = escape_literal(&lines.join("\n"));
            return Ok(form);
        };
        let mode = mode_node(&opened.draft, &editor.mode);
        let mut nodes = mode.into_iter().flat_map(DraftNode::children);
        let node = nodes.find(|node| node.node().arguments.contains(&old.arguments[0]));
        let node = node.ok_or_else(|| message("The key is no longer bound"))?;
        let mut buttons = vec![editor.clone().change_action(), editor.clone().remove(old)];
        if editor.has_stored_action() && action.is_none_or(|action| action.is_large()) {
            buttons.push(opened.advanced_button(node.id())?);
        }
        opened.entry_form(node.id(), title, &lines.join("\n"), fields, buttons, change)
    }

    fn key_fields(&self, typed: &Values) -> Result<Vec<Field>, Error> {
        let old = self.old.as_ref().map(chords).unwrap_or_default();
        let key = typed.get("key").cloned().unwrap_or(old);
        let mut modes: Vec<_> = MODES.iter().map(|mode| mode.label.to_owned()).collect();
        let current = mode_label(&self.mode).to_owned();
        if !modes.contains(&current) {
            modes.push(current.clone());
        }
        modes.insert(0, ALL_MODES.into());
        let mode = typed.get("mode").filter(|mode| modes.contains(mode));
        let mode = mode.cloned().unwrap_or(current);
        Ok(vec![
            input(palette::key, "key", "Key", &key, KEY_HELP)?,
            choice_field("mode", "Mode", modes, &mode)?,
        ])
    }

    /// Whether the action is the one that the key has now. The advanced editor knows no other.
    fn has_stored_action(&self) -> bool {
        let old = self.old.as_ref();
        old.is_some_and(|old| self.main.as_ref() == split(&old.children).0)
    }

    /// What the key does now, where no field shows it, and what else it can do.
    fn lines(&self, action: Option<&ActionFields>) -> Vec<String> {
        let more = action.and_then(|action| action.more(self.has_stored_action()));
        if self.old.is_none() {
            return more.into_iter().collect();
        }
        let Some(main) = &self.main else {
            let mut lines = vec!["The key runs these actions in order:".to_owned()];
            let actions = self.others.iter().enumerate();
            lines.extend(
                actions.map(|(index, action)| {
                    format!("{}. {}", index + 1, text::action_label(action))
                }),
            );
            return lines;
        };
        let label = text::action_label(&bare(&main.name));
        let help = text::action(&main.name).map_or("", |action| action.help);
        let mut lines = vec![format!("{label}: {help}")];
        lines.extend(more);
        lines
    }

    fn change_action(self: Rc<Self>) -> palette::Choice {
        action("action", "Change action…", move |host, request| {
            let editor = self.clone();
            let mut typed = request.values.unwrap_or_default();
            // The values of the old action do not fit another one.
            typed.retain(|id, _| ["key", "mode", "then"].contains(&id.as_str()));
            let site = editor.opened.site.clone();
            let old = editor.old.as_ref().map(chords).unwrap_or_default();
            let title = site.title(&[mode_label(&editor.mode), &old, "choose an action"]);
            pick_action(host, &title, &site, move |_, name| {
                let mut changed = (*editor).clone();
                changed.main = Some(bare(name));
                changed.others = vec![];
                let title = changed
                    .opened
                    .site
                    .title(&[mode_label(&changed.mode), &old]);
                show(changed.form(&title, "", &typed)?)
            })
        })
    }

    fn remove(self: Rc<Self>, old: &Node) -> palette::Choice {
        let old = old.clone();
        action("remove", "Remove binding…", move |_, _| {
            let editor = self.clone();
            let (mode, label) = (mode_label(&editor.mode).to_owned(), chords(&old));
            let (node, name) = (old.clone(), editor.mode.clone());
            let text = format!("{label} in {mode} mode: no action");
            let title = format!("Remove the binding of {label} in {mode} mode?");
            let mut form = editor.opened.form(&title, vec![], move |draft, _| {
                if let Some(id) = claim(draft, &name, &node)? {
                    draft.remove(id).map_err(message)?;
                }
                Ok(Changed::new(text.clone()))
            });
            form.description = escape_literal(&format!("Now: {}", describe(&old)));
            show(form)
        })
    }

    /// The modes that the form names.
    fn modes(&self, values: &Values) -> Vec<String> {
        match typed(values, "mode") {
            "" => vec![self.mode.clone()],
            ALL_MODES => {
                let modes = MODES.iter().map(|mode| mode.name.to_owned());
                modes.filter(|mode| mode != "locked").collect()
            },
            label => {
                let mut modes = MODES.iter();
                let mode = modes.find(|mode| mode.label == label);
                vec![mode.map_or_else(|| label.to_owned(), |mode| mode.name.into())]
            },
        }
    }

    fn change(
        &self,
        draft: &mut Draft,
        action: Option<&ActionFields>,
        values: &Values,
    ) -> Result<Changed, Error> {
        let text = typed(values, "key");
        if text.is_empty() {
            return Err(message("Key is required. Press F2, then the key."));
        }
        let pressed = text
            .parse::<KeyWithModifier>()
            .map_err(|_| message(format!("Key: {text:?} is not a key")))?;
        let mut children = self.others.clone();
        if let Some(action) = action {
            children = vec![action.read(values)?];
        }
        let then = values.get("then").map_or("", String::as_str);
        let modes = self.modes(values);
        let mut taken = vec![];
        for mode in &modes {
            let mut actions = children.clone();
            if let Some(switch) = self.switch_after(then, mode) {
                actions.insert(if self.switch_first { 0 } else { 1 }, switch);
            }
            let node = Node {
                name: "bind".into(),
                arguments: vec![json!(pressed.to_keybind_string())],
                properties: self
                    .old
                    .as_ref()
                    .map(|old| old.properties.clone())
                    .unwrap_or_default(),
                children: actions,
            };
            let old = self.old.as_ref();
            // Another key also takes over in each mode where the old one does the same.
            let old = old.filter(|old| {
                *mode == self.mode
                    || chord(old) != Some(pressed.clone()) && works_in(draft, mode, old)
            });
            taken.extend(bind(draft, mode, old, node)?.map(|node| (mode.clone(), node)));
        }
        // The form moves the key to another mode.
        if let Some(old) = &self.old
            && !modes.contains(&self.mode)
            && let Some(id) = claim(draft, &self.mode, old)?
        {
            draft.remove(id).map_err(message)?;
        }
        let label = pressed.to_keybind_string();
        let place = match &modes[..] {
            [mode] => format!("{} mode", mode_label(mode)),
            _ => "every mode except Locked".into(),
        };
        let does: Vec<_> = children.iter().map(text::action_label).collect();
        let mut changed = Changed::new(format!("{label} in {place}: {}", does.join(", ")));
        let lines: Vec<_> = taken
            .iter()
            .map(|(mode, node)| format!("{}: {}", mode_label(mode), describe(node)))
            .collect();
        changed.question = match &taken[..] {
            [] => None,
            [(mode, node)] if modes.len() == 1 => {
                let now = clip_marked(&plain(&describe(node)), VALUE_CHARS);
                let mode = mode_label(mode);
                let title = format!("{label} already runs {now} in {mode} mode. Replace it?");
                Question::new(&title, vec![])?
            },
            taken => {
                let modes = count(taken.len(), "mode", "modes");
                let title = format!("{label} already does something in {modes}. Replace it there?");
                Question::new(&title, lines)?
            },
        };
        Ok(changed)
    }

    /// The action that leaves the mode after the main one.
    fn switch_after(&self, then: &str, mode: &str) -> Option<Node> {
        match then {
            "" | STAY => None,
            // The key would go where it already is. A binding that says so keeps it.
            NORMAL if mode == "normal" && self.switch.is_none() => None,
            NORMAL if !self.switch.as_ref().is_some_and(goes_to_normal) => Some(Node {
                arguments: vec![json!("normal")],
                ..bare("SwitchToMode")
            }),
            _ => self.switch.clone(),
        }
    }
}

/// Whether the key of `binding` runs the same actions in this mode.
fn works_in(draft: &Draft, mode: &str, binding: &Node) -> bool {
    let mut keys = keys(mode_node(draft, mode));
    let found = keys.find(|node| chord(node) == chord(binding));
    found.is_some_and(|node| do_the_same(&node, binding))
}

/// Whether two keys run the same actions. A way back to Normal mode does not count, because Normal
/// mode itself has none.
pub(super) fn do_the_same(one: &Node, other: &Node) -> bool {
    let actions = |node: &Node| {
        let switches = |node: &&Node| node.name == "SwitchToMode" && goes_to_normal(node);
        let mut others: Vec<_> = node
            .children
            .iter()
            .filter(|node| !switches(node))
            .cloned()
            .collect();
        if others.is_empty() {
            others.clone_from(&node.children);
        }
        others
    };
    actions(one) == actions(other)
}

/// The node that binds only this key, split from one with several keys if need be.
fn claim(draft: &mut Draft, mode: &str, binding: &Node) -> Result<Option<NodeId>, Error> {
    let wanted = chord(binding);
    let Some(parent) = mode_node(draft, mode) else {
        return Ok(None);
    };
    let mode_id = parent.id();
    let holds = |node: &DraftNode| {
        let node = node.node();
        let chords = node.arguments.iter().filter_map(Value::as_str);
        let mut chords = chords.map(str::parse::<KeyWithModifier>);
        chords.any(|chord| chord.ok() == wanted)
    };
    let children = parent.children().iter();
    let mut children = children
        .enumerate()
        .filter(|(_, node)| is_chord_node(&node.node().name));
    let Some((index, found)) = children.find(|(_, node)| holds(node)) else {
        return Ok(None);
    };
    let (id, node) = (found.id(), found.node());
    if node.arguments.len() == 1 {
        return Ok(Some(id));
    }
    let single = Node {
        arguments: binding.arguments.clone(),
        ..node
    };
    let change = draft
        .stage_insert(mode_id, index, single)
        .map_err(message)?;
    draft.apply(change, true).map(Some).map_err(message)
}

/// Bind a key in one mode, in place of `old`. Returns another binding of the key that has other
/// actions.
fn bind(
    draft: &mut Draft,
    mode: &str,
    old: Option<&Node>,
    node: Node,
) -> Result<Option<Node>, Error> {
    let wanted = chord(&node);
    let same_key = |other: &Node| chord(other) == wanted;
    let other = keys(mode_node(draft, mode)).find(same_key);
    let other = other.filter(|_| !old.is_some_and(same_key));
    let taken = other.filter(|other| other.children != node.children);
    let held = match old {
        Some(old) => claim(draft, mode, old)?,
        None => None,
    };
    if let Some(id) = held {
        let now = draft.entry(id).map_err(message)?.node();
        // Layers and users spell a key differently.
        let respelled = Node {
            arguments: now.arguments.clone(),
            ..node.clone()
        };
        if chord(&now) == wanted && respelled == now {
            return Ok(taken);
        }
        let change = draft.stage_replace(id, node).map_err(message)?;
        draft.apply(change, true).map_err(message)?;
        return Ok(taken);
    }
    let same = |other: Node| same_key(&other) && other.children == node.children;
    if keys(mode_node(draft, mode)).any(same) {
        return Ok(None);
    }
    let change = match mode_node(draft, mode) {
        Some(parent) => draft.stage_insert(parent.id(), parent.children().len(), node),
        None => {
            let root = draft
                .root()
                .ok_or_else(|| message("The key bindings are gone"))?;
            let mode = Node {
                children: vec![node],
                ..bare(mode)
            };
            draft.stage_insert(root.id(), root.children().len(), mode)
        },
    };
    let change = change.map_err(message)?;
    draft.apply(change, true).map_err(message)?;
    Ok(taken)
}
