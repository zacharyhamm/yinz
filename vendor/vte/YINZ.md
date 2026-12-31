Vendored vte 0.15.0 (Apache-2.0 OR MIT). Yinz adds serde serialization of the parser continuation, validation of restored indices, and `Clone` for the parser. Keep this representation versioned by the terminal/session migration contracts when updating vte.

If the input is cut inside a character, an ASCII character behind it is no longer lost when the first bytes of another multi-byte character follow (`partial_utf8_before_ascii_and_partial_utf8`).

With `std`, an OSC string can contain up to 16 MiB between its introducer and terminator, including separators. Overflow frees the buffer immediately and suppresses dispatch through the terminator. Completed commands release buffers larger than 1 KiB. The parser saves the byte count across migration, including the overflow state. After validating a snapshot's indices, call `restore_osc_limit` to account for the bytes and separators retained by older parsers.
