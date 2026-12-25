//! The builtin mobile agent web app. It loads headless, publishes the installed frontend with
//! two rendered pages, and answers the app's API routes through [`WebActions`]. Other plugins
//! add sections; the host serves those, and this app only lists them in its pages.

use crate::{
    web_actions::{Budget, ClockSample, Fragment, Fragments, Rendered, Response, WebActions},
    web_render,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use yinz_errors::prelude::{Context, Result};
use yinz_plugin_sdk::{
    types::data::EventType, Capabilities, Event, Host, Plugin, PluginCommand, TypedReply,
};

const ASSET_PREFIX: &str = "/static/";
const ASSET_DIRECTORY: &str = "builtin:web/static";
/// Published in this order. The app is available once both pages and the assets are.
const PAGES: [(&str, &str); 2] = [("/", "app"), ("/login", "login")];
/// The host sends this message when `GetHttpSections` would answer differently.
const SECTIONS_CHANGED: &str = "web-sections-changed";

/// Turns the guest JSON of one web request into an agent-view operation, or its refusal.
/// Injected because the operation types belong to the plugin host.
pub type DecodeRequest = fn(&Value) -> std::result::Result<Value, Response>;

pub struct Web {
    decode: DecodeRequest,
    /// What the app loaded with, to render its pages again when the sections change.
    configuration: Value,
    actions: WebActions,
}

impl Web {
    pub fn new(decode: DecodeRequest) -> Self {
        Self::with_clock(decode, || ClockSample {
            epoch_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
            monotonic: Instant::now(),
        })
    }

    /// As [`Self::new`], with the caller's clock.
    pub fn with_clock(decode: DecodeRequest, clock: impl Fn() -> ClockSample + 'static) -> Self {
        Self {
            decode,
            configuration: Value::Null,
            // Every standard route is this app's own, so streamed terminals accept input.
            actions: WebActions::new(clock, Standard, || true),
        }
    }
}

impl Plugin for Web {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        // The SDK fails a load only on a panic. Without one the host would wait for its
        // publication deadline before retrying an app that can never become available.
        self.configuration = json!(configuration);
        if let Err(error) = publish(&self.configuration, host) {
            panic!("web app: {error:#}");
        }
    }

    fn web(&mut self, request: Value, host: &mut Host<'_>) {
        let (Some(id), Some(deadline)) = (request["id"].as_u64(), request["deadline_ms"].as_i64())
        else {
            host.log("web request has no ID or deadline");
            return;
        };
        self.actions
            .web(id, deadline, (self.decode)(&request), host);
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if matches!(&event, Event::CustomMessage(name, _) if name == SECTIONS_CHANGED) {
            // The pages already published stay up, and the next change tries again.
            if let Err(error) =
                render_pages(&self.configuration, host).and_then(|pages| publish_pages(pages, host))
            {
                host.log(&format!("cannot update the app's sections: {error:#}"));
            }
            return false;
        }
        self.actions.update(event, host);
        false
    }

    fn unload(&mut self, host: &mut Host<'_>) {
        self.actions.unload(host);
    }
}

fn publish(configuration: &Value, host: &mut Host<'_>) -> Result<()> {
    // Subscribe before the sections are read, so a later change is always announced.
    host.command(PluginCommand::Subscribe([EventType::CustomMessage].into()))
        .context("subscribe to agent view replies")?;
    // Render first, so a page that cannot render publishes nothing.
    let pages = render_pages(configuration, host)?;
    host.command(PluginCommand::HttpAssets {
        prefix: ASSET_PREFIX.into(),
        directory: ASSET_DIRECTORY.into(),
    })
    .with_context(|| format!("publish {ASSET_DIRECTORY}"))?;
    publish_pages(pages, host)
}

/// Both pages with the sections that plugins have registered now.
fn render_pages(configuration: &Value, host: &mut Host<'_>) -> Result<Vec<(&'static str, String)>> {
    let sections: Vec<_> = host
        .call(PluginCommand::GetHttpSections, |reply| match reply {
            TypedReply::WebSections(sections) => Some(sections),
            _ => None,
        })
        .context("read the plugin sections")?
        .into_iter()
        .map(|section| json!(section))
        .collect();
    PAGES
        .iter()
        .map(|(path, page)| {
            let context = web_render::standard_context(page, configuration, &sections);
            let body = web_render::document(&context)
                .with_context(|| format!("render page {path}"))?
                .into_string();
            Ok((*path, body))
        })
        .collect()
}

fn publish_pages(pages: Vec<(&str, String)>, host: &mut Host<'_>) -> Result<()> {
    for (path, body) in pages {
        host.command(PluginCommand::HttpPublish {
            path: path.into(),
            content_type: "text/html; charset=utf-8".into(),
            body,
        })
        .with_context(|| format!("publish page {path}"))?;
    }
    Ok(())
}

/// The standard markup for the builtin app.
struct Standard;

impl Fragments for Standard {
    fn decorate_list(&self, rows: Value) -> Result<Value> {
        Ok(rows)
    }

    fn render(&self, fragment: Fragment<'_>) -> Result<Rendered> {
        let budgeted = |render: fn(&Value, Option<usize>, bool) -> Result<web_render::Rendered>,
                        input: &Value,
                        budget: Budget| {
            let rendered = render(input, Some(budget.remaining), budget.force_plain)?;
            Ok(Rendered {
                html: rendered.html.into_string(),
                used_markdown: rendered.used_markdown,
            })
        };
        let html = match fragment {
            Fragment::Event(event, budget) => return budgeted(web_render::event, event, budget),
            Fragment::Reader(reader, budget) => {
                return budgeted(web_render::reader, reader, budget)
            },
            Fragment::Row(row) => web_render::row(row)?,
            Fragment::Header { live, header } => {
                web_render::header(&json!({"live": live, "header": header}))?
            },
            Fragment::Details(details) => web_render::details(&json!({"details": details}))?,
            Fragment::Screen(text) => web_render::screen(text)?,
        };
        Ok(Rendered {
            html: html.into_string(),
            used_markdown: false,
        })
    }
}

#[cfg(test)]
#[path = "unit/web.rs"]
mod tests;
