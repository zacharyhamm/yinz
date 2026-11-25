use super::prelude::*;
use std::cell::RefCell;

#[test]
fn fatal_returns_the_ok_value() {
    let ok: Result<u8> = Ok(7);
    assert_eq!(ok.fatal(), 7);
}

#[test]
#[should_panic(expected = "Program terminates")]
fn fatal_panics_on_an_error() {
    let err: Result<u8> = Err(anyhow!("boom"));
    err.fatal();
}

#[test]
fn non_fatal_discards_both_variants_without_panicking() {
    let ok: Result<()> = Ok(());
    ok.non_fatal();
    let err: Result<()> = Err(anyhow!("logged, not raised"));
    err.non_fatal();
}

#[test]
fn print_error_passes_the_value_through_and_reports_only_errors() {
    let seen = RefCell::new(Vec::new());
    let ok: Result<&str> = Ok("value");
    assert_eq!(
        ok.print_error(|msg| seen.borrow_mut().push(msg.to_owned()))
            .unwrap(),
        "value"
    );
    assert!(seen.borrow().is_empty());

    let err: Result<&str> = Err(anyhow!("reported"));
    let err = err.print_error(|msg| seen.borrow_mut().push(msg.to_owned()));
    assert_eq!(err.unwrap_err().to_string(), "reported");
    assert_eq!(seen.borrow().as_slice(), ["reported"]);
}
