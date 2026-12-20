use yinz_plugin_sdk::{
    json,
    testing::{parent, Harness},
    Actor, Plugin,
};

pub fn load<P: Plugin>(plugin: P, commands: &[&str]) -> Harness<P> {
    let mut test = Harness::start(plugin, parent()).unwrap();
    test.respond_with(|_| Ok(json!(null)));
    assert!(
        test.load(
            Actor {
                id: 1,
                generation: None
            },
            Default::default(),
            false
        )
        .unwrap()
        .loaded
    );
    assert_eq!(test.commands().len(), commands.len());
    for (call, key) in test.commands().iter().zip(commands) {
        assert!(
            json!(call.decoded).get(*key).is_some(),
            "{:?}",
            call.decoded
        );
    }
    test.verify().unwrap();
    test
}
