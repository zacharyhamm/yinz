use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    palette::{self, Action, Input, Message, Reply, View},
    run, Capabilities, Host, Json, Plugin,
};

struct Greeting;
const TOKEN: &str = "greeting-1";

impl Plugin for Greeting {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        if let Err(error) = host.palette_register("greeting", "Greeting", TOKEN, true) {
            host.log(&error.to_string());
        }
    }

    fn palette(&mut self, message: Json, host: &mut Host<'_>) {
        let Some(message) = palette::decode(message, host) else {
            return;
        };
        let (scope, result) = match message {
            Message::Discover { scope, .. } => (
                scope,
                Ok(Reply::Actions {
                    actions: vec![Action {
                        id: "greet".into(),
                        label: "Enter a name".into(),
                        handle: "open".into(),
                        description: String::new(),
                        aliases: vec![],
                        cells: None,
                        status: false,
                        resolves: None,
                    }],
                }),
            ),
            Message::Execute {
                scope,
                handle,
                values,
                ..
            } => {
                let reply = match handle.as_str() {
                    "open" => {
                        palette::text("name", "Name", Input::default()).map(|field| Reply::View {
                            view: View::Form {
                                title: "Greeting".into(),
                                description: String::new(),
                                fields: vec![field],
                                submit_label: "Greet".into(),
                                handle: "submit".into(),
                                actions: vec![],
                                confirmation: false,
                            },
                        })
                    },
                    "submit" => {
                        let name = values
                            .as_ref()
                            .and_then(|v| v.get("name"))
                            .filter(|name| !name.trim().is_empty())
                            .map_or("friend", String::as_str);
                        Ok(Reply::View {
                            view: View::Text {
                                title: "Greeting".into(),
                                text: format!(
                                    "Hello, {}!",
                                    palette::escape_literal(&palette::sanitize(name))
                                ),
                            },
                        })
                    },
                    _ => Err("Unknown greeting action".into()),
                };
                (scope, reply)
            },
            _ => return,
        };
        if let Err(error) = host.palette_reply(scope, result) {
            host.log(&error.to_string());
        }
    }
}

fn main() -> Result<(), yinz_plugin_sdk::Error> {
    run(Greeting)
}

#[cfg(test)]
#[path = "unit/palette.rs"]
mod tests;
