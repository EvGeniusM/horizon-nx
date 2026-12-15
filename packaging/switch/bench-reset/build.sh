#!/bin/sh
# Invoked in the NX toolchain's disposable source tree by ./horizon bench build-reset.
set -eu
cfg=/src/bevy-horizon/.cargo/config.toml
sysroot=$(rustc --print sysroot)/lib/rustlib/src/rust/library
# Use devkitA64/newlib's stat layout for std, just as in the main game.
cargo update --config "$cfg" -p libc --manifest-path "$sysroot/Cargo.toml"
if grep -A2 '^name = "libc"' "$sysroot/Cargo.lock" | grep -q '^source = '; then
    echo 'Unpatched libc in std' >&2
    exit 1
fi
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' /src/bevy-horizon/patches/libc/Cargo.toml | head -1)
cargo update --config "$cfg" -p libc --precise "$version"
if grep -A2 '^name = "libc"' Cargo.lock | grep -q '^source = '; then
    echo 'Unpatched libc in bench-reset' >&2
    exit 1
fi
cargo build --locked --release --config "$cfg" -j 3 \
    -Z build-std=core,alloc,std,panic_abort -Z json-target-spec \
    --target /src/bevy-horizon/aarch64-nintendo-horizon.json
nacptool --create 'Horizon Bench Reset' horizon-rust 0.1.0 /tmp/reset.nacp
elf2nro /target/aarch64-nintendo-horizon/release/bench-reset /out/bench-reset.nro \
    --nacp=/tmp/reset.nacp --icon=../icon.jpg
