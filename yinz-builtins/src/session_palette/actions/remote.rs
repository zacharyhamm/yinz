//! A form submission owns the named listing until the results source takes it over.
use super::super::{excerpt, ssh_display_alias, HOST_COST};
use super::*;
use yinz_plugin_sdk::types::session_destination::{Destination, SwitchTarget, LOADING};

pub(super) fn prompt(pickers: Model, selection: Selection) -> Response {
    let mut prompt = form(
        "Connect to host",
        vec![field(text("host", "SSH host", Input::default()))?],
        "List sessions",
        move |host, request| {
            let alias = value(&request, "host").to_owned();
            if alias.trim().is_empty() {
                return Err(message("Enter an SSH host name or alias"));
            }
            let id = pickers.borrow_mut().next_request();
            let cancel = id.clone();
            request.on_cancel(host, move |host| cancel_listing(host, cancel));
            Rc::new(Listing {
                id,
                alias,
                pickers: pickers.clone(),
                selection: selection.clone(),
            })
            .poll(host, &request, Ok(()))
        },
    );
    prompt.description = "Confirm the host in your native window before SSH starts.".into();
    Ok(Outcome::View(Page::Form(prompt)))
}

fn cancel_listing(host: &mut Host<'_>, id: String) -> Result<(), Error> {
    switch::send(host, SwitchRequest::Cancel(id)).map(drop)
}

struct Listing {
    id: String,
    alias: String,
    pickers: Model,
    selection: Selection,
}

impl Listing {
    fn poll(
        self: &Rc<Self>,
        host: &mut Host<'_>,
        request: &Request,
        woke: Result<(), Error>,
    ) -> Response {
        let result = woke.and_then(|()| self.advance(host, request));
        if result.is_err()
            && let Err(error) = cancel_listing(host, self.id.clone())
        {
            host.log(&format!("Remote listing cleanup failed: {error}"));
        }
        result
    }

    fn advance(self: &Rc<Self>, host: &mut Host<'_>, request: &Request) -> Response {
        let reply = switch::send(
            host,
            SwitchRequest::ListRemote {
                id: self.id.clone(),
                host: self.alias.clone(),
            },
        )
        .map_err(|error| {
            message(&format!(
                "Cannot list sessions. Edit or retry. {}",
                error.into_user()
            ))
        })?;
        let Some(names) = listed_names(reply, &self.id, &self.alias)? else {
            let listing = self.clone();
            let request = request.clone();
            let task = host.sleep_with_result(switch::POLL_INTERVAL, move |host, woke| {
                if request.cancelled() {
                    return Ok(());
                }
                let result = listing.poll(host, &request, woke);
                request.finish(host, result)
            })?;
            return Ok(Outcome::Pending(task));
        };
        let listing = self.clone();
        let alias = excerpt::head(ssh_display_alias(&self.alias), HOST_COST);
        let collect: Collect = Rc::new(move |_| {
            Ok(names
                .iter()
                .enumerate()
                .map(|(index, name)| listing.row(index, &alias, name))
                .collect())
        });
        // Only the first page owns the listing. Paging and preparing a switch
        // both need the window to retain the confirmed set of names.
        let mut page = results("Remote sessions", &collect, Position::default());
        let id = self.id.clone();
        page.source = page
            .source
            .map(|source| source.on_close(move |host| cancel_listing(host, id)));
        Ok(Outcome::View(Page::Actions(page)))
    }

    fn row(self: &Rc<Self>, index: usize, alias: &str, name: &str) -> Entry {
        let listing = self.clone();
        let name = name.to_owned();
        let label = format!("{alias} / {name}");
        Entry {
            search: format!("{} / {name} Running", ssh_display_alias(&self.alias)),
            choice: action(&format!("remote:{index}"), &label, move |host, request| {
                switch::start(host, &request, &listing.pickers, &listing.selection, |id| {
                    SwitchRequest::Prepare {
                        id,
                        target: SwitchTarget {
                            destination: Destination::Remote(listing.alias.clone()),
                            name: name.clone(),
                            saved: false,
                        },
                    }
                })
            }),
        }
    }
}

fn listed_names(
    reply: ClientReply,
    expected: &str,
    alias: &str,
) -> Result<Option<Vec<String>>, Error> {
    let ClientReply::RemoteSessions { id, host, entries } = reply else {
        return Err(message("Unexpected remote session listing"));
    };
    let destination = Destination::Remote(alias.into());
    if id != expected
        || host != alias
        || entries.iter().any(|entry| entry.destination != destination)
    {
        return Err(message("Remote session listing changed. Retry."));
    }
    if entries
        .iter()
        .any(|entry| entry.name.is_none() && entry.status == LOADING)
    {
        return Ok(None);
    }
    let names: Vec<_> = entries
        .into_iter()
        .filter(|entry| !entry.saved)
        .filter_map(|entry| entry.name)
        .collect();
    if names.is_empty() {
        return Err(message("No live sessions on this host. Edit or retry."));
    }
    Ok(Some(names))
}
