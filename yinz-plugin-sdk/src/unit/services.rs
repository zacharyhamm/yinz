//! Paired with the plugin host's real dispatcher in plugin_process/unit/postcard.rs.
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    json,
    types::{
        data::HttpVerb,
        internal_ids::DataWatchId,
        plugin_data::{AttrDef, DataValue, EntityDef, FetchRequest, Mutation, WatchMode},
    },
    Error, Event, Host, Plugin, PluginCommand as C, TypedReply,
};

#[derive(Default)]
pub struct Services(Option<DataWatchId>);

impl Plugin for Services {
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        let path = "/host/exchange";
        let contents = vec![0, 128, 255];
        let write = C::FsWrite {
            path: path.into(),
            contents: contents.clone(),
            append: true,
            create_dirs: false,
        };
        assert_eq!(h.command(write).unwrap(), TypedReply::Boolean(true));
        let read = C::FsRead {
            path: path.into(),
            max_bytes: None,
            offset: None,
        };
        assert_eq!(
            h.command(read.clone()).unwrap(),
            TypedReply::FsRead(contents.clone())
        );
        assert_eq!(h.call_raw(read).unwrap(), json!({"$yinz-bytes":"AID/"}));

        let TypedReply::ProjectProviders(projects) = h.command(C::GetProjectProviders).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            h.raw_json(json!("GetProjectProviders")).unwrap(),
            json!(projects)
        );
        let TypedReply::AgentProviders(agents) = h.command(C::GetAgentProviders).unwrap() else {
            panic!()
        };
        assert_eq!(h.call_raw(C::GetAgentProviders).unwrap(), json!(agents));

        let stream = "stream";
        h.command(C::WebRequest(
            "https://example.invalid".into(),
            HttpVerb::Post,
            Default::default(),
            contents.clone(),
            [("token".into(), "opaque".into())].into(),
            Some(stream.into()),
            None,
        ))
        .unwrap();
        h.raw_json(json!({"CancelWebRequest":stream})).unwrap();

        h.command(C::DataDefineEntity {
            namespace: None,
            def: EntityDef::new("records", 1).attr(AttrDef::blob("payload")),
            allow_destructive: false,
        })
        .unwrap();
        let put = |bytes| C::DataApply {
            namespace: None,
            mutations: vec![Mutation::put("records")
                .uid("one")
                .set("payload", DataValue::Blob(bytes))
                .expect_absent()
                .build()],
        };
        h.command(put(vec![])).unwrap();
        assert!(
            matches!(h.command(put(contents.clone())), Err(Error::Host(reason)) if reason.starts_with("data conflict: "))
        );
        let request = FetchRequest::entity("records").select(["payload"]);
        let TypedReply::DataWatch(handle) = h
            .command(C::DataWatch {
                request,
                mode: WatchMode::Rows,
            })
            .unwrap()
        else {
            panic!()
        };
        self.0 = Some(handle.watch_id);
        assert_eq!(handle.rows.rows, [vec![DataValue::Blob(vec![])]]);
        h.command(C::DataApply {
            namespace: None,
            mutations: vec![Mutation::put("records")
                .uid("one")
                .set("payload", contents)
                .build()],
        })
        .unwrap();
    }

    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        let Event::PluginDataChanged {
            watch_id,
            rows,
            truncated,
        } = event
        else {
            panic!()
        };
        assert_eq!(self.0.take(), Some(watch_id));
        assert!(!truncated && !rows.truncated);
        assert_eq!(rows.rows, [vec![DataValue::Blob(vec![0, 128, 255])]]);
        assert_eq!(
            h.command(C::DataUnwatch { watch_id }).unwrap(),
            TypedReply::Boolean(true)
        );
        h.log("service callbacks complete");
        false
    }
}
