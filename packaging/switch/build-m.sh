#!/bin/sh
# Usage: sh packaging/switch/build-m.sh [--diagnostics] [output.nro]
set -eu

unset HX_DEKO3D_DIAGNOSTICS BEVY_HORIZON_DEKO3D_DEBUG
suffix=
if [ "${1:-}" = --diagnostics ]; then
    shift
    HX_DEKO3D_DIAGNOSTICS=1
    export HX_DEKO3D_DIAGNOSTICS
    suffix=-diagnostics
fi
if [ "$#" -gt 1 ]; then
    printf 'Usage: %s [--diagnostics] [output.nro]\n' "$0" >&2
    exit 2
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
HORIZON_SWITCH_VERSION=0.3.6M
HX_NACP_VERSION=$HORIZON_SWITCH_VERSION
HX_FEATURES=audio,controllers,horizon-extras,switch-mods,nx-allocator-cache
export HORIZON_SWITCH_VERSION HX_NACP_VERSION HX_FEATURES

exec sh "$here/build.sh" deko3d "${1:-$here/../../target/aarch64-nintendo-horizon/release/horizon-$HORIZON_SWITCH_VERSION$suffix.nro}"
