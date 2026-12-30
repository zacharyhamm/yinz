//! Bind typed buffers to the wire leaves described in positions.

use std::collections::HashMap;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use yinz_types::{
    compact_bytes::{decode, encode, MAX_BYTES},
    plugin_data::{DataRows, DataValue},
};

use crate::positions::{visit_slots, Descriptor, Location, Slot};

pub(crate) type Bindings<T> = HashMap<Location, T>;

pub(crate) fn take<T>(buffers: &mut Bindings<T>, location: Location) -> Result<T> {
    buffers
        .remove(&location)
        .with_context(|| format!("missing bytes for {location:?}"))
}

pub(crate) fn finish<T>(buffers: &Bindings<T>) -> Result<()> {
    ensure!(
        buffers.is_empty(),
        "unmatched binary slots: {:?}",
        buffers.keys()
    );
    Ok(())
}

pub(crate) fn insert(
    mut value: Value,
    descriptors: &[Descriptor],
    mut buffers: Bindings<impl AsRef<[u8]>>,
    separate_fields: bool,
) -> Result<Value> {
    let mut budget = Budget::new(MAX_BYTES, separate_fields);
    visit_slots(&mut value, descriptors, false, |location, placeholder| {
        ensure!(
            empty_array(placeholder),
            "expected an empty byte placeholder at {location:?}"
        );
        let bytes = take(&mut buffers, location)?;
        budget.charge(bytes.as_ref().len())?;
        *placeholder = encode(bytes.as_ref()).context("encoding compact bytes")?;
        Ok(())
    })?;
    finish(&buffers)?;
    Ok(value)
}

pub(crate) fn extract(
    value: &mut Value,
    descriptors: &[Descriptor],
    limit: usize,
    separate_fields: bool,
) -> Result<Bindings<Vec<u8>>> {
    let mut budget = Budget::new(limit, separate_fields);
    let mut buffers = Bindings::new();
    visit_slots(value, descriptors, true, |location, field| {
        // The length of a legacy array is already its decoded size.
        let bytes = if let Some(items) = field.as_array() {
            budget.charge(items.len())?;
            decode(field)
        } else {
            let bytes = decode(field).context("decoding compact byte payload")?;
            budget.charge(bytes.len())?;
            Ok(bytes)
        }
        .context("decoding typed byte field")?;
        ensure!(
            buffers.insert(location, bytes).is_none(),
            "duplicate binary slot {location:?}"
        );
        *field = Value::Array(Vec::new());
        Ok(())
    })?;
    Ok(buffers)
}

struct Budget {
    total: usize,
    limit: usize,
    separate_fields: bool,
}

impl Budget {
    fn new(limit: usize, separate_fields: bool) -> Self {
        Self {
            total: 0,
            limit,
            separate_fields,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.total = if self.separate_fields {
            bytes
        } else {
            self.total.saturating_add(bytes)
        };
        ensure!(
            self.total <= self.limit,
            "binary payload exceeds {} decoded bytes",
            self.limit
        );
        Ok(())
    }
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

pub(crate) fn project_rows(rows: &DataRows) -> Result<(Value, Bindings<&[u8]>)> {
    let mut buffers = Bindings::new();
    let values = rows
        .rows
        .iter()
        .enumerate()
        .map(|(row, cells)| {
            cells
                .iter()
                .enumerate()
                .map(|(column, cell)| match cell {
                    DataValue::Blob(bytes) => {
                        buffers.insert(
                            Location::repeated(Slot::RowBlob, row, column),
                            bytes.as_slice(),
                        );
                        Ok(json!({"Blob": []}))
                    },
                    _ => serde_json::to_value(cell).context("projecting plugin data cell"),
                })
                .collect::<Result<Vec<_>>>()
                .map(Value::Array)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut data = json!({
        "columns": rows.columns,
        "rows": null,
        "truncated": rows.truncated,
        "next_cursor": rows.next_cursor,
    });
    data["rows"] = Value::Array(values);
    Ok((data, buffers))
}

pub(crate) fn restore_rows(rows: &mut DataRows, buffers: &mut Bindings<Vec<u8>>) -> Result<()> {
    for (row, cells) in rows.rows.iter_mut().enumerate() {
        for (column, cell) in cells.iter_mut().enumerate() {
            if let DataValue::Blob(bytes) = cell {
                *bytes = take(buffers, Location::repeated(Slot::RowBlob, row, column))?;
            }
        }
    }
    Ok(())
}
