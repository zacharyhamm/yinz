use yinz_plugin_sdk::{
    json, types::data::EventType, Capabilities, Error, Event, Host, Json, Plugin,
    PluginCommand as C,
};

#[derive(Default)]
pub struct Agent {
    progress: String,
    terminal: Option<u32>,
    prompted: bool,
}
impl Plugin for Agent {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::ListClients).unwrap();
        h.command(C::Subscribe(
            [
                EventType::Key,
                EventType::PaneUpdate,
                EventType::CommandPaneExited,
            ]
            .into(),
        ))
        .unwrap();
        self.progress = "ready".into();
        h.request_render();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if matches!(event, Event::Key(_)) && self.progress == "ready" {
            match h.raw_json(json!({"SpawnAgent":{"spec":{"kind":"claude","hooks":false,"allow_outside_worktree":true},"cwd":"/host","source_directory":null,"name":null,"context":{},"start_suppressed":false}})){
                Ok(reply)=>{
                    let id=u32::try_from(reply["pane_id"]["Terminal"].as_u64().unwrap()).unwrap();
                    self.terminal=Some(id);
                    self.progress=format!("spawned {id}");
                },
                Err(Error::Host(reason)) if reason.contains("RunCommands")=> self.progress="spawn denied".into(),
                Err(err)=>panic!("{err}"),
            }
            return true;
        }
        let Some(id) = self.terminal else {
            return false;
        };
        match event {
            Event::PaneUpdate(manifest) if !self.prompted => {
                for pane in manifest.panes.values().flatten() {
                    let pane = json!(pane);
                    if pane["id"] == id
                        && pane["is_plugin"] == false
                        && pane["agent"]["source"] == "Reported"
                        && pane["agent"]["state"] == "Waiting"
                    {
                        self.prompted = true;
                        for bytes in [b"\x1b[200~go\x1b[201~".as_slice(), b"\r"] {
                            h.raw_json(json!({"WriteToPaneId":[bytes,{"Terminal":id}]}))
                                .unwrap();
                        }
                        self.progress.push_str(" waiting");
                        return true;
                    }
                }
            },
            Event::CommandPaneExited(pane, Some(code), _) if pane.get() == id && self.prompted => {
                self.progress.push_str(&format!(" exited {code}"));
                self.terminal = None;
                return true;
            },
            _ => {},
        }
        false
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.progress.clone()
    }
}

#[derive(Default)]
pub struct Transport {
    pub page: Option<String>,
    pending: Vec<u64>,
    count: usize,
}
pub fn answer(h: &mut Host<'_>, id: u64, body: String) {
    let response = json!({"status":200,"headers":{"content-type":"application/json","x-yinz-test":"sdk"},"body":body});
    h.raw_json(json!({"HttpRespond":{"request_id":id,"response":response.to_string()}}))
        .unwrap();
}
impl Plugin for Transport {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Some(page) = &self.page {
            h.raw_json(json!({"HttpAssets":{"prefix":"/static/","directory":"static"}}))
                .unwrap();
            publish(h, "/", page);
        }
    }
    fn web(&mut self, request: Json, h: &mut Host<'_>) {
        self.count += 1;
        let id = request["id"].as_u64().unwrap();
        match request["path"].as_str().unwrap() {
            "/api/sync" => answer(h, id, request.to_string()),
            "/api/denied" => {
                let result=h.raw_json(json!({"HttpPublish":{"path":"/","content_type":"text/html","body":"forbidden"}}));
                assert!(
                    matches!(result,Err(Error::Host(ref message)) if message.contains("RunCommands")),
                    "{result:?}"
                );
                h.command(C::Subscribe([EventType::Key].into())).unwrap();
            },
            "/api/failure" => {
                h.log("private source diagnostic");
                let response = json!({"status":500,"headers":{"content-type":"text/plain; charset=utf-8"},"body":"request failed"});
                h.raw_json(
                    json!({"HttpRespond":{"request_id":id,"response":response.to_string()}}),
                )
                .unwrap();
            },
            "/api/timer" => {
                h.sleep(std::time::Duration::ZERO, move |h| {
                    answer(h, id, "deferred".into());
                    Ok(())
                })
                .unwrap();
            },
            "/api/timer-failure" => {
                h.sleep(std::time::Duration::ZERO, move |h| {
                    // A request failure belongs to this response. An SDK callback
                    // error would consume the next delivery's diagnostic slot.
                    h.log("private timer diagnostic");
                    h.respond_web(
                        id,
                        yinz_plugin_sdk::web::Response::json(
                            500,
                            &json!({"error":"request failed"}),
                        ),
                    )
                })
                .unwrap();
            },
            "/api/pending" => self.pending.push(id),
            "/api/flush" => {
                for saved in self.pending.drain(..).rev() {
                    answer(h, saved, saved.to_string());
                }
                answer(h, id, self.count.to_string());
            },
            "/api/hold" => publish(h, "/pending", "pending request admitted"),
            "/api/timeout" => {},
            "/api/invalid" => {
                let response = json!({"status":200,"headers":{"set-cookie":"forbidden"},"body":""});
                let _ = h.raw_json(
                    json!({"HttpRespond":{"request_id":id,"response":response.to_string()}}),
                );
            },
            "/api/deferred" => {
                h.sleep(std::time::Duration::from_millis(10), move |h| {
                    answer(h, id, "{}".into());
                    Ok(())
                })
                .unwrap();
            },
            "/api/crash" => panic!("fixture crash"),
            _ => answer(
                h,
                id,
                json!({"count":self.count,"request":request,"ready":self.page.is_some()})
                    .to_string(),
            ),
        }
    }
}

#[derive(Default)]
pub struct Agents(std::collections::BTreeMap<String, u64>);
impl Plugin for Agents {
    const CAPABILITIES: Capabilities = Transport::CAPABILITIES;
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe([EventType::CustomMessage].into()))
            .unwrap();
        publish(h, "/", "native agent fixture ready");
    }
    fn web(&mut self, request: Json, h: &mut Host<'_>) {
        let id = request["id"].as_u64().unwrap();
        let key = format!("native-{id}");
        self.0.insert(key.clone(), id);
        let body = request["body"]
            .as_str()
            .unwrap_or(r#"{"op":"list","pane_annotation_keys":["swamp.issue"]}"#);
        h.raw_json(json!({"AgentView":{"id":key,"request":body}}))
            .unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::CustomMessage(name, payload) = event
            && name == "agent-view-response"
        {
            let value: Json = payload.parse().unwrap();
            if let Some(id) = value["id"].as_str().and_then(|key| self.0.remove(key)) {
                answer(h, id, value["reply"].to_string());
            }
        }
        false
    }
}

pub fn publish(h: &mut Host<'_>, path: &str, body: &str) {
    h.raw_json(
        json!({"HttpPublish":{"path":path,"content_type":"text/html; charset=utf-8","body":body}}),
    )
    .unwrap();
}
