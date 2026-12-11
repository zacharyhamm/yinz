//! Panic and error reports label each received instruction with its own variant name, through
//! the `strum_macros::IntoStaticStr` derive on every bus instruction enum. Nothing maps those
//! names onto another enum, so a new variant needs no edit outside the enum that declares it.

use crate::background_jobs::BackgroundJob;
use crate::plugins::PluginInstruction;
use crate::pty::PtyInstruction;
use crate::pty_writer::PtyWriteInstruction;
use crate::screen::ScreenInstruction;
use crate::ServerInstruction;
use yinz_types::diagnostics::{ContextType, ErrorContext};
use yinz_types::internal_ids::{ClientId, PluginId};

fn label<'a, T>(instruction: &'a T) -> &'static str
where
    &'a T: Into<&'static str>,
{
    instruction.into()
}

/// The rendered context without its terminal colour codes.
fn plain(rendered: &str) -> String {
    let mut out = String::new();
    let mut chars = rendered.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn every_bus_enum_labels_an_instruction_with_its_variant_name() {
    assert_eq!(label(&ScreenInstruction::Render), "Render");
    // Labels that used to be remapped onto another context now name the real instruction.
    assert_eq!(
        label(&ScreenInstruction::RenderWriterReady),
        "RenderWriterReady"
    );
    assert_eq!(label(&ScreenInstruction::Exit), "Exit");
    assert_eq!(
        label(&PtyInstruction::UpdateAndReportCwds),
        "UpdateAndReportCwds"
    );
    assert_eq!(label(&PtyInstruction::Exit), "Exit");
    assert_eq!(label(&PluginInstruction::Exit), "Exit");
    assert_eq!(
        label(&PluginInstruction::PluginTick(
            PluginId::new(1),
            ClientId::new(1),
            0
        )),
        "PluginTick"
    );
    assert_eq!(label(&ServerInstruction::Render(None)), "Render");
    assert_eq!(
        label(&ServerInstruction::ClipboardUpdate(Default::default())),
        "ClipboardUpdate"
    );
    assert_eq!(
        label(&PtyWriteInstruction::StartCachingResizes),
        "StartCachingResizes"
    );
    assert_eq!(label(&PtyWriteInstruction::Exit), "Exit");
    assert_eq!(label(&BackgroundJob::Exit), "Exit");
}

#[test]
fn format_context_names_the_thread_and_the_instruction() {
    let mut context = ErrorContext::new();
    context.add_call(ContextType::Screen(label(&ScreenInstruction::Render)));
    context.add_call(ContextType::Pty(label(&PtyInstruction::Exit)));
    context.add_call(ContextType::Plugin(label(&PluginInstruction::Exit)));
    context.add_call(ContextType::IPCServer(label(&ServerInstruction::Render(
        None,
    ))));
    context.add_call(ContextType::PtyWrite(label(
        &PtyWriteInstruction::StartCachingResizes,
    )));
    context.add_call(ContextType::BackgroundJob(label(&BackgroundJob::Exit)));
    assert_eq!(
        plain(&yinz_runtime::errors::format_context(&context)),
        "Originating Thread(s)\n\
         \t1. screen_thread: Render\n\
         \t2. pty_thread: Exit\n\
         \t3. plugin_thread: Exit\n\
         \t4. ipc_server: Render\n\
         \t5. pty_writer_thread: StartCachingResizes\n\
         \t6. background_jobs_thread: Exit\n"
    );
}

#[test]
fn asynchronous_plugin_events_preserve_generation_and_legacy_routing() {
    use yinz_types::data::Event;

    let plugin = PluginId::new(7);
    let client = ClientId::new(2);
    let tagged =
        PluginInstruction::for_plugin_event(plugin, client, Some(41), Event::InputReceived);
    assert!(matches!(
        tagged,
        PluginInstruction::PluginEvent(id, origin, 41, Event::InputReceived)
            if id == plugin && origin == client
    ));
    match PluginInstruction::for_plugin_event(plugin, client, None, Event::InputReceived) {
        PluginInstruction::Update(events) => {
            assert_eq!(
                events,
                vec![(Some(plugin), Some(client), Event::InputReceived)]
            );
        },
        other => panic!("legacy completion changed routing: {other:?}"),
    }
}
