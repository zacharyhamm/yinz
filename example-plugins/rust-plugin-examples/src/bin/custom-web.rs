#![forbid(unsafe_code)]

use yinz_plugin_sdk::{json, Capabilities, Error, Host, Json, Plugin};

struct Web;
fn publish(h: &mut Host<'_>, path: &str, body: &str) -> Result<(), Error> {
    h.raw_json(
        json!({"HttpPublish":{"path":path,"content_type":"text/html; charset=utf-8","body":body}}),
    )?;
    Ok(())
}
fn page(title: &str) -> String {
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let data = json!({"text":"</script>"})
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e");
    format!(
        r#"<!doctype html><title>{title}</title><p>SDK ready</p><script type="application/json" id="data">{data}</script>"#
    )
}
fn respond(h: &mut Host<'_>, id: u64, status: u16, body: &str) -> Result<(), Error> {
    respond_with_type(h, id, status, "text/plain; charset=utf-8", body)
}
fn respond_with_type(
    h: &mut Host<'_>,
    id: u64,
    status: u16,
    content_type: &str,
    body: &str,
) -> Result<(), Error> {
    let response = json!({"status":status,"headers":{"content-type":content_type},"body":body});
    h.raw_json(json!({"HttpRespond":{"request_id":id,"response":response.to_string()}}))?;
    Ok(())
}
fn route(h: &mut Host<'_>, request: Json, id: u64) -> Result<(), Error> {
    let method = request["method"].as_str().unwrap_or_default();
    let path = request["path"].as_str().unwrap_or_default();
    let get = matches!(method, "GET" | "HEAD");
    match (path, method) {
        ("/api/echo/literal", _) if get => respond(h, id, 200, method),
        ("/api/override", "HEAD") => respond(h, id, 202, "explicit-head"),
        ("/api/override", "GET") => respond(h, id, 200, "get"),
        ("/api/override", _) => respond(h, id, 200, "wild"),
        ("/api/only-head", "HEAD") => respond(h, id, 200, "head"),
        ("/api/deferred", _) if get => h
            .sleep(std::time::Duration::from_millis(10), move |h| {
                respond(h, id, 200, "deferred")
            })
            .map(drop),
        ("/api/raised", "GET") => Err(Error::Local("hidden exception".into())),
        ("/api/rejected", "GET") => h
            .defer(move |h| {
                h.log("hidden rejection");
                respond(h, id, 500, "request failed")
            })
            .map(drop),
        ("/api/json", "POST") => {
            let (status, body) = match request["body"]
                .as_str()
                .and_then(|s| s.parse::<Json>().ok())
            {
                Some(value) => (200, value),
                None => (400, json!({"error":{"code":"bad_json"}})),
            };
            respond_with_type(
                h,
                id,
                status,
                "application/json; charset=utf-8",
                &body.to_string(),
            )
        },
        ("/api/republish", "POST") => {
            publish(h, "/", &page("updated"))?;
            respond(h, id, 200, "ok")
        },
        _ if get
            && path
                .strip_prefix("/api/echo/")
                .is_some_and(|s| !s.is_empty() && !s.contains('/')) =>
        {
            if method == "HEAD" {
                respond(h, id, 203, "param")
            } else {
                respond(
                    h,
                    id,
                    200,
                    &format!("{method}:{}", &path["/api/echo/".len()..]),
                )
            }
        },
        _ => respond(h, id, 404, "not found"),
    }
}
impl Plugin for Web {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Err(error) = h
            .raw_json(json!({"HttpAssets":{"prefix":"/static/","directory":"static"}}))
            .and_then(|_| publish(h, "/login", include_str!("../../custom-web/login.html")))
            .and_then(|_| publish(h, "/", &page("<SDK>")))
        {
            h.log(&error.to_string());
        }
    }
    fn web(&mut self, request: Json, h: &mut Host<'_>) {
        if let Some(id) = request["id"].as_u64()
            && let Err(error) = route(h, request, id)
        {
            h.log(&error.to_string());
            if let Err(error) = respond(h, id, 500, "request failed") {
                h.log(&error.to_string());
            }
        }
    }
}
fn main() -> Result<(), Error> {
    yinz_plugin_sdk::run(Web)
}

#[cfg(test)]
#[path = "../unit/custom-web.rs"]
mod tests;
