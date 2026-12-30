use super::*;
use anyhow::{ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io;

/// Exact compact payload length without buffering a second frame.
pub fn measure(value: &impl Serialize) -> anyhow::Result<usize> {
    struct Count(usize);
    impl io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_add(buf.len())
                .ok_or_else(|| io::Error::other("JSON length overflow"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).context("measure protocol JSON")?;
    Ok(count.0)
}

/// Keep the spelling until the role, phase and whole terminal are known.
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Port {
    Text(String),
    Encoded(#[serde(deserialize_with = "object")] Encoded),
}
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Encoded {
    #[cfg_attr(
        any(test, feature = "schema"),
        schemars(schema_with = "yinz_types::compact_bytes::base64_schema")
    )]
    base64_utf8: String,
}
impl From<String> for Port {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl Default for Port {
    fn default() -> Self {
        Self::Text(String::new())
    }
}
fn encoded_len(n: usize) -> anyhow::Result<usize> {
    n.div_ceil(3)
        .checked_mul(4)
        .context("base64 length overflow")
}
impl Port {
    pub fn into_text(self, limit: usize) -> anyhow::Result<String> {
        let text = match self {
            Self::Text(s) => s,
            Self::Encoded(e) => {
                let s = e.base64_utf8;
                ensure!(
                    s.len() <= encoded_len(limit)? && s.len() % 4 == 0,
                    "invalid encoded port length"
                );
                let padding = s.len() - s.trim_end_matches('=').len();
                ensure!(padding <= 2, "invalid port padding");
                let n = (s.len() / 4 * 3)
                    .checked_sub(padding)
                    .context("invalid padding length")?;
                ensure!(n <= limit, "oversized port");
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(n).context("reserve decoded port")?;
                bytes.resize(n, 0);
                ensure!(
                    STANDARD
                        .decode_slice(s, &mut bytes)
                        .context("invalid base64 port")?
                        == n,
                    "invalid decoded length"
                );
                String::from_utf8(bytes).context("invalid UTF-8 port")?
            },
        };
        ensure!(text.len() <= limit, "oversized port");
        Ok(text)
    }
    pub(crate) fn text(&self) -> anyhow::Result<&str> {
        match self {
            Self::Text(s) => Ok(s),
            _ => anyhow::bail!("expected text port"),
        }
    }
}

/// Raw byte limits for the two independently charged phases.
#[derive(Clone, Copy)]
pub struct PortLimits {
    pub frame: usize,
    pub display: usize,
    pub log: usize,
}
pub const PORTS: PortLimits = PortLimits {
    frame: MAX_FRAME,
    display: 16 << 20,
    log: 4 << 20,
};
/// Required Err text for the synchronized EvalLimit detail.
pub const EVAL_LIMIT: &str =
    "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";
pub const INIT_LIMIT: &str = "worker initialization error exceeds public frame limit";

impl Finished {
    pub fn success(exchange_id: u64, value: Value) -> Self {
        Self {
            exchange_id,
            value: Ok(value),
            render_requested: false,
            loaded: false,
            output: Port::default(),
            diagnostics: Port::default(),
            busy: None,
            worker_init: None,
            error_detail: None,
            edit: None,
        }
    }
    fn ports(&mut self) -> anyhow::Result<[&mut Port; 4]> {
        let eval = &mut self
            .worker_init
            .as_mut()
            .context("missing worker_init")?
            .eval;
        Ok([
            &mut eval.output,
            &mut eval.diagnostics,
            &mut self.output,
            &mut self.diagnostics,
        ])
    }
    // Cost of the externally tagged Finished wrapper is 13 bytes.
    fn selection(&mut self, limits: PortLimits) -> anyhow::Result<([bool; 4], usize)> {
        let n = measure(self)?.checked_add(13).context("terminal length")?;
        let mut total = n;
        let mut flags = [false; 4];
        for (i, p) in self.ports()?.into_iter().enumerate() {
            let s = p.text()?;
            ensure!(
                s.len()
                    <= if i % 2 == 0 {
                        limits.display
                    } else {
                        limits.log
                    },
                "oversized phase port"
            );
            if n > limits.frame {
                let plain = measure(p)?;
                let encoded = encoded_len(s.len())?
                    .checked_add(18)
                    .context("encoded port length")?;
                if encoded < plain {
                    flags[i] = true;
                    total -= plain - encoded;
                }
            }
        }
        Ok((flags, total))
    }
    /// Choose the lossless one-frame spelling after standalone admission.
    pub fn select_named(&mut self, limits: PortLimits) -> anyhow::Result<usize> {
        let (mut flags, mut size) = self.selection(limits)?;
        if size > limits.frame {
            ensure!(
                self.value.is_err() && !matches!(self.error_detail, Some(ErrorDetail::EvalLimit)),
                "named terminal cannot fit"
            );
            let origin = match self.worker_init.as_ref().context("missing phase")?.phase {
                Phase::Bind => Origin::Bind,
                Phase::Eval if matches!(self.error_detail, Some(ErrorDetail::Setup(_))) => {
                    Origin::Setup
                },
                Phase::Eval => Origin::Eval,
            };
            self.value = Err(INIT_LIMIT.into());
            self.error_detail = Some(ErrorDetail::InitErrorLimit(origin));
            (flags, size) = self.selection(limits)?;
        }
        ensure!(size <= limits.frame, "oversized named terminal");
        for (port, encode) in self.ports()?.into_iter().zip(flags) {
            if encode {
                let text = port.text()?;
                let mut base64_utf8 = String::new();
                base64_utf8
                    .try_reserve_exact(encoded_len(text.len())?)
                    .context("reserve encoded port")?;
                STANDARD.encode_string(text, &mut base64_utf8);
                *port = Port::Encoded(Encoded { base64_utf8 });
            }
        }
        Ok(size)
    }
    /// Decode and validate all four fields before making either phase visible.
    pub fn validate_named(&mut self, limits: PortLimits) -> anyhow::Result<()> {
        let mut flags = [false; 4];
        for (i, p) in self.ports()?.into_iter().enumerate() {
            flags[i] = matches!(p, Port::Encoded(_));
            *p = Port::Text(std::mem::take(p).into_text(if i % 2 == 0 {
                limits.display
            } else {
                limits.log
            })?);
        }
        let (expected, size) = self.selection(limits)?;
        ensure!(
            size <= limits.frame && flags == expected,
            "noncanonical named terminal"
        );
        self.validate_phases()
    }

    pub(super) fn validate_binary_ports(&self, limits: PortLimits) -> anyhow::Result<()> {
        let eval = &self
            .worker_init
            .as_ref()
            .context("missing worker_init")?
            .eval;
        ensure!(
            eval.output.text()?.len() <= limits.display
                && eval.diagnostics.text()?.len() <= limits.log,
            "oversized eval capture"
        );
        self.output.text()?;
        self.diagnostics.text()?;
        self.validate_phases()
    }

    fn validate_phases(&self) -> anyhow::Result<()> {
        let phase = self.worker_init.as_ref().context("missing phase")?.phase;
        ensure!(
            self.edit.is_none() && !self.loaded && !self.render_requested && self.busy.is_some(),
            "invalid named flags"
        );
        if phase == Phase::Eval {
            ensure!(
                self.value.is_err()
                    && self.output.text()?.is_empty()
                    && self.diagnostics.text()?.is_empty(),
                "unexpected bind data"
            );
        }
        ensure!(
            matches!(&self.value, Ok(Value::Unit) | Err(_))
                && (self.value.is_ok() || self.busy == Some(false)),
            "invalid named outcome"
        );
        match &self.error_detail {
            None => {},
            Some(ErrorDetail::InitErrorLimit(origin)) => ensure!(
                self.value.as_ref().err().is_some_and(|s| s == INIT_LIMIT)
                    && (*origin == Origin::Bind) == (phase == Phase::Bind),
                "wrong init limit phase"
            ),
            Some(ErrorDetail::Setup(_) | ErrorDetail::EvalLimit) => ensure!(
                self.value.is_err() && phase == Phase::Eval,
                "invalid eval detail"
            ),
            _ => anyhow::bail!("unexpected named error detail"),
        }
        Ok(())
    }
}
