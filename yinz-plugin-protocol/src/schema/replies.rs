//! Bare successes. The originating command is available to the caller, but
//! HostReply carries only the exchange identity and the result.
use super::*;
use crate::{reply_model, LaunchReplyModel};
use std::collections::BTreeMap;
use yinz_types::data::command_types;

pub(crate) struct GrantedSuccess;

impl JsonSchema for GrantedSuccess {
    fn schema_name() -> Cow<'static, str> {
        "GrantedSuccess".into()
    }
    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        // JsonSchema is infallible. Only a conflicting declaration in the
        // Rust inventory can violate this invariant.
        register(generator).expect("distinct command and reply model definitions")
    }
}

fn register(generator: &mut SchemaGenerator) -> Result<Schema> {
    let prefix = format!("#{}", generator.settings().definitions_path);
    let mut commands = BTreeMap::new();
    let mut models = BTreeMap::new();
    for command in command_types() {
        let tag = serde_json::to_value(command).context("serialize CommandType")?;
        let name = tag.as_str().context("expected command name")?;
        let model = reply_model(&command);
        let (id, body) = model.schema(generator);
        let key = format!("Reply{id}");
        let reference = json!({"$ref": format!("{prefix}/{key}")});
        ensure!(
            commands.insert(name.to_owned(), reference).is_none(),
            "duplicate command {name}"
        );
        if let Some(previous) = models.insert(key, (model, body.clone())) {
            ensure!(previous == (model, body), "conflicting reply model {id}");
        }
    }
    // Successes overlap (including null, strings and empty arrays).
    let alternatives: Vec<_> = models
        .keys()
        .map(|key| Schema::new_ref(format!("{prefix}/{key}")))
        .collect();
    let defs = generator.definitions_mut();
    for (key, (_, body)) in models {
        ensure!(
            defs.insert(key.clone(), body.to_value()).is_none(),
            "duplicate definition {key}"
        );
    }
    let lookup = json!({"type":"object","properties":commands,"additionalProperties":false});
    ensure!(
        defs.insert("CommandReplies".into(), lookup).is_none(),
        "duplicate CommandReplies"
    );
    Ok(json_schema!({"anyOf": alternatives}))
}

pub(crate) fn launch(model: LaunchReplyModel) -> (&'static str, Schema) {
    use LaunchReplyModel::*;
    let pane = |tag: &str| {
        json_schema!({"type":"object","required":[tag],"properties":{
            (tag): {"type":"integer","format":"uint32"}
        }})
    };
    let terminal = pane("Terminal");
    match model {
        Terminal => ("LaunchTerminal", terminal),
        Plugin => ("LaunchPlugin", pane("Plugin")),
        NullableTerminal => (
            "LaunchNullableTerminal",
            json_schema!({"anyOf":[terminal,{"type":"null"}]}),
        ),
        NullablePlugin => (
            "LaunchNullablePlugin",
            json_schema!({"anyOf":[pane("Plugin"),{"type":"null"}]}),
        ),
        SpawnAgent => (
            "LaunchSpawnAgent",
            json_schema!({"type":"object","required":["pane_id","branch","cwd"],"properties":{
                "pane_id":terminal,"branch":{"type":["string","null"]},"cwd":{"type":["string","null"]}
            }}),
        ),
        RestartAgentPane => (
            "LaunchRestartAgentPane",
            json_schema!({"type":"object","required":["pane_id","session_id","command"],"properties":{
                "pane_id":terminal,"session_id":{"type":["string","null"]},"command":{"type":"array","minItems":1,"items":{"type":"string"}}
            }}),
        ),
    }
}

// Add constraints *after* the canonical pass. These are partial overlays on
// closed records. Closing the overlays would forbid the other record fields.
fn restrict(defs: &mut Value, model: &str, bounds: Value) -> Result<()> {
    let original = defs
        .get_mut(model)
        .with_context(|| format!("missing {model}"))?;
    *original = json!({"allOf":[original,bounds]});
    Ok(())
}

pub(super) fn constrain(defs: &mut Value) -> Result<()> {
    let u32_max = json!({"maximum":u32::MAX});
    let pixel = json!({"minimum":1,"maximum":u32::MAX});
    restrict(
        defs,
        "ReplyCellPixelSize",
        json!({"properties":{"width":pixel,"height":pixel}}),
    )?;
    restrict(
        defs,
        "ReplyResolvedProject",
        json!({"properties":{"root":{"type":"string"}}}),
    )?;
    restrict(
        defs,
        "ReplyAgentProviders",
        json!({"items":{"properties":{"input":{
            "properties":{"newline":{"enum":["\n","\r","\r\n"]}}
        }}}}),
    )?;

    let split =
        json!({"properties":{"split":{"properties":{"ratio":{"minimum":1,"maximum":9999}}}}});
    for name in ["ReplyMultipane", "ReplyNullableMultipane"] {
        restrict(defs, name, split.clone())?;
    }
    let cursor = json!({"items":{"maximum":i64::MAX}});
    let endpoint = json!({"properties":{"column":{"maximum":i64::MAX}}});
    restrict(
        defs,
        "ReplyScrollback",
        json!({"properties":{
            "cursor":cursor,"selected_text":{"properties":{"start":endpoint,"end":endpoint}}
        }}),
    )?;

    let status = json!({
        "properties":{"state":{"type":"string"},"progress":{"maximum":100}},
        "allOf":[
            {"if":{"properties":{"progress":{"type":"integer"}}},
             "then":{"properties":{"state":{"enum":["Working","Blocked"]}}}},
            {"if":{"properties":{"kind":{"not":{"type":"null"}}}},
             "then":{"properties":{"state":{"const":"Blocked"}}}}
        ]
    });
    let pane = json!({"properties":{
        "pane_x":u32_max,"pane_y":u32_max,"pane_rows":u32_max,"pane_columns":u32_max,
        "pane_content_x":u32_max,"pane_content_y":u32_max,"pane_content_rows":u32_max,"pane_content_columns":u32_max,
        "cursor_coordinates_in_pane":cursor,"index_in_pane_group":{"additionalProperties":u32_max},
        "multipane":split,"program_status":{"properties":{"current":status,"records":{"items":status}}}
    }});
    let tab = json!({"properties":{
        "tab_id":u32_max,"position":u32_max,"viewport_rows":u32_max,"viewport_columns":u32_max,
        "display_area_rows":u32_max,"display_area_columns":u32_max,"panes_to_hide":u32_max,
        "selectable_tiled_panes_count":u32_max,"selectable_floating_panes_count":u32_max
    }});
    restrict(defs, "ReplyPaneInfo", pane.clone())?;
    restrict(defs, "ReplyTabInfo", tab.clone())?;
    let duration = json!({"properties":{"nanos":{"const":0}}});
    let decimal_u32 = defs
        .pointer("/SessionInfo/properties/tab_history/propertyNames")
        .context("missing decimal u32 key schema")?
        .clone();
    restrict(
        defs,
        "ReplySessionList",
        json!({"properties":{
            "live_sessions":{"items":{"properties":{
                "connected_clients":u32_max,"creation_time":duration,
                "tabs":{"items":tab},"tab_history":{"additionalProperties":{"items":u32_max}},
                "panes":{"properties":{"panes":{"propertyNames":decimal_u32,"additionalProperties":{"items":pane}}}}
            }}},
            "resurrectable_sessions":{"items":{"items":[true,duration]}}
        }}),
    )?;

    // PickOptions::validate, without tightening Start or historical reads.
    restrict(
        defs,
        "ReplyPick",
        json!({"properties":{"options":{
            "properties":{
                "roots":{"minItems":1,"maxItems":1,"items":{"minLength":1,"not":{"pattern":"\u{0}"}}},
                "extensions":{"items":{"minLength":1,"not":{"pattern":r"^\.|[\x00/\\*?\[\]]"}}}
            },
            "if":{"properties":{"kind":{"const":"directory"}}},
            "then":{"properties":{"extensions":{"type":"null"}}}
        }}}),
    )
}
