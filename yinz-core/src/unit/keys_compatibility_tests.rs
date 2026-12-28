use super::*;

#[test]
fn keys_preserve_json_and_keybind_strings() {
    for (key, json, text) in [
        (
            KeyWithModifier::new(BareKey::Char('\0')),
            r#"{"bare_key":{"Char":"\u0000"},"key_modifiers":[]}"#,
            "\0",
        ),
        (
            KeyWithModifier::new(BareKey::F(u8::MAX)),
            r#"{"bare_key":{"F":255},"key_modifiers":[]}"#,
            "F255",
        ),
        (
            KeyWithModifier::new(BareKey::Left)
                .with_ctrl_modifier()
                .with_shift_modifier(),
            r#"{"bare_key":"Left","key_modifiers":["Ctrl","Shift"]}"#,
            "Ctrl Shift left",
        ),
    ] {
        assert_eq!(serde_json::to_string(&key).unwrap(), json);
        assert_eq!(serde_json::from_str::<KeyWithModifier>(json).unwrap(), key);
        assert_eq!(key.to_keybind_string(), text);
        assert_eq!(text.parse::<KeyWithModifier>().unwrap(), key);
    }
    assert!(serde_json::from_str::<BareKey>(r#"{"F":256}"#).is_err());
    assert!(serde_json::from_str::<BareKey>(r#"{"F":-1}"#).is_err());
}

#[test]
fn shifted_ascii_keys_agree_in_ordered_and_hashed_collections() {
    use std::collections::HashSet;
    for letter in 'a'..='z' {
        let lower = KeyWithModifier::new(BareKey::Char(letter));
        let upper = KeyWithModifier::new(BareKey::Char(letter.to_ascii_uppercase()));
        for (lower, upper) in [
            (lower.clone(), upper.clone()),
            (lower.with_ctrl_modifier(), upper.with_ctrl_modifier()),
        ] {
            let shifted = lower.clone().with_shift_modifier();
            assert_eq!(upper, shifted);
            assert_ne!(upper, lower);
            let keys = [lower, shifted, upper.clone(), upper.with_shift_modifier()];
            let ordered = BTreeSet::from(keys.clone());
            let hashed = HashSet::from(keys);
            assert_eq!(ordered.len(), 2);
            assert_eq!(hashed.len(), 2);
            assert!(ordered.iter().all(|k| hashed.contains(k)));
        }
    }
}

#[test]
fn unsupported_modifiers_cannot_silently_become_plain_key_bindings() {
    for modifier in ["Hyper", "Meta", "NumLock", "CapsLock"] {
        assert!(format!("{modifier} x").parse::<KeyWithModifier>().is_err());
    }
}
