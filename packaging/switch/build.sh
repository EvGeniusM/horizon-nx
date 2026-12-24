#!/bin/sh
# Builds horizon-client for the Switch (aarch64-nintendo-horizon) in bevy-horizon's toolchain
# container and packs it into an NRO with pack.sh.
# Usage: sh packaging/switch/build.sh [vulkan|deko3d] [output.nro]
#   vulkan  draws through Vulkan on NVK (horizon-nx/vulkan), the released renderer (default)
#   deko3d  draws through deko3d, the console's own GPU API (third_party/wgpu_deko3d); no NVK
#   output  where the NRO goes (default target/aarch64-nintendo-horizon/release/horizon-<renderer>.nro)
#
# What the container mounts, each overridable:
#   HX_BEVY_HORIZON  bevy-horizon checkout (target spec, .cargo/config.toml and its crate patches).
#                    Default: a cache folder, ~/.cache/horizon-switch/bevy-horizon (or
#                    $XDG_CACHE_HOME), cloned from github.com/JohnUzoka/bevy-horizon and checked
#                    out at BEVY_HORIZON_REV. An override must already be at BEVY_HORIZON_REV.
#   HX_NVK_LIB       vulkan: the folder holding NVK's libvulkan_bh.a (required)
#   HX_DEKO3D_LIB    deko3d: the folder holding bevy-horizon's libuam.a and the patched
#                    libdeko3d_bh.a/libdeko3dd_bh.a that wgpu_deko3d links (required; docs/switch.md)
# The crate patches are vendored in third_party/patches and configured by
# packaging/switch/horizon-patches.toml, which the container reads from this repository.
# Other settings:
#   HX_IMAGE         toolchain image (default horizon-switch-toolchain:local, built from the
#                    pinned bevy-horizon Containerfile; docs/switch.md)
#   HX_JOBS          cargo's parallel jobs (default 2: each rustc on the client takes GBs of RAM)
#   HX_FEATURES      horizon-game's features besides the renderer's
#                    (default audio,controllers,horizon-extras)
#   HX_TARGET_DIR    a cargo target directory to mount instead of this checkout's target/
#   HORIZON_SWITCH_VERSION  release version (uppercase M with switch-mods)
#   HX_NACP_VERSION  optional assertion of the same version
#   HORIZON_MSA_CLIENT_ID  passed through: the Azure app's public client ID, built in for Microsoft
#                    sign-in (msa.rs option_env!; env.txt still overrides it). Release builds set it
#                    from the repository variable of the same name (docs/microsoft-account.md)
#   BEVY_HORIZON_DEKO3D_DEBUG  deko3d: set (to anything) to link deko3d's validating debug library,
#                    which reports misuse and GPU faults to sdmc:/switch/deko3d.log
#   HORIZON_GAME_BUILD_ID  the build's identity (default: this checkout's commit, read here: a git
#                    worktree's .git points outside the mount, where the container's git can't go)
#
# std is built from source (-Z build-std) as its own workspace, locked by the Cargo.lock in the
# toolchain's rust-src, which pins crates.io's libc (3DS types). The config files' [patch] reaches
# that workspace, but cargo keeps the version the lock pins, so std's lock first moves onto the
# patched libc; the lock is the container's copy, gone with it (--rm). The grep stops the build if
# std would still use crates.io's: every `stat` would be misread on the console.
set -eu

renderer=${1:-vulkan}
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/version.sh"
root=$(CDPATH= cd -- "$here/../.." && pwd)
out=${2:-$root/target/aarch64-nintendo-horizon/release/horizon-$renderer.nro}
mkdir -p "$(dirname -- "$out")"
out_dir=$(CDPATH= cd -- "$(dirname -- "$out")" && pwd)
out_name=$(basename -- "$out")

BEVY_HORIZON_REV=989c23af6580bb5d73e9dddcfec955e5ce2e97eb
bevy_horizon=${HX_BEVY_HORIZON:-${XDG_CACHE_HOME:-$HOME/.cache}/horizon-switch/bevy-horizon}
if [ -n "${HX_BEVY_HORIZON:-}" ]; then
    if [ "$(git -C "$bevy_horizon" rev-parse HEAD 2>/dev/null)" != "$BEVY_HORIZON_REV" ]; then
        echo "error: $bevy_horizon is not at bevy-horizon $BEVY_HORIZON_REV" >&2
        exit 1
    fi
else
    if [ ! -e "$bevy_horizon/.git" ]; then
        git clone --quiet https://github.com/JohnUzoka/bevy-horizon "$bevy_horizon"
    fi
    if [ "$(git -C "$bevy_horizon" rev-parse HEAD)" != "$BEVY_HORIZON_REV" ]; then
        git -C "$bevy_horizon" fetch --quiet origin "$BEVY_HORIZON_REV"
        git -C "$bevy_horizon" -c advice.detachedHead=false checkout --quiet "$BEVY_HORIZON_REV"
    fi
fi
features=${HX_FEATURES:-audio,controllers,horizon-extras}
version=${HORIZON_SWITCH_VERSION:-}
if [ -n "$version" ] && ! valid_switch_version "$version"; then
    printf 'error: invalid Switch release version: %s\n' "$version" >&2
    exit 2
fi
case ",$(printf %s "$features" | tr '[:space:]' ',')," in
    *,switch-mods,*|*,*/switch-mods,*) required_suffix=M ;;
    *) required_suffix= ;;
esac
case "$required_suffix:$version" in
    M:*M) ;;
    M:*|:*M)
        printf 'error: version %s does not match the Switch build variant\n' "$version" >&2
        exit 2
        ;;
esac
HX_NACP_VERSION=${HX_NACP_VERSION:-${version:-dev}}
if [ -n "$version" ] && [ "$HX_NACP_VERSION" != "$version" ]; then
    printf 'error: HX_NACP_VERSION must match HORIZON_SWITCH_VERSION\n' >&2
    exit 2
fi
export HX_NACP_VERSION

case $renderer in
vulkan)
    lib=${HX_NVK_LIB:?set HX_NVK_LIB to the folder holding the file libvulkan_bh.a from NVK}
    need=libvulkan_bh.a
    mount="$lib:/src/gpu-lib:ro"
    env_lib=HORIZON_NX_NVK_LIB=/src/gpu-lib
    features="$features,horizon-nx/vulkan"
    ;;
deko3d)
    lib=${HX_DEKO3D_LIB:?set HX_DEKO3D_LIB to the folder holding the file libuam.a from bevy-horizon}
    need=libuam.a
    mount="$lib:/src/gpu-lib:ro"
    env_lib=BEVY_HORIZON_UAM_LIB=/src/gpu-lib
    features="$features,deko3d"
    ;;
*)
    printf 'Usage: %s [vulkan|deko3d] [output.nro]\n' "$0" >&2
    exit 2
    ;;
esac
if [ ! -f "$lib/$need" ]; then
    printf 'error: %s has no %s (set HX_%s_LIB)\n' "$lib" "$need" \
        "$(if [ "$renderer" = vulkan ]; then echo NVK; else echo DEKO3D; fi)" >&2
    exit 1
fi

set -- -v "$root:/src/horizon"
if [ -n "${HX_ENTRY_DIR:-}" ]; then
    : "${HX_TARGET_DIR:?}" "${HX_ENTRY_PACKAGE:?}" "${HX_ENTRY_BIN:?}"
    set -- -v "$root:/src/horizon:ro" \
        -v "$HX_ENTRY_DIR/Cargo.toml:/src/entry/Cargo.toml:ro" \
        -v "$HX_ENTRY_DIR/src:/src/entry/src:ro"
    if [ -n "${HX_PORT_DIR:-}" ]; then
        set -- "$@" -v "$HX_PORT_DIR:/src/port:ro"
    fi
fi
if [ -n "${HX_TARGET_DIR:-}" ]; then
    mkdir -p "$HX_TARGET_DIR"
    set -- "$@" -v "$HX_TARGET_DIR:/src/horizon/target"
fi
if [ -z "${HORIZON_GAME_BUILD_ID:-}" ]; then
    HORIZON_GAME_BUILD_ID=$(git -C "$root" rev-parse HEAD)
fi
export HORIZON_GAME_BUILD_ID

# Inject the two pinned release origins at build time, outside the engine.
# Refuse to package a build if the address list is absent or ambiguous.
release_origin() {
    awk -v key="$1:" -F '"' '
        $1 == "pub const " key " &str = " && $2 ~ /^https:[/][/][a-z.]+$/ { print $2; found++ }
        END { if (found != 1) exit 1 }
    ' "$root/crates/horizon-addresses/src/lib.rs" || {
        echo "Expected one $1 in horizon-addresses" >&2
        exit 1
    }
}
switch_api=$(release_origin SWITCH_API)
switch_downloads=$(release_origin SWITCH_DOWNLOADS)

echo "renderer: $renderer; features: $features; profile: release; revision: $HORIZON_GAME_BUILD_ID; output: $out_dir/$out_name"
docker run --rm --ulimit core=0 \
    -e HX_ENTRY_PACKAGE -e HX_ENTRY_BIN -e HX_CHECK_STAGED \
    "$@" \
    -v "$bevy_horizon:/src/bevy-horizon:ro" \
    -v "$mount" \
    -v bh-cargo-registry:/usr/local/cargo/registry \
    -v "$out_dir:/out" \
    -w /src/horizon \
    -e "$env_lib" \
    -e CARGO_HTTP_MULTIPLEXING=false \
    -e FEATURES="$features" \
    -e JOBS="${HX_JOBS:-2}" \
    -e OUT_NAME="$out_name" \
    -e "HORIZON_SWITCH_API=$switch_api" -e "HORIZON_SWITCH_DOWNLOADS=$switch_downloads" \
    -e HORIZON_SWITCH_VERSION \
    -e HX_NACP_VERSION \
    -e HORIZON_MSA_CLIENT_ID \
    -e BEVY_HORIZON_DEKO3D_DEBUG \
    -e HX_DEKO3D_DIAGNOSTICS="${HX_DEKO3D_DIAGNOSTICS:-0}" \
    -e HORIZON_GAME_BUILD_ID \
    "${HX_IMAGE:-horizon-switch-toolchain:local}" \
    sh -euc '
        case ${HORIZON_SWITCH_VERSION:-}:$HX_DEKO3D_DIAGNOSTICS in
            *M:1) export BEVY_HORIZON_DEKO3D_DEBUG=1 ;;
            *M:*) unset BEVY_HORIZON_DEKO3D_DEBUG ;;
        esac
        cfg="--config /src/bevy-horizon/.cargo/config.toml --config /src/horizon/packaging/switch/horizon-patches.toml"
        std_lib="$(rustc --print sysroot)/lib/rustlib/src/rust/library"
        cargo update $cfg -p libc --manifest-path "$std_lib/Cargo.toml"
        if grep -A2 "^name = \"libc\"" "$std_lib/Cargo.lock" | grep -q "^source = "; then
            echo "error: std would build against crates.io libc, not patches/libc" >&2
            exit 1
        fi
        set -- --target /src/bevy-horizon/aarch64-nintendo-horizon.json -Z json-target-spec \
            $cfg --config "patch.crates-io.if-addrs.path=\"/src/horizon/packaging/switch/stubs/if-addrs\"" \
            --no-default-features --features "$FEATURES"
        bin=horizon-client
        if [ -n "${HX_ENTRY_PACKAGE:-}" ]; then
            bin=$HX_ENTRY_BIN
            set -- "$@" --manifest-path /src/entry/Cargo.toml -p "$HX_ENTRY_PACKAGE"
            cp packaging/switch/Cargo.switch.lock /src/entry/Cargo.lock
            cargo tree "$@" -e normal,build --prefix none --format "{p}|{f}" > /out/target-graph.txt
            if grep -E "^wasmi([_-]| )|[|,]switch-mods(,|$)" /out/target-graph.txt; then
                echo "error: unexpected Wasm runtime or feature in native build" >&2
                exit 1
            fi
            # Cargo may create the lock with mode 0600 as the container user.
            cat /src/entry/Cargo.lock > /out/Cargo.lock
            sh packaging/switch/check-native-lock.sh packaging/switch/Cargo.switch.lock /out/Cargo.lock
            cargo --version > /out/toolchain.txt
            rustc -Vv >> /out/toolchain.txt
        else
            set -- "$@" -p horizon-game
        fi
        cargo build --locked --release -j "$JOBS" --target-dir /src/horizon/target \
            -Z build-std=core,alloc,std,panic_abort "$@" --bin "$bin"
        elf=target/aarch64-nintendo-horizon/release/$bin
        test -s "$elf"
        if [ "${HX_CHECK_STAGED:-0}" = 1 ]; then
            sha256sum "$elf"
        else
            sh packaging/switch/pack.sh "$elf" "/out/$OUT_NAME"
        fi'
if [ "${HX_CHECK_STAGED:-0}" != 1 ]; then
    ls -l "$out"
fi
