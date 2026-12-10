//! Plugin-defined pane metadata and the limits every pane metadata writer applies.

use std::collections::BTreeMap;

/// Shared plugin-defined entries attached to a pane.
pub type PaneMetadataMap = BTreeMap<String, serde_json::Value>;

pub const MAX_PANE_METADATA_BYTES: usize = 64 * 1024;

/// Entry depth is counted from one, including the outermost value.
pub fn pane_metadata_value_fits_depth(value: &serde_json::Value) -> bool {
    fn fits_depth(value: &serde_json::Value, depth: usize) -> bool {
        depth <= 32
            && match value {
                serde_json::Value::Array(items) => {
                    items.iter().all(|item| fits_depth(item, depth + 1))
                },
                serde_json::Value::Object(items) => {
                    items.values().all(|item| fits_depth(item, depth + 1))
                },
                _ => true,
            }
    }
    fits_depth(value, 1)
}

/// The compact JSON size retained for a nonempty annotation map. The envelope
/// and other panes also need to fit through the plugin bridge.
pub fn pane_metadata_bytes(map: &PaneMetadataMap) -> Result<usize, &'static str> {
    if map.is_empty() {
        return Ok(0);
    }
    if !map.values().all(pane_metadata_value_fits_depth) {
        return Err("pane metadata exceeds 32 levels of nesting");
    }
    struct Size(usize);
    impl std::io::Write for Size {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            if self.0 > MAX_PANE_METADATA_BYTES {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut size = Size(0);
    serde_json::to_writer(&mut size, map).map_err(|_| "pane metadata exceeds 64 KiB")?;
    Ok(size.0)
}
