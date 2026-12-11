use super::*;

fn assert_copy<T: Copy>() {}

#[test]
fn context_stays_copy_and_keeps_a_bounded_stack() {
    assert_copy::<ErrorContext>();
    assert_copy::<ContextType>();
    let mut context = ErrorContext::new();
    assert!(context.is_empty());
    context.add_call(ContextType::Screen("Render"));
    let copied = context;
    assert_eq!(copied.calls(), context.calls());
    for _ in 0..10 {
        context.add_call(ContextType::AsyncTask);
    }
    assert_eq!(context.calls().len(), MAX_THREAD_CALL_STACK);
    assert_eq!(context.calls()[0], ContextType::Screen("Render"));
    assert!(context.calls()[1..]
        .iter()
        .all(|c| *c == ContextType::AsyncTask));
    assert_eq!(copied.calls()[1], ContextType::Empty);
}
