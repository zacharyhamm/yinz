use super::*;

/// Neighbouring allocations keep their contents, whatever part of its pages a buffer covers.
#[test]
fn discarding_a_buffer_leaves_its_neighbours_alone() {
    let page = rustix::param::page_size();
    for length in [0, 1, page - 1, page, 3 * page + 7, 64 * page] {
        let before = vec![1u8; page];
        let buffer = vec![2u8; length];
        let after = vec![3u8; page];
        discard(buffer);
        assert!(before.iter().all(|&byte| byte == 1), "{length}");
        assert!(after.iter().all(|&byte| byte == 3), "{length}");
    }
    trim();
}
