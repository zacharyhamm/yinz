//! Error context system based on a thread-local representation of the call stack, itself based on
//! the instructions that are sent between threads.
//!
//! # Help wanted
//!
//! There is an ongoing endeavor to improve the state of error handling in yinz. Currently, many
//! functions rely on [`unwrap`]ing [`Result`]s rather than returning and hence propagating
//! potential errors. New code returns them with context instead; see the Conventions section of
//! `AGENTS.md`. Upstream Zellij, which this system comes from, describes it further in [its docs
//! about error handling](https://github.com/zellij-org/zellij/tree/main/docs/ERROR_HANDLING.md).

//!
//! The prelude, `LoggableError`, `FatalError`, `YinzError` and `ErrorInstruction` live in the
//! lightweight `yinz-errors` crate and are re-exported here, so existing
//! `yinz_runtime::errors::prelude::*` imports keep compiling during the migration.
//!
//! `ToAnyhow` stays here. Its `SendError` impl targets crossbeam's
//! `SendError<(T, ErrorContext)>` through [`crate::channels`]. Implementing a `yinz-errors` trait
//! for that foreign type in this crate would hit orphan rule E0117, and moving the impl into
//! `yinz-errors` would drag crossbeam and the debug flag into it. Keeping it here also keeps the
//! adapter beside the host channel implementation, as the panic hook and thread context are.

use anyhow::Context;
use colored::*;
use log::error;
use std::sync::OnceLock;

pub use yinz_errors::{ErrorInstruction, FatalError, LoggableError, YinzError};

/// Re-exports of common error-handling code: `yinz_errors::prelude` plus [`ToAnyhow`].
pub mod prelude {
    pub use super::ToAnyhow;
    pub use yinz_errors::prelude::*;
}

/// Whether channel and lock failures include the unsent message or poisoned value. Set once at
/// startup from `--debug`; see [`set_debug_mode`].
static DEBUG_MODE: OnceLock<bool> = OnceLock::new();

/// Record the process's debug mode. A second call with the same value is accepted; a conflicting
/// one is an error instead of silently changing how later failures render.
pub fn set_debug_mode(debug: bool) -> anyhow::Result<()> {
    match DEBUG_MODE.set(debug) {
        Ok(()) => Ok(()),
        Err(_) if DEBUG_MODE.get() == Some(&debug) => Ok(()),
        Err(_) => Err(anyhow::anyhow!(
            "debug mode was already set to {:?}",
            DEBUG_MODE.get()
        )),
    }
}

/// Verbose until set, as before the setting had an owner.
fn debug_mode() -> bool {
    *DEBUG_MODE.get().unwrap_or(&true)
}

use yinz_types::diagnostics::{ContextType, ErrorContext};

pub use panic_context::*;

mod panic_context {
    use super::*;
    use crate::channels::{SenderWithContext, ASYNCOPENCALLS, OPENCALLS};
    use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme, Report};
    use std::panic::PanicHookInfo;
    use thiserror::Error as ThisError;

    #[derive(Debug, ThisError, Diagnostic)]
    #[error("{0}{backtrace}", backtrace = self.show_backtrace())]
    #[diagnostic(help("{}", self.show_help()))]
    struct Panic(String, std::path::PathBuf);

    impl Panic {
        // We already capture a backtrace with `anyhow` using the `backtrace` crate in the background.
        // The advantage is that this is the backtrace of the real errors source (i.e. where we first
        // encountered the error and turned it into an `anyhow::Error`), whereas the backtrace recorded
        // here is the backtrace leading to the call to any `panic`ing function. Since now we propagate
        // errors up before `unwrap`ing them (e.g. in `yinz_screen::screen_thread_main`), the
        // former is what we really want to diagnose.
        // We still keep the second one around just in case the first backtrace isn't meaningful or
        // non-existent in the first place (Which really shouldn't happen, but you never know).
        fn show_backtrace(&self) -> String {
            if let Ok(var) = std::env::var("RUST_BACKTRACE")
                && !var.is_empty()
                && var != "0"
            {
                return format!("\n\nPanic backtrace:\n{:?}", backtrace::Backtrace::new());
            }
            "".into()
        }

        fn show_help(&self) -> String {
            format!(
                "If you are seeing this message, it means that something went wrong.

-> To get additional information, check the log at: {}
-> To see a backtrace next time, reproduce the error with: RUST_BACKTRACE=1 yinz [...]
-> To help us fix this, please open an issue: https://github.com/zacharyhamm/yinz/issues

",
                self.1.display()
            )
        }
    }

    /// Custom panic handler/hook. Prints the [`ErrorContext`], and names `log_file` in its help.
    pub fn handle_panic<T>(
        info: &PanicHookInfo<'_>,
        sender: Option<&SenderWithContext<T>>,
        log_file: &std::path::Path,
    ) where
        T: ErrorInstruction,
    {
        use std::{process, thread};
        let thread = thread::current();
        let thread = thread.name().unwrap_or("unnamed");

        let msg = match info.payload().downcast_ref::<&'static str>() {
            Some(s) => Some(*s),
            None => info.payload().downcast_ref::<String>().map(|s| &**s),
        }
        .unwrap_or("An unexpected error occurred!");

        let err_ctx = OPENCALLS.with(|ctx| *ctx.borrow());

        let mut report: Report = Panic(
            format!("\u{1b}[0;31m{}\u{1b}[0;0m", msg),
            log_file.to_path_buf(),
        )
        .into();

        let mut location_string = String::new();
        if let Some(location) = info.location() {
            location_string = format!(
                "At {}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            );
            report = report.wrap_err(location_string.clone());
        }

        if !err_ctx.is_empty() {
            report = report.wrap_err(format_context(&err_ctx));
        }

        report = report.wrap_err(format!(
            "Thread '\u{1b}[0;31m{}\u{1b}[0;0m' panicked.",
            thread
        ));

        error!(
            "Panic occurred:
             thread: {}
             location: {}
             message: {}",
            thread, location_string, msg
        );

        if thread == "main" || sender.is_none() {
            // here we only show the first line because the backtrace is not readable otherwise
            // a better solution would be to escape raw mode before we do this, but it's not trivial
            // to get os_input here
            println!("\u{1b}[2J{}", fmt_report(report));
            process::exit(1);
        } else if let Some(sender) = sender {
            let _ = sender.send(T::error(fmt_report(report)));
        }
    }

    pub fn get_current_ctx() -> ErrorContext {
        ASYNCOPENCALLS
            .try_with(|ctx| *ctx.borrow())
            .unwrap_or_else(|_| OPENCALLS.with(|ctx| *ctx.borrow()))
    }

    fn fmt_report(diag: Report) -> String {
        let mut out = String::new();
        if GraphicalReportHandler::new_themed(GraphicalTheme::unicode())
            .render_report(&mut out, diag.as_ref())
            .is_err()
        {
            // A panic hook must still deliver an error if its renderer fails.
            return "failed to render the panic report".to_owned();
        }
        out
    }

    /// Publish a received or extended context to the current task or thread.
    pub fn update_thread_ctx(context: &ErrorContext) {
        ASYNCOPENCALLS
            .try_with(|ctx| *ctx.borrow_mut() = *context)
            .unwrap_or_else(|_| OPENCALLS.with(|ctx| *ctx.borrow_mut() = *context));
    }

    pub fn add_call(context: &mut ErrorContext, call: ContextType) {
        context.add_call(call);
        update_thread_ctx(context);
    }

    /// Helper trait to convert error types that don't satisfy `anyhow`s trait requirements to
    /// anyhow errors.
    pub trait ToAnyhow<U> {
        fn to_anyhow(self) -> anyhow::Result<U>;
    }

    /// `SendError` doesn't satisfy `anyhow`s trait requirements due to `T` possibly being a
    /// `PluginInstruction` type, which wraps an `mpsc::Send` and isn't `Sync`. Due to this, in turn,
    /// the whole error type isn't `Sync` and doesn't work with `anyhow` (or pretty much any other
    /// error handling crate).
    ///
    /// Takes the `SendError` and creates an `anyhow` error type with the message that was sent
    /// (formatted as string), attaching the [`ErrorContext`] as anyhow context to it.
    impl<T: std::fmt::Debug, U> ToAnyhow<U>
        for Result<U, crate::channels::SendError<(T, ErrorContext)>>
    {
        fn to_anyhow(self) -> anyhow::Result<U> {
            match self {
                Ok(val) => anyhow::Ok(val),
                Err(e) => {
                    let (msg, context) = e.into_inner();
                    if super::debug_mode() {
                        Err(anyhow::anyhow!(
                            "failed to send message to channel: {:#?}",
                            msg
                        ))
                        .with_context(|| format_context(&context))
                    } else {
                        Err(anyhow::anyhow!("failed to send message to channel"))
                            .with_context(|| format_context(&context))
                    }
                },
            }
        }
    }

    impl<U> ToAnyhow<U> for Result<U, std::sync::PoisonError<U>> {
        fn to_anyhow(self) -> anyhow::Result<U> {
            match self {
                Ok(val) => anyhow::Ok(val),
                Err(e) => {
                    if super::debug_mode() {
                        Err(anyhow::anyhow!("cannot acquire poisoned lock for {e:#?}"))
                    } else {
                        Err(anyhow::anyhow!("cannot acquire poisoned lock"))
                    }
                },
            }
        }
    }
}

pub fn format_context_type(context: ContextType) -> String {
    let (thread, label) = match context {
        ContextType::Screen(label) => ("screen_thread:", label),
        ContextType::Pty(label) => ("pty_thread:", label),
        ContextType::Plugin(label) => ("plugin_thread:", label),
        ContextType::Client(label) => ("main_thread:", label),
        ContextType::IPCServer(label) => ("ipc_server:", label),
        ContextType::StdinHandler => ("stdin_handler_thread:", "AcceptInput"),
        ContextType::AsyncTask => ("stream_terminal_bytes:", "AsyncTask"),
        ContextType::PtyWrite(label) => ("pty_writer_thread:", label),
        ContextType::BackgroundJob(label) => ("background_jobs_thread:", label),
        ContextType::Empty => return String::new(),
    };
    format!("{} {}", thread.purple(), label.green())
}

/// Render diagnostic context using the runtime's terminal color policy.
pub fn format_context(context: &ErrorContext) -> String {
    use std::fmt::Write;
    let mut output = String::from("Originating Thread(s)\n");
    for (index, call) in context.calls().iter().enumerate() {
        if *call == ContextType::Empty {
            break;
        }
        writeln!(
            output,
            "\t\u{1b}[0;0m{}. {}",
            index + 1,
            format_context_type(*call)
        )
        .expect("writing to a String cannot fail");
    }
    output
}

#[cfg(test)]
#[path = "unit/errors_context_tests.rs"]
mod context_tests;
