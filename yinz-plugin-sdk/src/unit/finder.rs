use std::{cell::Cell, collections::BTreeMap, rc::Rc};
use yinz_plugin_sdk::{
    json,
    palette::{self, Choice, Outcome, Root},
    types::pick::{PickKind, PickOptions},
    Capabilities, Event, Host, Json, PipeMessage, Plugin,
};

fn options(kind: PickKind, root: Option<String>) -> PickOptions {
    PickOptions {
        kind,
        roots: root.map(|r| vec![r]),
        extensions: None,
        hidden: None,
        timeout_ms: None,
    }
}
fn focused(h: &mut Host<'_>) -> Json {
    assert_eq!(
        h.raw_json(json!({"GetPluginInfo":null})).unwrap()["background"],
        true
    );
    h.raw_json(json!("GetFocusedPaneInfo")).unwrap()["pane_id"]["Terminal"].clone()
}
fn rename(h: &mut Host<'_>, id: &Json, text: &str) {
    h.raw_json(json!({"RenameTerminalPane":[id,text]})).unwrap();
}
#[derive(Default)]
pub struct Picker<const PANE: bool>(Rc<Cell<bool>>, Option<String>);
impl<const PANE: bool> Plugin for Picker<PANE> {
    const CAPABILITIES: Capabilities = Capabilities {
        render: PANE,
        ..Capabilities::NONE
    };
    fn load(&mut self, c: BTreeMap<String, String>, h: &mut Host<'_>) {
        if PANE {
            h.raw_json(json!({"Subscribe":["Key"]})).unwrap();
            h.request_render();
            return;
        }
        self.1 = Some(c["root"].clone());
        h.raw_json(json!({"Subscribe":["TabUpdate"]})).unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if matches!(&event,Event::TabUpdate(tabs) if !tabs.is_empty())
            && let Some(root) = self.1.take()
        {
            let id = focused(h);
            h.pick(
                options(PickKind::Directory, Some(root.clone())),
                move |h, dir| {
                    let mut opts = options(PickKind::File, Some(dir.unwrap().unwrap()));
                    opts.extensions = Some(vec!["pdf".into()]);
                    h.pick(opts, move |h, file| {
                        assert_eq!(
                            file.unwrap().unwrap(),
                            format!("{root}/Papers.pdf/quote\n雪.PDF")
                        );
                        rename(h, &id, "PICK COMPLETE");
                        Ok(())
                    })?;
                    Ok(())
                },
            )
            .unwrap();
        }
        if json!(event)["Key"]["bare_key"]["Char"] == "p" {
            let done = self.0.clone();
            h.pick(options(PickKind::File, None), move |h, file| {
                assert_eq!(file, Ok(None));
                done.set(true);
                h.request_render();
                Ok(())
            })
            .unwrap();
            assert_eq!(
                h.raw_json(json!({"GetPluginIdsForUrl":"yinz:strider"}))
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        false
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        if !PANE {
            "PICKER BACKGROUND MUST NEVER SHOW"
        } else if self.0.get() {
            "PICK AND QUERY COMPLETE"
        } else {
            "READY TO PICK"
        }
        .into()
    }
}
#[derive(Default)]
pub struct Background(Json);
impl Plugin for Background {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        palette: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"Subscribe":["TabUpdate"]})).unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if !self.0.is_null() || !matches!(event,Event::TabUpdate(tabs) if !tabs.is_empty()) {
            return false;
        }
        self.0 = focused(h);
        assert!(h
            .raw_json(json!({"GetPluginInfo":4294967295_u32}))
            .unwrap()
            .is_null());
        let choice = Choice::new("alive", "Background handoff still registered", |_, _| {
            Ok(Outcome::Close)
        });
        palette::register(h, "handoff", "Handoff", Root::Static(vec![choice])).unwrap();
        rename(h, &self.0, "BACKGROUND READY");
        false
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        assert_eq!(
            h.raw_json(json!({"GetPluginInfo":null})).unwrap()["background"],
            true
        );
        rename(
            h,
            &self.0,
            &format!("BACKGROUND DELIVERED {}", msg.payload.unwrap()),
        );
        false
    }
}
#[derive(Default)]
pub struct Reader {
    fit: String,
    count: usize,
    message: String,
}
impl Plugin for Reader {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, mut config: BTreeMap<String, String>, h: &mut Host<'_>) {
        self.fit = config.remove("fit").unwrap_or_default();
        h.raw_json(json!({"Subscribe":["Key"]})).unwrap();
    }
    fn pipe(&mut self, msg: PipeMessage, _: &mut Host<'_>) -> bool {
        self.count += 1;
        self.message = format!("{}\nSOURCE {}", msg.payload.unwrap(), json!(msg.source));
        true
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if json!(event)["Key"]["bare_key"]["Char"] == "h" {
            h.raw_json(json!("HideSelf")).unwrap();
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("RECEIVED {} {}\n{}", self.count, self.fit, self.message)
    }
}
#[derive(Default)]
pub struct Query(Json);
impl Plugin for Query {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, c: BTreeMap<String, String>, h: &mut Host<'_>) {
        let url = &c["url"];
        let queries = if c["configured"] == "true" {
            [json!({"fit":"width"}),json!({"fit":"other"}),json!({})].map(|configuration|json!({"GetPluginIdsForUrlWithConfiguration":{"url":url,"configuration":configuration}})).to_vec()
        } else {
            vec![
                json!({"GetPluginIdsForUrl":url}),
                json!({"GetPluginIdsForUrl":c["absent"]}),
            ]
        };
        self.0 = Json::Array(
            queries
                .into_iter()
                .map(|q| h.raw_json(q).unwrap())
                .collect(),
        );
        h.request_render();
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("IDS={}!", self.0)
    }
}
