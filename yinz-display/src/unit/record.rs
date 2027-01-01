use super::*;
use crate::socket::is_reference;

#[test]
fn an_app_is_never_mistaken_for_a_pane() {
    let app = AppId::random().unwrap();
    assert_ne!(app, AppId::random().unwrap());
    assert_eq!(AppId::parse(app.as_str()), Some(app.clone()));
    assert!(!is_reference(app.as_str()));
    for name in [
        "0123456789ab",
        "app-",
        "app-0123456789abcde",
        "app-0123456789abcdef0",
        "app-0123456789abcdeF",
        "app-0123456789abcde/",
        "../app-0123456789abcdef",
    ] {
        assert_eq!(AppId::parse(name), None, "{name:?}");
        assert!(serde_json::from_value::<AppId>(name.into()).is_err());
    }
    for file in [app.to_string(), app.record(), app.display()] {
        assert!(!is_reference(&file));
        assert_eq!(AppId::of_file(&file), Some(app.clone()));
        assert_eq!(AppId::of_record(&file).is_some(), file == app.record());
    }
    assert_eq!(AppId::of_file("app-0123456789abcdef.txt"), None);
}
