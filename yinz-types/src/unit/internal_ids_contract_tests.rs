use crate::internal_ids::*;

#[test]
fn host_identity_keeps_legacy_strings_and_map_keys() {
    for (value, json) in [
        ("", "\"\""),
        ("build-box-1", "\"build-box-1\""),
        ("λ", "\"λ\""),
    ] {
        let id = HostId::new(value);
        assert_eq!(id.is_empty(), value.is_empty());
        assert_eq!(serde_json::to_string(&id).unwrap(), json);
        assert_eq!(serde_json::from_str::<HostId>(json).unwrap(), id);
        assert_eq!(
            crate::plugin_data::DataValue::from(&id),
            crate::plugin_data::DataValue::Text(value.to_owned())
        );
    }
    let map = std::collections::BTreeMap::from([(HostId::new("host-a"), "main")]);
    assert_eq!(serde_json::to_string(&map).unwrap(), r#"{"host-a":"main"}"#);
}

#[test]
fn process_ids_check_narrowing_and_preserve_legacy_signed_responses() {
    use crate::data::GetPanePidResponse;
    for (raw, signed) in [
        (0, 0),
        (2147483647, 2147483647),
        (2147483648, -2147483648),
        (4294967295, -1),
    ] {
        let pid = ProcessId::new(raw);
        assert_eq!(serde_json::to_string(&pid).unwrap(), raw.to_string());
        assert_eq!(
            serde_json::from_str::<ProcessId>(&raw.to_string()).unwrap(),
            pid
        );
        assert_eq!(pid.legacy_signed_bits(), signed);
        assert_eq!(ProcessId::from_legacy_signed_bits(signed), pid);
        let response = GetPanePidResponse::Ok(pid);
        let json = format!("{{\"Ok\":{signed}}}");
        assert_eq!(serde_json::to_string(&response).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<GetPanePidResponse>(&json).unwrap(),
            response
        );
        assert_eq!(i32::try_from(pid).is_ok(), raw <= i32::MAX as u32);
    }
    assert!(ProcessId::try_from(-1_i32).is_err());
    assert!(ProcessId::try_from(4294967296_u64).is_err());
}
