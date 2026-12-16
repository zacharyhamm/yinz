use super::{json, walk_json, JsonBudget, MAX_JSON_ITEMS};

#[test]
fn projection_checks_container_width_before_stripping_annotations() {
    let row = json!([{"pane_annotations":{"build.state":"green"}}]);
    let mut fits = row.clone();
    let mut budget = JsonBudget {
        projection_values: MAX_JSON_ITEMS - 3,
        visits: MAX_JSON_ITEMS - 3,
        ..JsonBudget::default()
    };
    walk_json(&mut fits, true, 0, &mut budget).expect("row fits the projection budget");
    assert_eq!(fits, json!([{}]));

    let mut over = row;
    let mut budget = JsonBudget {
        projection_values: MAX_JSON_ITEMS - 2,
        visits: MAX_JSON_ITEMS - 2,
        ..JsonBudget::default()
    };
    assert!(walk_json(&mut over, true, 0, &mut budget).is_err());
}
