//! Limits shared by the Steel JSON bridge and engine-free decoders.

use serde_json::Value;
use std::fmt;

pub const MAX_DEPTH: usize = 64;
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_INPUT_ITEMS: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub enum Limit {
    Depth,
    Size,
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Depth => write!(f, "JSON bridge nesting exceeds {MAX_DEPTH}"),
            Self::Size => f.write_str("JSON bridge value exceeds size limit"),
        }
    }
}

impl std::error::Error for Limit {}

pub struct Budget {
    items: usize,
    bytes: usize,
    max_items: usize,
    max_bytes: usize,
}

impl Budget {
    pub fn new(max_items: usize, max_bytes: usize) -> Self {
        Self {
            items: 0,
            bytes: 0,
            max_items,
            max_bytes,
        }
    }

    pub fn visit(&mut self, depth: usize, bytes: usize) -> Result<(), Limit> {
        if depth > MAX_DEPTH {
            return Err(Limit::Depth);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            return Err(Limit::Size);
        }
        self.add_items(1)
    }

    pub fn add_items(&mut self, items: usize) -> Result<(), Limit> {
        if items > self.max_items - self.items {
            return Err(Limit::Size);
        }
        self.items += items;
        Ok(())
    }

    fn visit_json(&mut self, value: &Value, depth: usize) -> Result<(), Limit> {
        self.visit(depth, 0)?;
        match value {
            Value::String(text) => self.visit(depth, text.len())?,
            Value::Array(values) => {
                for value in values {
                    self.visit_json(value, depth + 1)?;
                }
            },
            Value::Object(values) => {
                for (key, value) in values {
                    self.visit(depth, key.len())?;
                    self.visit_json(value, depth + 1)?;
                }
            },
            _ => {},
        }
        Ok(())
    }
}

pub fn check_input(value: &Value) -> Result<(), Limit> {
    Budget::new(MAX_INPUT_ITEMS, MAX_INPUT_BYTES).visit_json(value, 0)
}
