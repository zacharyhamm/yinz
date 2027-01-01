# libxkbcommon 1.13.3

`yinz-display/build.rs` compiles these files into a static library, so `yinz` starts on hosts
without libxkbcommon and its builds need no extra package. Smithay always links the library.
Yinz changes no upstream file.

| | |
| --- | --- |
| Source | <https://github.com/xkbcommon/libxkbcommon/archive/refs/tags/xkbcommon-1.13.3.tar.gz> |
| SHA-256 | `b50339154ec5351fe985cfa874cd3367e1e656b2688a1f23f3ed856fbb94d6f2` |
| License | MIT and similar, see `LICENSE` |

- `src/` and `include/` hold the files of `libxkbcommon_sources` in `meson.build` and the headers
  that they include. The X11 and registry libraries, tools and tests are left out.
- `generated/parser.c` and `generated/parser.h` come from Bison 3.8.2, run in this directory:

  ```sh
  bison --no-lines --defines=generated/parser.h -o generated/parser.c -p _xkbcommon_ src/xkbcomp/parser.y
  ```

- `generated/config.h` is written by hand. It holds what Meson finds on Linux with glibc.

To update, replace the files from a new release, run Bison again, and compare `config.h` with the
`configh_data` lines of the new `meson.build`. `build.rs` compiles every `.c` file here.
