//! The session REPL accepts evaluation only from the CLI pipe transport.
use super::{PluginProcess, Value};
use crate::plugin_process::{dispatch, Callback};
use yinz_runtime::errors::prelude::*;
use yinz_steel::worker::{check_output, Entry, Group, LifecycleResult, Outcome};
use yinz_types::data::{PipeMessage, PluginCommand};

use yinz_ipc::ipc::{ServerToClientMsg, MAX_IPC_FRAME_LEN};
use yinz_types::data::PipeSource;
use yinz_types::input::layout::RunPluginLocation;

#[cfg(test)]
pub(crate) type ReplPoll = fn(&mut Group<'_>, Entry) -> Result<Outcome<LifecycleResult>>;

impl PluginProcess {
    pub(crate) fn repl_pipe(
        &mut self,
        message: &PipeMessage,
        access: Option<&crate::pipes::ReplDelivery>,
    ) -> Result<Option<bool>> {
        if !matches!(&self.env().plugin_config.location, RunPluginLocation::Yinz(tag) if tag.to_string() == "repl")
            || !matches!(
                message.name.as_str(),
                "__yinz_repl_eval" | "__yinz_repl_close"
            )
        {
            return Ok(None);
        }
        let PipeSource::Cli(pipe) = &message.source else {
            return Ok(Some(false));
        };
        // A bridge delivery has already passed the live ownership check. Only
        // direct callers need a local binding, even before the first claim.
        if access.is_none() {
            let bound = self.repl_pipe.get_or_insert_with(|| pipe.clone());
            anyhow::ensure!(bound == pipe, "REPL belongs to a different CLI pipe");
        }
        #[cfg(test)]
        let _repl = crate::reply_verifier::callback(format!("Repl({pipe})"));
        let close = message.name == "__yinz_repl_close";
        let reply = if close {
            serde_json::json!({"values": [], "output": ""})
        } else if let Err(error) = self.env().require_capability("eval") {
            serde_json::json!({"values": [], "output": "", "error": format!("{error:#}")})
        } else {
            let source = message.payload.as_deref().unwrap_or_default();
            let poll = |worker: &mut Group<'_>, entry| worker.acting(entry).repl_poll();
            #[cfg(test)]
            let poll = self.next_repl_poll.take().unwrap_or(poll);
            let mut reply = Value::Null;
            self.with_lifecycle(|callback| {
                let (value, tick) = callback.evaluate(source, poll)?;
                reply = value;
                Ok(tick)
            })?;
            reply
        };
        let output = encode_reply(pipe, &reply)?;
        dispatch(
            self.env_mut(),
            None,
            None,
            serde_json::to_value(PluginCommand::CliPipeOutput(pipe.clone(), output))?,
        )?;
        dispatch(
            self.env_mut(),
            None,
            None,
            serde_json::to_value(PluginCommand::UnblockCliPipeInput(pipe.clone()))?,
        )?;
        if close {
            dispatch(
                self.env_mut(),
                None,
                None,
                serde_json::to_value(PluginCommand::CloseSelf)?,
            )?;
        }
        Ok(Some(false))
    }
}

impl Callback<'_> {
    pub(crate) fn evaluate(
        &mut self,
        source: &str,
        poll: impl FnOnce(&mut Group<'_>, Entry) -> Result<Outcome<LifecycleResult>>,
    ) -> Result<(Value, LifecycleResult)> {
        let evaluation = match self.selected(self.client, !self.entered, |worker, entry| {
            worker.steel()?.acting(entry).eval(source)
        }) {
            Ok(outcome) if outcome.entry_failed => {
                // Entry failed before Eval could own display or schedule a Poll.
                return Err(self
                    .collect(outcome)
                    .err()
                    .context("expected Steel entry failure")?);
            },
            other => other,
        };
        let mut output = std::mem::take(&mut self.output);
        let values = match evaluation {
            Ok(mut outcome) => {
                outcome.collect_logs(&mut self.logs);
                output.push_str(&outcome.output);
                if outcome.eval_limit {
                    output.clear();
                }
                outcome.result
            },
            Err(error) if self.worker.steel()?.failed() => return Err(error),
            Err(error) => Err(error),
        };
        // Failed Eval left display for a separate Text pull. A successful
        // Eval already included it in the legacy result size.
        if values.is_err() && check_output(&output).is_err() {
            output.clear();
        }
        let poll_result = match self.selected(self.client, false, |worker, entry| {
            poll(worker.steel()?, entry)
        }) {
            Ok(mut outcome) => {
                outcome.collect_logs(&mut self.logs);
                if check_output(&outcome.output).is_ok() {
                    output.push_str(&outcome.output);
                }
                outcome.result
            },
            Err(error) if self.worker.steel()?.failed() => return Err(error),
            // An unsent Poll has no captures and leaves the completed Eval intact.
            Err(error) => Err(error),
        };
        let mut reply = serde_json::Map::new();
        let (values, error) = match values {
            Ok(values) => (values, None),
            Err(error) => (vec![], Some(error)),
        };
        reply.insert(
            "values".into(),
            Value::Array(values.into_iter().map(Value::String).collect()),
        );
        reply.insert("output".into(), Value::String(output));
        let (tick, poll_error) = match poll_result {
            Ok(tick) => (tick, None),
            Err(error) => (LifecycleResult::default(), Some(error)),
        };
        if let Some(error) = poll_error.or(error) {
            let message = error
                .downcast::<String>()
                .unwrap_or_else(|error| format!("{error:#}"));
            reply.insert("error".into(), Value::String(message));
        }
        Ok((Value::Object(reply), tick))
    }
}

#[derive(Default)]
struct ReplyBytes {
    bytes: Vec<u8>,
    overflow: bool,
    limit: usize,
}

impl std::io::Write for ReplyBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.overflow = true;
            return Err(std::io::Error::other("oversized REPL reply"));
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(std::io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn encode_reply(pipe: &str, reply: &Value) -> Result<String> {
    encode_bounded(pipe, reply, MAX_IPC_FRAME_LEN)
}

pub(crate) fn encode_bounded(pipe: &str, reply: &Value, limit: usize) -> Result<String> {
    let mut encoded = ReplyBytes {
        limit,
        ..Default::default()
    };
    let result = serde_json::to_writer(&mut encoded, reply);
    if !encoded.overflow {
        result.context("encoding REPL pipe response")?;
        let output = String::from_utf8(encoded.bytes).context("REPL reply UTF-8")?;
        // cli_pipe_output checks the actual encoded protobuf, including the pipe name.
        match ServerToClientMsg::cli_pipe_output(pipe.into(), output) {
            Ok(ServerToClientMsg::CliPipeOutput { output, .. }) => return Ok(output),
            Ok(_) => bail!("unexpected REPL pipe message"),
            Err(error) if !error.to_string().starts_with("refusing to send a ") => {
                return Err(error)
            },
            Err(_) => (),
        }
    }
    let small = serde_json::json!({"values": [], "output": "", "error": "REPL reply exceeds the 64 MiB IPC limit"});
    let ServerToClientMsg::CliPipeOutput { output, .. } =
        ServerToClientMsg::cli_pipe_output(pipe.into(), small.to_string())?
    else {
        bail!("unexpected REPL pipe message")
    };
    Ok(output)
}
