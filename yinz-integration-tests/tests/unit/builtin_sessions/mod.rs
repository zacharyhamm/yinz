use serde_json::{json, Value};
use std::{
    cell::RefCell,
    path::Path,
    time::{Duration, Instant},
};
use yinz_server::plugin_testing::BuiltinSession;
use yinz_types::data::PermissionType::{self, *};

mod agents;
mod palettes;
mod panes;
pub(super) use agents::*;
pub(super) use palettes::*;
pub(super) use panes::*;

struct Session(RefCell<BuiltinSession>);
fn case(data: &Path, grants: &[PermissionType], test: impl FnOnce(&Session)) {
    let s = Session(RefCell::new(BuiltinSession::new(data, grants).unwrap()));
    test(&s);
    s.0.into_inner().shutdown().unwrap();
}

fn shared(name: &str) -> Value {
    json!({"path":name,"configuration":{"shared":"true"}})
}

fn terminal(p: &Value) -> bool {
    p["is_plugin"] == false
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap()
}

impl Session {
    fn call(&self, op: &str, arg: Value) -> Value {
        self.0
            .borrow_mut()
            .call(op, arg)
            .unwrap_or_else(|e| panic!("{op}: {e:#}"))
    }
    fn fixture(&self, files: Value, commands: Value) -> String {
        self.call("fixture", json!({"files":files,"commands":commands}))
            .as_str()
            .unwrap()
            .into()
    }
    fn start(&self, mut opts: Value) {
        opts["autoGrantPermissions"] = false.into();
        self.call("start", opts);
        self.wait("yinz-test>");
    }
    fn load(&self, path: &str, config: Value) {
        self.call("load", json!({"path":path,"configuration":config}));
    }
    fn action(&self, a: &str) {
        self.call("action", json!(a));
    }
    fn mode(&self, m: &str) {
        self.action(&format!("SwitchToMode \"{m}\";"))
    }
    fn key(&self, k: &str) {
        self.call("key", json!(k));
    }
    fn keys(&self, keys: &[&str]) {
        for k in keys {
            self.key(k)
        }
    }
    fn text(&self, t: &str) {
        self.call("text", json!(t));
    }
    fn enter(&self, t: &str) {
        self.text(t);
        self.key("Enter")
    }
    fn resume(&self) {
        self.enter("printf 'RESUMED_%s\\n' OK");
        self.wait("RESUMED_OK")
    }
    fn screen(&self) -> String {
        self.call("screen", Value::Null).as_str().unwrap().into()
    }
    fn panes(&self) -> Vec<Value> {
        self.call("panes", Value::Null).as_array().unwrap().clone()
    }
    fn terminals(&self) -> Vec<Value> {
        self.panes().into_iter().filter(terminal).collect()
    }
    fn focused(&self) -> Option<Value> {
        self.terminals()
            .into_iter()
            .find(|p| p["is_focused"] == true)
    }
    fn focus(&self) -> Value {
        self.until("focused terminal", || self.focused().is_some());
        self.focused().unwrap()
    }
    fn count(&self, n: usize) {
        self.until("terminal count", || self.terminals().len() == n)
    }
    fn closed(&self, url: &str) {
        self.until(url, || self.panes().iter().all(|p| p["plugin_url"] != url))
    }
    fn until(&self, what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !check() {
            assert!(
                Instant::now() < deadline,
                "waiting for {what}\n{}\n{}\n{}",
                self.screen(),
                json!(self.panes()),
                self.0.borrow().diagnostics()
            );
            self.call("poll", Value::Null);
        }
    }
    fn wait(&self, t: &str) {
        self.until(t, || self.screen().contains(t))
    }
    fn gone(&self, t: &str) {
        self.until(t, || !self.screen().contains(t))
    }
    fn view(&self, yes: &[&str], no: &[&str]) {
        self.until(&format!("{yes:?} without {no:?}"), || {
            let v = self.screen();
            yes.iter().all(|t| v.contains(t)) && no.iter().all(|t| !v.contains(t))
        })
    }
    fn resize(&self, rows: u32, columns: u32) {
        self.call("resize", json!({"rows":rows,"columns":columns}));
    }
    fn mouse(&self, event: &str, line: u64, column: u64, right: bool, alt: bool) {
        self.call(
            "mouse",
            json!({
                "event_type":event, "left":!right && event!="Motion", "right":right,
                "middle":false, "wheel_up":false, "wheel_down":false,
                "shift":false, "alt":alt, "ctrl":false,
                "position":{"line":line,"column":column}
            }),
        );
    }
    fn pipe(&self, arg: Value) -> Value {
        serde_json::from_str(self.call("pipe", arg).as_str().unwrap()).unwrap()
    }
    fn peer(home: &str, mode: &str, label: &str) {
        std::fs::copy(
            std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
            Path::new(home).join("peer"),
        )
        .unwrap();
        let policy = if mode == "history" {
            "permissions \"ReadApplicationState\" \"ReadCliPipes\""
        } else {
            "pane"
        };
        std::fs::write(
            Path::new(home).join("plugin.kdl"),
            format!(
                "runner \"exec\"\ncommand \"./peer\" \"manifest-{mode}\" \"{label}\"\n{policy}\n"
            ),
        )
        .unwrap();
    }
}
