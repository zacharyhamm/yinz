use super::*;
use crate::{
    deferred::Tasks,
    types::pick::{PickKind, PickOptions},
    v1::Role,
    Actor, Error, TaskId,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

pub type Values = BTreeMap<String, String>;
pub type Response = Result<Outcome, Error>;
type Callback = Rc<dyn Fn(&mut Host<'_>, Request) -> Response>;
type Cleanup = Box<dyn FnOnce(&mut Host<'_>) -> Result<(), Error>>;

/// Reusable root or nested source. Read the query and viewport from the request.
pub struct Source {
    callback: Callback,
    close: Option<Cleanup>,
}
impl Source {
    pub fn new(f: impl Fn(&mut Host<'_>, Request) -> Response + 'static) -> Self {
        Self {
            callback: Rc::new(f),
            close: None,
        }
    }
    pub fn on_close(
        mut self,
        f: impl FnOnce(&mut Host<'_>) -> Result<(), Error> + 'static,
    ) -> Self {
        self.close = Some(Box::new(f));
        self
    }
}
#[derive(Clone)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub description: String,
    pub aliases: Vec<String>,
    pub cells: Option<Vec<String>>,
    /// The row reports a state and is not a destination: the palette does not highlight it by
    /// itself, and choosing it shows its description, or its label without one.
    pub status: bool,
    /// An error from an earlier choice that a source's reply makes out of date, and what to
    /// show instead, if anything.
    pub resolves: Option<ResolvedError>,
    callback: Callback,
}
impl Choice {
    pub fn new(
        id: &str,
        label: &str,
        f: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: String::new(),
            aliases: vec![],
            cells: None,
            status: false,
            resolves: None,
            callback: Rc::new(f),
        }
    }
}
#[derive(Default)]
pub struct ActionList {
    pub title: String,
    pub description: String,
    pub actions: Vec<Choice>,
    pub columns: Vec<Column>,
    pub initial_query: String,
    pub source: Option<Source>,
}
pub struct Form {
    pub title: String,
    pub description: String,
    pub fields: Vec<Field>,
    pub actions: Vec<Choice>,
    pub submit_label: String,
    pub confirmation: bool,
    submit: Callback,
}
impl Form {
    pub fn new(
        title: &str,
        fields: Vec<Field>,
        submit: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            description: String::new(),
            fields,
            actions: vec![],
            submit_label: "Submit".into(),
            confirmation: false,
            submit: Rc::new(submit),
        }
    }
}
pub enum Page {
    Actions(ActionList),
    Form(Form),
    Text { title: String, text: String },
}
pub enum Outcome {
    Actions(Vec<Choice>),
    View(Page),
    Complete {
        notification: String,
        view: Option<Page>,
    },
    /// Go back to the open view `to`, a `view` from an earlier [`Request::scope`], and refresh
    /// it with its search and selection kept. `view` then opens on top of it.
    Return {
        to: u64,
        notification: Option<String>,
        view: Option<Page>,
    },
    Fields(Values),
    Close,
    Pending(TaskId),
}
pub enum Root {
    Static(Vec<Choice>),
    Dynamic(Source),
}
struct Provider {
    actor: Actor,
    id: String,
    source: Source,
}
/// Removing a provider is explicit. Dropping this token leaves it registered.
#[derive(Clone)]
pub struct Registration(String, u64);
impl Registration {
    pub fn unregister(&self, h: &mut Host<'_>) -> Result<(), Error> {
        if self.1 != h.tasks.driver {
            return Err(Error::local("foreign palette registration"));
        }
        let Some(provider) = h.tasks.palette.providers.get(&self.0) else {
            return Ok(());
        };
        let actor = provider.actor.clone();
        // The screen accepts resume only while the execution is pending.
        let suspended: Vec<_> = h
            .tasks
            .palette
            .pending
            .values()
            .map(|p| &p.request)
            .filter(|r| r.scope.registration == self.0 && r.suspended.get())
            .cloned()
            .collect();
        let removed = suspended
            .iter()
            .try_for_each(|r| h.as_actor(&r.actor, |h| r.suspend(h, false)))
            .and_then(|()| h.as_actor(&actor, |h| h.palette_unregister(&self.0)));
        if let Err(error) = removed {
            for r in suspended {
                if let Err(e) = h.as_actor(&r.actor, |h| r.suspend(h, true)) {
                    h.log(&format!("Failed to restore palette suspension: {e}"));
                }
            }
            return Err(error);
        }
        let hooks = h.tasks.remove_provider(&self.0);
        h.run_hooks(hooks);
        Ok(())
    }
}
/// Register a parent provider. The first success replaces raw palette delivery
/// for this driver, including after every provider has been unregistered.
pub fn register(
    h: &mut Host<'_>,
    id: &str,
    title: &str,
    root: Root,
) -> Result<Registration, Error> {
    if !matches!(h.context.role, Role::Parent) || h.tasks.palette.stopped || h.cleanup {
        return Err(Error::local("palette requires a live parent"));
    }
    if h.tasks.palette.registration(id).is_some() {
        return Err(Error::local("palette provider already registered"));
    }
    let static_actions = matches!(root, Root::Static(_));
    let source = match root {
        Root::Static(actions) => Source::new(move |_, _| Ok(Outcome::Actions(actions.clone()))),
        Root::Dynamic(source) => source,
    };
    let token = h.tasks.palette.token();
    let command = Host::palette_registration(id, title, &token, static_actions);
    h.register_managed_palette(command)?;
    h.tasks.palette.managed = true;
    h.tasks.palette.providers.insert(
        token.clone(),
        Provider {
            actor: h.actor.clone(),
            id: id.into(),
            source,
        },
    );
    Ok(Registration(token, h.tasks.driver))
}

#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) managed: bool,
    stopped: bool,
    serial: u64,
    providers: HashMap<String, Provider>,
    handles: HashMap<String, Handle>,
    pending: HashMap<Key, Pending>,
}
impl Registry {
    pub(crate) fn registration(&self, id: &str) -> Option<String> {
        self.providers
            .iter()
            .find(|(_, p)| p.id == id)
            .map(|(token, _)| token.clone())
    }
    fn token(&mut self) -> String {
        self.serial += 1;
        format!("palette:{}", self.serial)
    }
}
#[derive(Clone, Hash, PartialEq, Eq)]
struct Key(u32, Option<String>, Scope);
impl Key {
    fn new(actor: &Actor, scope: &Scope) -> Self {
        Self(actor.id, actor.generation.clone(), scope.clone())
    }
}
struct Handle {
    actor: Actor,
    scope: Scope,
    source: Source,
    discover: bool,
}
struct Pending {
    request: Rc<Invocation>,
    task: Option<TaskId>,
    hooks: Vec<Option<Cleanup>>,
}
pub(crate) struct Invocation {
    actor: Actor,
    scope: Scope,
    discover: bool,
    before: Cell<Option<u64>>,
    cancelled: Cell<bool>,
    suspended: Cell<bool>,
    closed: Cell<bool>,
}
/// Move this into a deferred callback and call finish with its result.
#[derive(Clone)]
pub struct Request {
    pub context: Context,
    pub query: String,
    pub values: Option<Values>,
    inner: Rc<Invocation>,
}
pub struct CancelHook(std::rc::Weak<Invocation>, usize);
impl Request {
    pub fn scope(&self) -> &Scope {
        &self.inner.scope
    }
    pub fn cancelled(&self) -> bool {
        self.inner.cancelled.get()
    }
    pub fn on_cancel(
        &self,
        h: &mut Host<'_>,
        f: impl FnOnce(&mut Host<'_>) -> Result<(), Error> + 'static,
    ) -> Option<CancelHook> {
        let p = self.inner.live(h.tasks)?;
        p.hooks.push(Some(Box::new(f)));
        Some(CancelHook(Rc::downgrade(&self.inner), p.hooks.len() - 1))
    }
    pub fn remove_hook(&self, h: &mut Host<'_>, hook: CancelHook) {
        if hook.0.ptr_eq(&Rc::downgrade(&self.inner))
            && let Some(slot) = self
                .inner
                .live(h.tasks)
                .and_then(|p| p.hooks.get_mut(hook.1))
        {
            *slot = None;
        }
    }
    pub fn suspend(&self, h: &mut Host<'_>, suspended: bool) -> Result<(), Error> {
        self.inner.suspend(h, suspended)
    }
    /// Settle once, or chain another fresh task using Pending.
    pub fn finish(&self, h: &mut Host<'_>, result: Response) -> Result<(), Error> {
        self.inner.finish(h, result)
    }
    pub fn close(&self, h: &mut Host<'_>) -> Result<(), Error> {
        self.inner.executing(h)?;
        if !self.inner.closed.get() {
            self.suspend(h, false)?;
            h.palette_close(self.scope().clone())?;
            self.inner.closed.set(true);
        }
        Ok(())
    }
}
impl Invocation {
    fn key(&self) -> Key {
        Key::new(&self.actor, &self.scope)
    }
    fn live<'a>(&self, t: &'a mut Tasks) -> Option<&'a mut Pending> {
        t.palette
            .pending
            .get_mut(&self.key())
            .filter(|p| std::ptr::eq(p.request.as_ref(), self))
    }
    fn executing(&self, h: &mut Host<'_>) -> Result<(), Error> {
        if self.discover || self.live(h.tasks).is_none() || h.actor != &self.actor {
            return Err(Error::local("expected pending palette execution"));
        }
        Ok(())
    }
    fn suspend(&self, h: &mut Host<'_>, suspended: bool) -> Result<(), Error> {
        self.executing(h)?;
        if !self.closed.get() && self.suspended.get() != suspended {
            h.palette_suspend(self.scope.clone(), suspended)?;
            self.suspended.set(suspended);
        }
        Ok(())
    }
    pub(crate) fn cancel(&self, h: &mut Host<'_>) -> Result<(), Error> {
        if self.live(h.tasks).is_some()
            && let Some(p) = h.tasks.palette.pending.remove(&self.key())
        {
            let hooks = h.tasks.cancel_pending(p);
            let result = h.as_actor(&self.actor, |h| {
                self.settle(h, Err(Error::local("palette request cancelled")))
            });
            h.run_hooks(hooks);
            return result;
        }
        Ok(())
    }
    pub(crate) fn discard(&self, t: &mut Tasks) {
        if self.live(t).is_some() {
            self.cancelled.set(true);
            t.palette.pending.remove(&self.key());
        }
    }
    pub(crate) fn begin(&self, t: &mut Tasks) {
        self.before.set(Some(t.serial()));
        if let Some(p) = self.live(t) {
            p.task = None;
        }
    }
    pub(crate) fn after_callback(
        self: &Rc<Self>,
        h: &mut Host<'_>,
        result: Result<(), Error>,
    ) -> Result<(), Error> {
        if self.live(h.tasks).is_some_and(|p| p.task.is_none()) {
            return self.finish(
                h,
                Err(result
                    .err()
                    .unwrap_or_else(|| Error::local("unfinished palette callback"))),
            );
        }
        self.before.set(None);
        result
    }
    fn finish(self: &Rc<Self>, h: &mut Host<'_>, mut result: Response) -> Result<(), Error> {
        if h.actor != &self.actor {
            return Ok(());
        }
        // A stale finish from a cleanup hook must not consume the outer callback's marker.
        let Some(before) = self.before.get() else {
            return Ok(());
        };
        if self.live(h.tasks).is_none_or(|p| p.task.is_some()) {
            if self.cancelled.get()
                && let Ok(Outcome::Pending(id)) = result
            {
                h.tasks.revoke_fresh_palette(id, before, h.actor);
            }
            return Ok(());
        }
        self.before.set(None);
        if let Ok(Outcome::Pending(id)) = result {
            match h.tasks.bind_palette(id, before, h.actor, self.clone()) {
                Ok(()) => {
                    if let Some(p) = self.live(h.tasks) {
                        p.task = Some(id);
                    }
                    return Ok(());
                },
                Err(e) => result = Err(e),
            }
        }
        h.tasks.palette.pending.remove(&self.key());
        self.settle(h, result)
    }
    fn settle(&self, h: &mut Host<'_>, result: Response) -> Result<(), Error> {
        if self.suspended.get() && !resume(h, &self.scope)? {
            return Ok(());
        }
        let mut stage = Stage {
            registry: &mut h.tasks.palette,
            request: self,
            handles: vec![],
        };
        let reply = result
            .and_then(|out| stage.wire(out))
            .and_then(|reply| {
                // Users see the limit itself, as when the host checks a reply.
                reply.validate().map_err(Error::Message)?;
                Ok(reply)
            })
            .map_err(clean_error);
        let handles = stage.handles;
        if self.closed.get()
            && let Err(reason) = &reply
        {
            h.log(&format!("Palette callback failed after close: {reason}"));
        }
        let valid = reply.is_ok();
        let sent = h.palette_reply(self.scope.clone(), reply);
        if valid && sent.is_ok() {
            h.tasks.palette.handles.extend(handles);
        } else {
            h.run_hooks(handles.into_iter().filter_map(|(_, entry)| entry.cleanup()));
        }
        sent
    }
}

// Resume must precede the terminal reply. After a failed resume, recover
// visibility while the screen still recognizes the scope, then report failure.
fn resume(h: &mut Host<'_>, scope: &Scope) -> Result<bool, Error> {
    if let Err(error) = h.palette_suspend(scope.clone(), false) {
        h.palette_suspend(scope.clone(), false)?;
        h.palette_reply(scope.clone(), Err(clean_error(error)))?;
        return Ok(false);
    }
    Ok(true)
}

fn clean_error(error: Error) -> String {
    sanitize(
        &error
            .to_string()
            .replace(['\r', '\n', '\t', '\u{2028}', '\u{2029}'], " "),
    )
    .trim()
    .chars()
    .take(2048)
    .collect()
}

struct Stage<'a> {
    registry: &'a mut Registry,
    request: &'a Invocation,
    handles: Vec<(String, Handle)>,
}
impl Stage<'_> {
    fn handle(&mut self, source: Source, discover: bool) -> String {
        let token = self.registry.token();
        self.handles.push((
            token.clone(),
            Handle {
                actor: self.request.actor.clone(),
                scope: self.request.scope.clone(),
                source,
                discover,
            },
        ));
        token
    }
    fn execute(&mut self, callback: Callback) -> String {
        self.handle(
            Source {
                callback,
                close: None,
            },
            false,
        )
    }
    fn actions(&mut self, choices: Vec<Choice>) -> Vec<Action> {
        choices
            .into_iter()
            .map(
                |Choice {
                     id,
                     label,
                     description,
                     aliases,
                     cells,
                     status,
                     resolves,
                     callback,
                 }| Action {
                    id,
                    label,
                    description,
                    aliases,
                    cells,
                    status,
                    resolves,
                    handle: self.execute(callback),
                },
            )
            .collect()
    }
    fn page(&mut self, page: Page) -> View {
        match page {
            Page::Text { title, text } => View::Text { title, text },
            Page::Actions(ActionList {
                title,
                description,
                actions,
                columns,
                source,
                initial_query,
            }) => View::Actions {
                title,
                description,
                actions: self.actions(actions),
                columns,
                source: source.map(|s| self.handle(s, true)),
                initial_query,
            },
            Page::Form(Form {
                title,
                description,
                fields,
                mut actions,
                submit_label,
                confirmation,
                submit,
            }) => {
                actions.extend(browse(&fields));
                View::Form {
                    title,
                    description,
                    fields,
                    actions: self.actions(actions),
                    submit_label,
                    confirmation,
                    handle: self.execute(submit),
                }
            },
        }
    }
    fn wire(&mut self, out: Outcome) -> Result<Reply, Error> {
        if self.request.discover != matches!(out, Outcome::Actions(_)) {
            return Err(Error::local("wrong palette reply for request"));
        }
        let closed = self.request.closed.get();
        Ok(match out {
            Outcome::Complete { notification, view } => Reply::Complete {
                notification,
                view: view.filter(|_| !closed).map(|v| self.page(v)),
            },
            Outcome::Return {
                notification: Some(notification),
                ..
            } if closed => Reply::Complete {
                notification,
                view: None,
            },
            _ if closed => Reply::Close,
            Outcome::Return {
                to,
                notification,
                view,
            } => Reply::Return {
                to,
                notification: notification.unwrap_or_default(),
                view: view.map(|v| self.page(v)),
            },
            Outcome::Actions(choices) => Reply::Actions {
                actions: self.actions(choices),
            },
            Outcome::Fields(values) => Reply::Fields { values },
            Outcome::View(page) => Reply::View {
                view: self.page(page),
            },
            Outcome::Close => Reply::Close,
            Outcome::Pending(_) => return Err(Error::local("unbound palette task")),
        })
    }
}

/// A button for each field that takes a path. It names its field if there are others to type in.
fn browse(fields: &[Field]) -> Vec<Choice> {
    let paths = fields.iter().filter_map(|field| match field {
        Field::Directory { label, .. } => Some((PickKind::Directory, label, field.id())),
        Field::Input { label, options, .. } => match options.kind.as_str() {
            "directory" => Some((PickKind::Directory, label, field.id())),
            "file" => Some((PickKind::File, label, field.id())),
            _ => None,
        },
        _ => None,
    });
    let typed = fields
        .iter()
        .filter(|field| !matches!(field, Field::Choice { .. }));
    let named = typed.count() > 1;
    paths
        .map(|(kind, label, id)| {
            let button = if named {
                format!("Browse… ({label})")
            } else {
                "Browse…".into()
            };
            browse_button(kind, &button, id.to_owned())
        })
        .collect()
}

fn browse_button(kind: PickKind, label: &str, id: String) -> Choice {
    Choice::new(&format!("browse:{id}"), label, move |h, mut request| {
        let id = id.clone();
        let mut values = request.values.take().unwrap_or_default();
        let roots = values
            .get(&id)
            .and_then(|path| match kind {
                PickKind::Directory => Some(path.as_str()),
                PickKind::File => path.rfind('/').map(|end| &path[..=end]),
            })
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.into()]);
        // Users see the picker's own words. Only the returned copy loses its prefix.
        request.suspend(h, true).map_err(Error::into_user)?;
        h.pick(
            PickOptions {
                kind,
                roots,
                extensions: None,
                hidden: None,
                timeout_ms: None,
            },
            move |h, result| {
                request.finish(
                    h,
                    result
                        .map(|path| {
                            if let Some(path) = path {
                                values.insert(id, path);
                            }
                            Outcome::Fields(values)
                        })
                        .map_err(Error::Message),
                )
            },
        )
        .map(Outcome::Pending)
        .map_err(Error::into_user)
    })
}

type Hook = (Actor, Cleanup);
impl Handle {
    fn cleanup(self) -> Option<Hook> {
        Some((self.actor, self.source.close?))
    }
}
impl Tasks {
    fn remove_provider(&mut self, token: &str) -> Vec<Hook> {
        let Some(provider) = self.palette.providers.remove(token) else {
            return vec![];
        };
        self.release_palette(&provider.actor);
        let mut hooks = self.forget(
            |_, s, _| s.registration == token,
            |entry| entry.scope.registration == token,
        );
        if let Some(close) = provider.source.close {
            hooks.push((provider.actor, close));
        }
        hooks
    }
    pub(crate) fn stop_palette(&mut self) -> Vec<Hook> {
        self.palette.stopped = true;
        let mut hooks = self.forget(|_, _, _| true, |_| true);
        for provider in std::mem::take(&mut self.palette.providers).into_values() {
            self.release_palette(&provider.actor);
            if let Some(close) = provider.source.close {
                hooks.push((provider.actor, close));
            }
        }
        hooks
    }
    fn forget(
        &mut self,
        task: impl Fn(&Actor, &Scope, bool) -> bool,
        handle: impl Fn(&Handle) -> bool,
    ) -> Vec<Hook> {
        let mut hooks = vec![];
        let removed: Vec<_> = self
            .palette
            .pending
            .extract_if(|_, p| {
                let i = &p.request;
                task(&i.actor, &i.scope, i.closed.get())
            })
            .collect();
        for (_, p) in removed {
            hooks.extend(self.cancel_pending(p));
        }
        hooks.extend(
            self.palette
                .handles
                .extract_if(|_, e| handle(e))
                .filter_map(|(_, e)| e.cleanup()),
        );
        hooks
    }
    fn cancel_pending(&mut self, p: Pending) -> Vec<Hook> {
        p.request.cancelled.set(true);
        if let Some(id) = p.task {
            self.revoke_palette(id);
        }
        p.hooks
            .into_iter()
            .flatten()
            .map(|f| (p.request.actor.clone(), f))
            .collect()
    }
    pub(crate) fn clean_palette(&mut self, actor: &Actor, m: &Message) -> Vec<Hook> {
        match m {
            Message::Release { handles } => handles
                .iter()
                .filter_map(|token| {
                    if &self.palette.handles.get(token)?.actor != actor {
                        return None;
                    }
                    self.palette.handles.remove(token)?.cleanup()
                })
                .collect(),
            Message::Dismiss { opening } => self.forget(
                |a, s, closed| a == actor && s.opening == *opening && !closed,
                |e| &e.actor == actor && e.scope.opening == *opening,
            ),
            // A request that closed its palette has only its completion left to report, and
            // work such as a launch that follows a save. Detaching must not drop either.
            Message::Disconnect => {
                self.forget(|a, _, closed| a == actor && !closed, |e| &e.actor == actor)
            },
            Message::Cancel { scope }
            | Message::Execute { scope, .. }
            | Message::Discover { scope, .. } => {
                let Some(p) = self.palette.pending.remove(&Key::new(actor, scope)) else {
                    return vec![];
                };
                self.cancel_pending(p)
            },
        }
    }
}
impl Host<'_> {
    fn as_actor<T>(&mut self, actor: &Actor, f: impl FnOnce(&mut Host<'_>) -> T) -> T {
        let mut scoped = Host {
            actor,
            context: self.context,
            wire: self.wire,
            display: self.display,
            log: self.log,
            tasks: self.tasks,
            cleanup: self.cleanup,
            redraw: false,
            frame: None,
        };
        let result = f(&mut scoped);
        self.redraw |= scoped.redraw;
        result
    }
    fn run_hooks(&mut self, hooks: impl IntoIterator<Item = Hook>) {
        for (actor, f) in hooks {
            if let Err(e) = self.as_actor(&actor, f) {
                self.log(&format!("Palette cleanup failed: {e}"));
            }
        }
    }
    pub(crate) fn shutdown_palette(&mut self) {
        let hooks = self.tasks.stop_palette();
        self.run_hooks(hooks);
    }
}

pub(crate) fn dispatch(h: &mut Host<'_>, message: Message) -> Result<(), Error> {
    let suspended = matches!(&message, Message::Execute { scope, .. }
        if h.tasks.palette.pending.get(&Key::new(h.actor, scope)).is_some_and(|p|p.request.suspended.get()));
    let hooks = h.tasks.clean_palette(h.actor, &message);
    // The host accepts only one active picker per client.
    if let Err(error) = h.flush_picks() {
        h.log(&format!("Palette picker cleanup failed: {error}"));
    }
    h.run_hooks(hooks);
    let (scope, context, query, values, handle, discover) = match message {
        Message::Discover {
            scope,
            context,
            query,
            source,
        } => (scope, context, query, None, source, true),
        Message::Execute {
            scope,
            context,
            handle,
            values,
        } => (scope, context, String::new(), values, Some(handle), false),
        _ => return Ok(()),
    };
    if suspended && !resume(h, &scope)? {
        return Ok(());
    }
    let registry = &mut h.tasks.palette;
    if registry.pending.len() >= 4096 {
        return h.palette_reply(scope, Err("too many pending palette operations".into()));
    }
    let callback = registry
        .providers
        .get(&scope.registration)
        .and_then(|provider| match handle {
            None => Some(provider.source.callback.clone()),
            Some(token) => registry
                .handles
                .get(&token)
                .filter(|e| {
                    e.actor == *h.actor
                        && e.scope.registration == scope.registration
                        && e.scope.opening == scope.opening
                        && e.discover == discover
                })
                .map(|e| e.source.callback.clone()),
        });
    let Some(callback) = callback else {
        return h.palette_reply(scope, Err("Palette callback is no longer available".into()));
    };
    let request = Request {
        context,
        query,
        values,
        inner: Rc::new(Invocation {
            actor: h.actor.clone(),
            scope,
            discover,
            before: Cell::new(Some(h.tasks.serial())),
            cancelled: Cell::new(false),
            closed: Cell::new(false),
            suspended: Cell::new(false),
        }),
    };
    h.tasks.palette.pending.insert(
        request.inner.key(),
        Pending {
            request: request.inner.clone(),
            task: None,
            hooks: vec![],
        },
    );
    let invocation = request.inner.clone();
    let result = callback(h, request);
    let result = invocation.finish(h, result);
    invocation.before.set(None);
    result
}
