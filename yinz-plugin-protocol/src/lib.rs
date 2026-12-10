//! Wire decoding and compact byte positions for bare Yinz plugin commands.

mod command;
mod positions;

pub use command::decode_command;
pub use positions::is_compact_command_byte_path;

#[cfg(test)]
#[path = "unit/command.rs"]
mod command_tests;
#[cfg(test)]
#[path = "unit/legacy_wire.rs"]
mod legacy_wire_tests;
#[cfg(test)]
#[path = "unit/positions.rs"]
mod positions_tests;
