#![forbid(unsafe_code)]

use std::{fs, path::Path};
use yinz_plugin_sdk::{
    json,
    types::data::{MessageToPlugin, PipeSource},
    Capabilities, Host, Json, PipeMessage, Plugin, PluginCommand as C,
};

fn identify(cwd: &Path) -> std::io::Result<Json> {
    for root in cwd.canonicalize()?.ancestors() {
        let marker = root.join(".yinz-project");
        if marker.is_dir() {
            let identity = fs::read_to_string(marker.join("identity"))?;
            let name = fs::read_to_string(marker.join("name"))?;
            return Ok(json!({"identity":identity.trim(),"name":name.trim(),"root":root}));
        }
    }
    Ok(Json::Null)
}

struct Marker;
impl Plugin for Marker {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Err(error) =
            h.raw_json(json!({"RegisterProjectProvider":{"id":"marker","priority":100}}))
        {
            h.log(&error.to_string());
        }
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        let PipeSource::Plugin(source) = msg.source else {
            return false;
        };
        let Some(call) = msg.payload.and_then(|s| s.parse::<Json>().ok()) else {
            return false;
        };
        if msg.name != "yinz_rpc_call"
            || call["version"] != 1
            || call["name"] != "project-identify:marker"
        {
            return false;
        }
        let (Some(id), Some(cwd)) = (call["call_id"].as_str(), call["payload"].as_str()) else {
            return false;
        };
        let mut reply = json!({"version":1,"call_id":id});
        match identify(Path::new(cwd)) {
            Ok(value) => reply["result"] = value,
            Err(error) => reply["error"] = error.to_string().into(),
        }
        if let Err(error) = h.command(C::MessageToPlugin(MessageToPlugin {
            destination_plugin_id: Some(source),
            message_name: "yinz_rpc_reply".into(),
            message_payload: Some(reply.to_string()),
            ..Default::default()
        })) {
            h.log(&error.to_string());
        }
        false
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(Marker)
}

#[cfg(test)]
#[path = "../unit/marker-project.rs"]
mod tests;
