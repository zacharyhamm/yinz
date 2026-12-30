#!/usr/bin/env bash
# Build and package one release archive from the checkout in the current directory.
# The @yinz/release behavior pipes this into the Linux container or the macOS host.
# Usage: build.sh TARGET TAG RUST_VERSION
set -euo pipefail

main() {
    local target=$1 version
    export RELEASE_TAG=$2
    # Overrides rust-toolchain.toml so every archive comes from the same compiler.
    export RUSTUP_TOOLCHAIN=$3
    case $target in
        x86_64-unknown-linux-gnu)
            cargo build --release --locked --bin yinz
            python3 scripts/release/package.py "$target"
            ;;
        aarch64-unknown-linux-gnu)
            cargo build --release --locked --bin yinz --target "$target"
            python3 scripts/release/package.py "$target" --cross
            # Cross packaging never runs the binary, so check its version here.
            version=$(qemu-aarch64-static -L /usr/aarch64-linux-gnu "target/$target/release/yinz" --version)
            if [[ $version != "yinz ${RELEASE_TAG#v}" ]]; then
                echo "Unexpected version: $version" >&2
                exit 1
            fi
            echo "$version"
            ;;
        aarch64-apple-darwin)
            # Noninteractive SSH skips the profile that adds these.
            export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
            rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --no-self-update
            caffeinate -i cargo build --release --locked --bin yinz
            python3 scripts/release/package.py "$target"
            ;;
        *)
            echo "Unsupported release target: $target" >&2
            exit 1
            ;;
    esac
}

# The script itself arrives on stdin, so commands must not read from it.
main "$@" </dev/null
