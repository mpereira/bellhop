#!/bin/sh
# Counts every line that is not blank, comments included, and without tests.
# The limit is for the server, the sync loop and the envelope. Pairing,
# recovery and the change of keys are counted beside it. Above 3,500 lines,
# stop and think: see AGENTS.md.
set -eu
cd "$(dirname "$0")/.."

count() {
    for file in "$@"; do
        awk '/^#\[cfg\(test\)\]/ { exit } NF' "$file"
    done | wc -l
}

# The files that hold only pairing, recovery and the change of keys.
protocol=crates/bellhop-protocol/src
sync=crates/bellhop-sync/src
beside="$protocol/bundle.rs $protocol/devices.rs $protocol/pairing.rs $protocol/recovery.rs"
beside="$beside $sync/account.rs $sync/devices.rs $sync/pairing.rs"
beside="$beside crates/bellhop-server/src/devices.rs"
not_counted=" $beside $protocol/vectors.rs $sync/testing.rs "

part() {
    files=""
    for file in "$@"; do
        case "$not_counted" in
        *" $file "*) ;;
        *) files="$files $file" ;;
        esac
    done
    # shellcheck disable=SC2086 # The paths have no spaces.
    count $files
}

envelope=$(part "$protocol"/*.rs)
engine=$(part "$sync"/*.rs)
server=$(part crates/bellhop-server/src/*.rs crates/bellhop-server/migrations/*.sql)
# shellcheck disable=SC2086
keys=$(count $beside)
total=$((envelope + engine + server))
printf 'envelope           %5d\nsync loop          %5d\nserver             %5d\ncounted            %5d of 3500\n' \
    "$envelope" "$engine" "$server" "$total"
printf 'pairing and keys   %5d\neverything         %5d\n' "$keys" $((total + keys))
[ "$total" -le 3500 ]
