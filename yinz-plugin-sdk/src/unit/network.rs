use std::{cell::RefCell, collections::BTreeMap, rc::Rc, time::Duration};
use yinz_plugin_sdk::{
    json,
    palette::{self, ActionList, Choice, Field, Form, Outcome, Page, Root, Source},
    types::data::{EventType, HttpVerb},
    Capabilities, Error, Event, Host, Plugin, PluginCommand as C,
};

#[derive(Default)]
pub struct Network {
    state: Rc<RefCell<String>>,
    received: usize,
}

fn nested(state: Rc<RefCell<String>>) -> Outcome {
    let form = Choice::new("form", "Form", |_, _| {
        let name = Field::Text {
            id: "name".into(),
            label: "Name".into(),
            initial_value: String::new(),
        };
        let form = Form::new("Input", vec![name], |_, request| {
            let text = request.values.unwrap().remove("name").unwrap();
            if text.is_empty() {
                return Err(Error::Local("Name required".into()));
            }
            Ok(Outcome::View(Page::Text {
                title: "Output".into(),
                text,
            }))
        });
        Ok(Outcome::View(Page::Form(form)))
    });
    let close = Choice::new("close", "Close now", move |h, r| {
        r.close(h)?;
        let state = state.clone();
        h.sleep(Duration::from_millis(10), move |h| {
            *state.borrow_mut() = "closed operation finished".into();
            h.request_render();
            Ok(())
        })
        .map(Outcome::Pending)
    });
    Outcome::View(Page::Actions(ActionList {
        title: "Nested".into(),
        actions: vec![form, close],
        ..Default::default()
    }))
}
impl Plugin for Network {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, config: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe([EventType::WebRequestResult].into()))
            .unwrap();
        let state = self.state.clone();
        let root = Root::Dynamic(Source::new(move |h, r| {
            *state.borrow_mut() = format!("request:{}", r.query);
            h.request_render();
            if r.query.is_empty() {
                return Ok(Outcome::Actions(vec![]));
            }
            if !r.query.starts_with("http") {
                return h
                    .sleep(Duration::from_secs(60), |_| panic!("obsolete request"))
                    .map(Outcome::Pending);
            }
            let url = format!(
                "http://{}/?q={}",
                config["address"],
                r.query.replace(' ', "%20")
            );
            let cmd = C::WebRequest(
                url,
                HttpVerb::Get,
                Default::default(),
                vec![],
                Default::default(),
                None,
                None,
            );
            let state = state.clone();
            h.web_request(cmd, move |h, response| {
                assert_eq!(h.actor().id, r.context.client_id);
                let label = String::from_utf8(response.body).unwrap();
                let choice = Choice::new("result", &label, move |_, _| Ok(nested(state.clone())));
                r.finish(h, Ok(Outcome::Actions(vec![choice])))
            })
            .map(Outcome::Pending)
        }));
        palette::register(h, "remote", "Remote", root).unwrap();
        *self.state.borrow_mut() = "palette ready".into();
        h.request_render();
    }
    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        if matches!(event, Event::WebRequestResult(..)) {
            self.received += 1;
            return true;
        }
        false
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("{}\nreceived:{}", self.state.borrow(), self.received)
    }
}

/// Closes the palette, waits for the test to open a gate, then launches an agent.
#[derive(Default)]
pub struct SaveThenLaunch;
impl Plugin for SaveThenLaunch {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        let save = Choice::new("save", "Save then launch", |h, request| {
            request.close(h)?;
            let gate = h.context().root.join("gate").display().to_string();
            let wait = C::RunCommand(
                vec!["cat".into(), gate],
                Default::default(),
                "/".into(),
                Default::default(),
                None,
                None,
            );
            h.run_command(wait, move |h, result| {
                assert_eq!(h.actor().id, request.context.client_id);
                let step = String::from_utf8(result.stdout).unwrap();
                let launched = h.raw_json(json!({"SpawnAgent": {
                    "spec": {"kind": "claude", "hooks": false, "allow_outside_worktree": true},
                    "source_directory": null, "cwd": "/host", "name": null,
                    "context": {}, "start_suppressed": false,
                }}));
                request.finish(
                    h,
                    launched.map(|reply| Outcome::Complete {
                        notification: format!("{step} then {}", reply["pane_id"]),
                        view: None,
                    }),
                )
            })
            .map(Outcome::Pending)
        });
        palette::register(h, "save", "Save", Root::Static(vec![save])).unwrap();
    }
}
