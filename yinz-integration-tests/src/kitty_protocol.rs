//! Byte-level helpers for driving the kitty graphics protocol in whole-app tests.
//!
//! The command builders and the reply grammar are the conformance suite's own, from
//! `yinz_terminal_graphics::kitty_graphics::test_support`. What this module adds is for reading
//! a live pty stream: [`parse_replies`] handles a malformed reply differently, as documented
//! there, and the byte-search helpers back the assertions that the terminal said nothing.

pub use yinz_terminal_graphics::kitty_graphics::test_support::{
    apc, apc_b64, apc_raw, rgb_block, KittyReply,
};

/// Every well-formed graphics reply in a byte stream, in order.
///
/// Unlike `test_support::parse_replies`, this one *skips* anything it cannot parse rather than
/// panicking: it is handed a live pty stream whose last sequence may still be arriving, and it
/// runs inside polling predicates where a panic would be a hard test failure rather than a retry.
/// The cost is that "no reply" and "a malformed reply" look alike here, so a test asserting
/// silence must also check the raw bytes — see [`contains_graphics_apc`].
pub fn parse_replies(bytes: &[u8]) -> Vec<KittyReply> {
    let mut replies = Vec::new();
    let mut rest = bytes;
    while let Some(start) = find_bytes(rest, b"\x1b_G") {
        let after_start = &rest[start..];
        let end = match find_bytes(after_start, b"\x1b\\") {
            Some(end) => end + 2,
            None => break,
        };
        if let Ok(reply) = KittyReply::parse(&after_start[..end]) {
            replies.push(reply);
        }
        rest = &after_start[end..];
    }
    replies
}

/// Whether the stream contains a graphics APC at all, parseable or not. The complement to
/// [`parse_replies`] for tests that assert the terminal said nothing.
pub fn contains_graphics_apc(bytes: &[u8]) -> bool {
    contains_bytes(bytes, b"\x1b_G")
}

pub fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    find_bytes(haystack, needle).is_some()
}

pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub const KITTY_PROBE_ACK: &[u8] = b"\x1b_Gi=31;OK\x1b\\";

/// Complete the capability handshake so the pane believes the host terminal can show images.
pub fn setup_kitty_host(yinz: &crate::TestSession, terminal: &crate::FakePtyHandle) {
    terminal.disable_echo();
    yinz.send_stdin(KITTY_PROBE_ACK);
    // Pixel updates follow capability replies through the same server and screen queues.
    yinz.send_stdin(b"\x1b[6;21;8t");
    terminal.wait_for_cell_size(8, 21);
    wait_for_kitty_host(terminal);
}

/// Wait for the applied capability; keyboard input can overtake the server's host reply.
pub fn wait_for_kitty_host(terminal: &crate::FakePtyHandle) {
    let replies = terminal.tap_stdin();
    let deadline = std::time::Instant::now() + crate::default_timeout();
    let query = b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\";
    terminal.output(query);
    let mut bytes = Vec::new();
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "kitty capability remained unsupported"
        );
        let chunk = replies.recv_deadline(deadline).unwrap_or_else(|error| {
            panic!(
                "kitty probe acknowledgement: {error}; replies={:?}\n{}",
                String::from_utf8_lossy(&bytes),
                crate::test_env::log_tail(40),
            )
        });
        bytes.extend(chunk);
        if let Some(reply) = parse_replies(&bytes)
            .into_iter()
            .find(|r| r.image_id == Some(31))
        {
            if reply.is_ok() {
                return;
            }
            assert_eq!(
                reply.code, "ENOTSUPPORTED",
                "unexpected probe reply: {reply:?}"
            );
            log::info!("kitty handshake: capability not applied yet; {reply:?}");
            bytes.clear();
            terminal.output(query);
        }
    }
}
