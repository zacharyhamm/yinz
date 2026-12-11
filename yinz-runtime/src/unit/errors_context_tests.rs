use super::*;

#[test]
fn pure_context_changes_only_publish_when_requested() {
    let original = get_current_ctx();
    update_thread_ctx(&ErrorContext::new());
    let mut context = ErrorContext::new();
    context.add_call(ContextType::AsyncTask);
    assert!(get_current_ctx().is_empty());
    update_thread_ctx(&context);
    assert_eq!(get_current_ctx().calls(), context.calls());
    add_call(&mut context, ContextType::StdinHandler);
    assert_eq!(get_current_ctx().calls(), context.calls());
    let rendered = format_context(&context);
    assert!(rendered.starts_with("Originating Thread(s)\n\t\u{1b}[0;0m1. "));
    assert!(rendered.contains("AsyncTask"));
    assert!(rendered.contains("AcceptInput"));
    update_thread_ctx(&original);
}

#[test]
fn instruction_labels_render_with_their_thread() {
    colored::control::set_override(false);
    let mut context = ErrorContext::new();
    context.add_call(ContextType::Screen("Render"));
    context.add_call(ContextType::Pty("SpawnTerminal"));
    context.add_call(ContextType::IPCServer("Render"));
    assert_eq!(
        format_context_type(ContextType::Screen("ScrollUp")),
        "screen_thread: ScrollUp"
    );
    assert_eq!(format_context_type(ContextType::Empty), "");
    assert_eq!(
        format_context(&context),
        "Originating Thread(s)\n\
         \t\u{1b}[0;0m1. screen_thread: Render\n\
         \t\u{1b}[0;0m2. pty_thread: SpawnTerminal\n\
         \t\u{1b}[0;0m3. ipc_server: Render\n"
    );
    colored::control::unset_override();
}
