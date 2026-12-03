#!/bin/sh
# Run with devkitPro's nacptool and elf2nro on PATH. Does not compile the game.
# Usage: sh packaging/switch/pack.sh <horizon-client ELF> <output.nro>
set -eu

if [ "$#" -ne 2 ]; then
    printf 'Usage: %s <horizon-client ELF> <output.nro>\n' "$0" >&2
    exit 2
fi

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
version=${HORIZON_SWITCH_VERSION:-}
case "$version" in
    *[!0-9.M]*) printf 'error: invalid Switch release version\n' >&2; exit 2 ;;
esac
if [ "${#version}" -gt 15 ]; then
    printf 'error: Switch release version does not fit in the NACP\n' >&2
    exit 2
fi
if [ -n "$version" ]; then
    if [ "$version" != "${HX_NACP_VERSION:-$version}" ] ||
        ! printf '%s\n' "$version" | LC_ALL=C grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)M?$'; then
        printf 'error: invalid or mismatched Switch release version\n' >&2
        exit 2
    fi
    revision=${HORIZON_GAME_BUILD_ID:-}
    if [ "${#revision}" -ne 40 ] || ! printf '%s\n' "$revision" | LC_ALL=C grep -Eq '^[0-9a-f]{40}$'; then
        printf 'error: versioned NROs require HORIZON_GAME_BUILD_ID with the source commit\n' >&2
        exit 2
    fi
    case "$version" in
        *M) repository=EvGeniusM/horizon-nx ;;
        *) repository=JohnUzoka/horizon-nx ;;
    esac
fi
nacp=$(mktemp)
trap 'rm -f "$nacp"' EXIT
nacptool --create Horizon horizon-rust "${version:-${HX_NACP_VERSION:-dev}}" "$nacp"
elf2nro "$1" "$2" --nacp="$nacp" --icon="${HX_NRO_ICON:-$here/icon.jpg}"
if [ -n "$version" ]; then
    printf '{"schema":2,"target":"switch","repository":"%s","version":"%s","tag":"v%s","revision":"%s"}\n' \
        "$repository" "$version" "$version" "$revision" > "$2.release.json"
fi
