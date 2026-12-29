//! The client owns slots, including those missing from discovery. Keep the exact
//! contents shown to the user through each callback, down to the final edit.
use super::super::{excerpt, ssh_display_alias, Assignment, HOST_COST};
use super::*;
use std::{cell::Cell, collections::HashMap};
use yinz_plugin_sdk::types::session_destination::{Bookmark, Destination, Inventory};

const TITLE: &str = "Manage session bookmarks";

pub(super) fn manage(pickers: &Model) -> Choice {
    let pickers = pickers.clone();
    action(
        "manage-bookmarks",
        "Manage session bookmarks…",
        move |_, _| {
            let refresh = Cell::new(true);
            let pickers = pickers.clone();
            Ok(list(
                TITLE,
                Rc::new(move |host| {
                    let inventory = read(
                        host,
                        SwitchRequest::ManageBookmarks {
                            refresh: refresh.replace(false),
                        },
                    )?;
                    Ok(slots(&pickers, &inventory))
                }),
            ))
        },
    )
}

fn read(host: &mut Host<'_>, request: SwitchRequest) -> Result<Inventory, Error> {
    let ClientReply::Inventory(inventory) = switch::send(host, request)? else {
        return Err(message("Unexpected bookmark list result"));
    };
    Ok(inventory)
}

fn machine(bookmark: &Bookmark) -> &str {
    match &bookmark.destination {
        Destination::Remote(alias) => ssh_display_alias(alias),
        other => other.label(),
    }
}

fn full_label(bookmark: &Bookmark) -> String {
    format!(
        "{} · {} / {}",
        bookmark.slot,
        machine(bookmark),
        bookmark.name
    )
}

struct Labels(HashMap<String, String>);

impl Labels {
    fn new(bookmarks: &[Bookmark]) -> Self {
        let aliases = bookmarks
            .iter()
            .map(machine)
            .filter(|alias| excerpt::cost(alias) > HOST_COST)
            .map(str::to_owned)
            .collect();
        Self(excerpt::excerpts(aliases, HOST_COST))
    }

    fn label(&self, slot: u8, bookmark: Option<&Bookmark>) -> String {
        let Some(bookmark) = bookmark else {
            return format!("{slot} · Empty");
        };
        let machine = machine(bookmark);
        let host = self.0.get(machine).map_or(machine, String::as_str);
        format!("{slot} · {host} / {}", bookmark.name)
    }
}

fn editable_slots(reserved: bool) -> std::ops::RangeInclusive<u8> {
    (if reserved { 2 } else { 1 })..=9
}

fn slots(pickers: &Model, inventory: &Inventory) -> Vec<Entry> {
    let list = Rc::new(inventory.bookmarks.clone());
    let labels = Labels::new(&list);
    let reserved = inventory.supports_reserved_local_bookmark;
    editable_slots(reserved)
        .map(|slot| {
            let expected = list.iter().find(|b| b.slot == slot).cloned();
            let label = labels.label(slot, expected.as_ref());
            let status = expected.as_ref().map_or("", |b| {
                inventory
                    .entries
                    .iter()
                    .find(|entry| {
                        entry.destination == b.destination && entry.name.as_ref() == Some(&b.name)
                    })
                    .map_or("Offline", |entry| entry.status.as_str())
            });
            let search = expected
                .as_ref()
                .map_or_else(|| label.clone(), |b| format!("{} {status}", full_label(b)));
            let list = list.clone();
            let pickers = pickers.clone();
            let mut choice = action(&slot.to_string(), &label, move |_, request| {
                let assignment = Assignment {
                    manager: request.scope().view,
                    slot,
                    expected: expected.clone(),
                };
                Ok(menu(&pickers, assignment, &list, reserved))
            });
            choice.description = display(status, DESCRIPTION_CHARS);
            Entry { search, choice }
        })
        .collect()
}

fn menu(pickers: &Model, assignment: Assignment, list: &[Bookmark], reserved: bool) -> Outcome {
    let pickers = pickers.clone();
    let label = if assignment.expected.is_some() {
        "Change session…"
    } else {
        "Assign session…"
    };
    let assign = assignment.clone();
    let mut actions = vec![action("assign", label, move |host, request| {
        let (source, replaced) = pickers.borrow_mut().open_for(
            host.actor(),
            request.scope(),
            Kind::Sessions,
            Some(assign.clone()),
        );
        cancel_discovery(host, replaced);
        Ok(Outcome::View(Page::Actions(destinations(
            &pickers, source, "",
        ))))
    })];
    let title = match assignment.expected {
        Some(bookmark) => {
            let to = assignment.manager;
            let from = bookmark.clone();
            let list = list.to_vec();
            actions.push(action("move", "Move to…", move |_, _| {
                Ok(move_to(&list, &from, to, reserved))
            }));
            let title = display(&full_label(&bookmark), LABEL_CHARS);
            actions.push(action("remove", "Remove…", move |_, _| {
                remove(&bookmark, Some(to))
            }));
            title
        },
        None => format!("Bookmark {}", assignment.slot),
    };
    Outcome::View(Page::Actions(ActionList {
        title,
        actions,
        ..Default::default()
    }))
}

fn move_to(list: &[Bookmark], from: &Bookmark, to: u64, reserved: bool) -> Outcome {
    let labels = Labels::new(list);
    let actions = editable_slots(reserved)
        .filter(|slot| *slot != from.slot)
        .map(|slot| {
            let expected = list.iter().find(|b| b.slot == slot).cloned();
            let label = labels.label(slot, expected.as_ref());
            let swapped = expected.is_some();
            let bookmark = from.clone();
            let mut row = action(&slot.to_string(), &label, move |host, _| {
                let request = SwitchRequest::MoveBookmark {
                    bookmark: bookmark.clone(),
                    slot,
                    expected: expected.clone(),
                };
                edit(
                    host,
                    request,
                    Some(to),
                    if swapped {
                        "Bookmarks swapped"
                    } else {
                        "Bookmark moved"
                    },
                )
            });
            if swapped {
                row.description = format!("Swap with bookmark {}", from.slot);
            }
            row
        })
        .collect();
    Outcome::View(Page::Actions(ActionList {
        title: format!("Move bookmark {} to", from.slot),
        actions,
        ..Default::default()
    }))
}

pub(super) fn assign(host: &mut Host<'_>, assignment: &Assignment, bookmark: Bookmark) -> Response {
    let request = SwitchRequest::AssignBookmark {
        bookmark,
        expected: assignment.expected.clone(),
    };
    edit(host, request, Some(assignment.manager), "Bookmark saved")
}

pub(super) fn removable(host: &mut Host<'_>) -> Result<Vec<Entry>, Error> {
    let inventory = read(host, SwitchRequest::ListBookmarks)?;
    let editable = editable_slots(inventory.supports_reserved_local_bookmark);
    let mut list = inventory.bookmarks;
    list.retain(|b| editable.contains(&b.slot));
    list.sort_by_key(|b| b.slot);
    let labels = Labels::new(&list);
    Ok(list
        .into_iter()
        .map(|bookmark| {
            let label = labels.label(bookmark.slot, Some(&bookmark));
            let search = full_label(&bookmark);
            let mut row = entry(&bookmark.slot.to_string(), &label, move |_| {
                remove(&bookmark, None)
            });
            row.search = search;
            row
        })
        .collect())
}

fn remove(bookmark: &Bookmark, manager: Option<u64>) -> Response {
    let title = format!(
        "Remove bookmark {}?",
        escape_literal(&single_line(&full_label(bookmark)))
    );
    let expected = bookmark.clone();
    let mut form = form(&title, vec![], "Remove bookmark", move |host, _| {
        edit(
            host,
            SwitchRequest::RemoveBookmark(expected.clone()),
            manager,
            "Bookmark removed",
        )
    });
    form.confirmation = true;
    Ok(Outcome::View(Page::Form(form)))
}

fn edit(
    host: &mut Host<'_>,
    request: SwitchRequest,
    manager: Option<u64>,
    notification: &str,
) -> Response {
    match switch::send(host, request)? {
        ClientReply::Complete => match manager {
            Some(to) => Ok(Outcome::Return {
                to,
                notification: Some(notification.into()),
                view: None,
            }),
            None => complete(notification),
        },
        _ => Err(message("Unexpected bookmark edit result")),
    }
}
