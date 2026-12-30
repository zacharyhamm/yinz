use super::*;

#[test]
fn last_grant_allows_only_a_terminal() {
    let mut state = Session::negotiate(&Hello::default(), Ready::fixture()).unwrap();
    state.id = u64::MAX - 1;
    state.grant(u64::MAX, Expected::Unit, true).unwrap();
    let call = HostCall {
        exchange_id: u64::MAX,
        actor: None,
        permission_id: None,
        command: json!({"Subscribe":["InputReceived"]}),
    };
    assert!(state
        .host_call(&call)
        .unwrap_err()
        .to_string()
        .contains("exhausted"));
    state
        .finish(&mut Finished::success(u64::MAX, Value::Unit))
        .unwrap();
}
