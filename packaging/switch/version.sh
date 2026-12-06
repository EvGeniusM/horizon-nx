# Validate the version spelling used by the updater and the 16-byte NACP field.
valid_switch_version() {
    case "$1" in
        *[!0-9.M]*) return 1 ;;
    esac
    [ "${#1}" -le 15 ] || return 1
    printf '%s\n' "$1" | LC_ALL=C awk -F '[.]' '
        {
            sub(/M$/, "", $3)
            if (NF != 3) exit 1
            for (i = 1; i <= 3; i++)
                if ($i !~ /^(0|[1-9][0-9]*)$/ || $i + 0 > 4294967295) exit 1
        }'
}
