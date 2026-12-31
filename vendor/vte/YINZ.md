Vendored vte 0.15.0 (Apache-2.0 OR MIT). Yinz adds serde serialization of the parser continuation, validation of restored indices, and `Clone` for the parser. Keep this representation versioned by the terminal/session migration contracts when updating vte.

If the input is cut inside a character, an ASCII character behind it is no longer lost when the first bytes of another multi-byte character follow (`partial_utf8_before_ascii_and_partial_utf8`).

With `std`, an OSC string can contain up to 16 MiB between its introducer and terminator, including separators. Overflow frees the buffer immediately. The parser ignores all bytes through BEL or ST (ESC followed by `\`), even if the discarded bytes contain another escape sequence. Completed commands release buffers larger than 1 KiB. The byte count and discard state survive migration. After validating a snapshot's indices, call `restore_osc_limit` to account for the bytes and separators retained by older parsers.

While `is_discarding_osc()` is true, input interceptors must leave the first BEL or ST for the parser, even inside a graphics command or theme marker.

After each batch, `take_osc_overflow()` tells web replay to replace its log with a snapshot even if the same batch ended the discarded OSC. This notification is transient. Restoring an oversized OSC sets it again.

For color-heavy output, Yinz handles adjacent escapes directly and keeps `advance_until_terminated` in the CSI parameter loop while checking for termination after each byte. These optimizations preserve the serialized state.
