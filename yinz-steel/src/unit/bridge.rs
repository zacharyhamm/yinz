use super::*;
use serde_json::json;

#[test]
fn scoped_command_budget_edges() {
    assert_eq!(
        (MAX_DEPTH, MAX_INPUT_ITEMS, MAX_BYTES),
        (64, 4_194_304, 67_108_864)
    );
    for (raw, permission, visits, bytes, depth) in [
        (json!(false), json!("ignored"), 0, 0, 0),
        (Value::Null, Value::Null, 8, 40, 2),
        (json!(0), Value::Null, 8, 40, 2),
        (json!(42), json!("a😀"), 9, 58, 2),
        (Value::Null, json!(""), 9, 40, 2),
        (json!({"id":2, "generation":"😀"}), json!("x"), 12, 68, 2),
    ] {
        let scope =
            Scope::from_sdk(&to_scheme(&raw).unwrap(), &to_scheme(&permission).unwrap()).unwrap();
        assert_eq!(matches!(scope, Scope::Bare), raw == false);
        let nested = |n| (0..n).fold(SteelVal::IntV(0), |v, _| SteelVal::ListV(vec![v].into()));
        scope.command(&nested(64 - depth)).unwrap();
        assert_eq!(
            scope.command(&nested(65 - depth)).unwrap_err().to_string(),
            "JSON bridge nesting exceeds 64"
        );
        for (key, extra_items) in [("Write", 0), ("other", 3)] {
            let mut map = steel::HashMap::new();
            map.insert(
                SteelVal::StringV(key.into()),
                SteelVal::ByteVector(steel::rvals::SteelByteVector::new(vec![0, 128, 255])),
            );
            let command = SteelVal::HashMapV(Gc::new(map).into());
            for (items_over, bytes_over) in [(0, 0), (1, 0), (0, 1)] {
                let mut budget = Budget::new(MAX_INPUT_ITEMS, MAX_BYTES);
                // Object, key, bytevector and its size visit. Only ordinary
                // bytes also consume an item per element.
                budget.items = MAX_INPUT_ITEMS - visits - 4 - extra_items + items_over;
                budget.bytes = MAX_BYTES - bytes - 5 - 12 + bytes_over;
                let result = scope.decode_command(&command, &mut budget);
                if items_over + bytes_over == 0 {
                    let expected = if extra_items == 0 {
                        json!({"$yinz-bytes":"AID/"})
                    } else {
                        json!([0, 128, 255])
                    };
                    assert_eq!(result.unwrap()[key], expected);
                    assert_eq!((budget.items, budget.bytes), (MAX_INPUT_ITEMS, MAX_BYTES));
                } else {
                    assert_eq!(
                        result.unwrap_err().to_string(),
                        "JSON bridge value exceeds size limit"
                    );
                }
            }
        }
    }
}
