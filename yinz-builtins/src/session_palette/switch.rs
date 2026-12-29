//! Switching to a session that the acting client prepares first. The client may connect to
//! another machine, so the palette asks how far it is and commits when it is ready.

use super::{
    actions::{discover_again, message, server_switch, switch_requested, Model},
    Selection,
};
use std::{cell::RefCell, rc::Rc, time::Duration};
use yinz_plugin_sdk::{
    palette::{CancelHook, Outcome, Request, Response},
    types::{
        data::ConnectToSession,
        internal_ids::SessionName,
        session_destination::{ClientReply, SwitchRequest, UNSUPPORTED_CLIENT},
    },
    Error, Host, PluginCommand, TypedReply,
};

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// One preparation. Until it is committed, every way out cancels it: an error here, and a
/// dismissal, release or disconnection through the request's hook.
struct Switch {
    id: String,
    hook: RefCell<Option<CancelHook>>,
    request: Request,
    pickers: Model,
    selection: Selection,
}

/// If the client cannot prepare a saved session, the server resurrects it,
/// whichever list it was chosen from.
pub(super) fn start(
    host: &mut Host<'_>,
    request: &Request,
    pickers: &Model,
    selection: &Selection,
    prepare: impl FnOnce(String) -> SwitchRequest,
) -> Response {
    let id = pickers.borrow_mut().next_request();
    let operation = prepare(id.clone());
    let cancelled = id.clone();
    let refresh = matches!(operation, SwitchRequest::NewRemote { .. })
        .then(|| (pickers.clone(), selection.clone()));
    let hook = request.on_cancel(host, move |host| {
        let result = send(host, SwitchRequest::Cancel(cancelled));
        // The host can have created the session before the attachment was cancelled.
        if let Some((pickers, selection)) = refresh {
            discover_again(host, &pickers, &selection);
        }
        result.map(drop)
    });
    let switch = Rc::new(Switch {
        id,
        hook: RefCell::new(hook),
        request: request.clone(),
        pickers: pickers.clone(),
        selection: selection.clone(),
    });
    let saved = match &operation {
        SwitchRequest::Prepare { target, .. } if target.saved => {
            Some(SessionName::new(&target.name))
        },
        _ => None,
    };
    let reply = send(host, operation);
    if let Some(name) = saved
        && matches!(&reply, Err(Error::Host(reason)) if reason.contains(UNSUPPORTED_CLIENT))
    {
        switch.forget(host);
        return server_switch(
            host,
            ConnectToSession {
                name: Some(name),
                ..Default::default()
            },
        );
    }
    advance(host, &switch, reply)
}

fn advance(
    host: &mut Host<'_>,
    switch: &Rc<Switch>,
    reply: Result<ClientReply, Error>,
) -> Response {
    let failure = match reply {
        Ok(ClientReply::Pending) => match wait(host, switch) {
            Ok(outcome) => return Ok(outcome),
            Err(error) => error,
        },
        Ok(ClientReply::Ready) => match send(host, SwitchRequest::Commit(switch.id.clone())) {
            Ok(ClientReply::Complete) => {
                switch.forget(host);
                return switch_requested();
            },
            Ok(_) => message("Unexpected session switch result"),
            Err(error) => error,
        },
        Ok(_) => message("Unexpected session switch result"),
        Err(error) => error,
    };
    switch.abandon(host);
    Err(failure)
}

fn wait(host: &mut Host<'_>, switch: &Rc<Switch>) -> Response {
    let switch = switch.clone();
    let task = host.sleep_with_result(POLL_INTERVAL, move |host, woke| {
        // The hook has already cancelled the preparation.
        if switch.request.cancelled() {
            return Ok(());
        }
        let reply = woke.and_then(|()| send(host, SwitchRequest::Status(switch.id.clone())));
        let result = advance(host, &switch, reply).map_err(Error::into_user);
        switch.request.finish(host, result)
    })?;
    Ok(Outcome::Pending(task))
}

impl Switch {
    fn forget(&self, host: &mut Host<'_>) {
        if let Some(hook) = self.hook.take() {
            self.request.remove_hook(host, hook);
        }
    }

    fn abandon(&self, host: &mut Host<'_>) {
        self.forget(host);
        if let Err(error) = send(host, SwitchRequest::Cancel(self.id.clone())) {
            host.log(&format!("Session switch cleanup failed: {error}"));
        }
        discover_again(host, &self.pickers, &self.selection);
    }
}

pub(super) fn send(host: &mut Host<'_>, request: SwitchRequest) -> Result<ClientReply, Error> {
    let command = PluginCommand::SwitchSessionDestination(request);
    host.call(command, |reply| match reply {
        TypedReply::SessionSwitch(reply) => Some(reply),
        _ => None,
    })
}
