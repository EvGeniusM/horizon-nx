#!/bin/sh
# A smaller Cargo root drops unused packages. New path crates belong to the
# entry or the port. No registry or git package may move or be added.
set -eu
awk '
    /^\[\[/ { name = version = source = "" }
    /^name = / { name = $3 }
    /^version = / { version = $3 }
    /^source = / { source = $3 }
    /^(source|checksum) = / {
        key = name SUBSEP version SUBSEP source SUBSEP $0
        if (NR == FNR) pinned[key] = 1
        else if (!(key in pinned)) {
            print "unexpected native lock change:", name, version, $0 > "/dev/stderr"
            exit 1
        }
    }
' "$1" "$2"
