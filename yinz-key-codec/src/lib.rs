//! Terminal key protocols: the kitty and legacy key encodings with their byte-level decode
//! helpers, the kitty keyboard parser, and the input parser vendored from termwiz.
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )
)]

#[cfg(not(target_family = "wasm"))]
pub mod keyboard_parser;
#[cfg(not(target_family = "wasm"))]
pub mod keys;
pub mod vendored;
