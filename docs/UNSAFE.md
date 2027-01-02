# Unsafe code

Most crates contain `#![forbid(unsafe_code)]`. A test in
[`xtask/src/unit/metadata.rs`](../xtask/src/unit/metadata.rs) lists the crate roots
that may leave it out. The workspace denies unsafe code in those, so each use has to
be allowed on its own item, with a reason.
`cargo x lint` rejects a use that nothing allows, an `allow` or a missing reason
in place of `#[expect(unsafe_code, reason = "…")]`, and a block without a `SAFETY`
comment. It does not check how much one attribute covers.

## Adding an unsafe block

1. Look for a safe alternative first: `std`, then `rustix` or `nix` for system
   calls, `signal-hook` for signals and `_exit`, `bytemuck` to view values as bytes.
   Between fork and exec use the steps in `yinz_sys::child`.
2. If none fits and the operation is a system or C library call, add a safe
   wrapper to [`yinz-sys`](../yinz-sys/src/lib.rs). Do not repeat it in the caller.
   Put it behind the `full` feature unless the plugin SDK calls it.
3. Put `#[expect(unsafe_code, reason = "…")]` on the smallest item that holds it.
   The reason says why no safe alternative fits.
4. Write a `// SAFETY:` comment that says why the block is sound. An `unsafe fn`
   needs a `# Safety` section that says what its caller must guarantee.

A function that trusts a raw handle or pointer from its caller must be an
`unsafe fn`, even if its body compiles without one.

A root where only tests need unsafe code uses
`#![cfg_attr(not(test), forbid(unsafe_code))]`.

To change environment variables in a test, run it again in a child process with
`yinz_test_support::reexec_test_with`. `std::env::set_var` is unsafe because
another thread may be reading the environment.

## What is left

| Place | Why it cannot be safe |
|---|---|
| `yinz-sys` | `pre_exec`, `dup2`, `execve` without allocation, `atexit`, signal actions, the real-time timer, `select` with descriptors past `FD_SETSIZE` (`poll` rejects terminals on macOS), terminal speeds, `malloc_trim`, `madvise`, raw `statx` and macOS process information. Its callers are safe. |
| `yinz-process/src/pty_host/host.rs` | Takes over a descriptor that arrives as a number in a new process, and closes the others. The server that starts it can be older, so it cannot rely on that server to do so. |
| `yinz-native-terminal/src/render/gl.rs` | OpenGL. The wrapper checks the size of every buffer it passes to the driver. |
| `yinz-native-terminal/src/text/discovery/fontconfig/ffi.rs` | Fontconfig, a C library. |
| `yinz-native-terminal/src/text/font/files.rs` | Maps font files, which another process could change. |
| `yinz-native-terminal`, windows and clipboard | Raw window-system handles, and macOS calls of the clipboard helper. |
| `yinz-display` | Pixels in memory that the app can change at any time. |
| Tests | Fixtures that fork, replace C library functions, count allocations, inspect descriptors by number or share their environment with a server in the same process. |

## Miri

[Miri](https://github.com/rust-lang/miri) runs tests in an interpreter that
reports undefined behavior. It needs a nightly toolchain:

```sh
rustup toolchain install nightly --component miri,rust-src
cargo x ci miri
```

It is not part of `cargo x ci check`, because a new nightly can break it without
a change here. The [Miri workflow](../.github/workflows/miri.yml) runs it weekly
and on demand.

Miri cannot run C libraries, fork or make most system calls, which is what nearly
all the code above does. It therefore covers the pointer handling in `yinz-sys` and
the byte views of render cells in `yinz-types`. The rest relies on its ordinary
tests. To add a test, extend `MIRI_SUITES` in [`xtask/src/ci.rs`](../xtask/src/ci.rs).
Exclude one that Miri cannot run with `#[cfg(not(miri))]`.
