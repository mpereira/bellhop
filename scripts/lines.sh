#!/bin/sh
# Counts the server, the sync loop and the envelope: every line that is not
# blank, comments included, and without tests. Pairing, recovery and key
# replacement are left out. Above 3,500 lines, stop and think: see AGENTS.md.
set -eu
cd "$(dirname "$0")/.."

count() {
    for file in "$@"; do
        [ -f "$file" ] && awk '/^#\[cfg\(test\)\]/ { exit } NF' "$file"
    done | wc -l
}

envelope=$(count crates/bellhop-protocol/src/accept.rs crates/bellhop-protocol/src/envelope.rs \
    crates/bellhop-protocol/src/history.rs crates/bellhop-protocol/src/ids.rs \
    crates/bellhop-protocol/src/keys.rs crates/bellhop-protocol/src/lib.rs \
    crates/bellhop-protocol/src/wire.rs)
sync=$(count crates/bellhop-sync/src/collection.rs crates/bellhop-sync/src/engine.rs \
    crates/bellhop-sync/src/http.rs crates/bellhop-sync/src/lib.rs crates/bellhop-sync/src/state.rs \
    crates/bellhop-sync/src/transport.rs crates/bellhop-sync/src/vault.rs)
server=$(count crates/bellhop-server/src/*.rs crates/bellhop-server/migrations/*.sql)
printf 'envelope %5d\nsync     %5d\nserver   %5d\ntotal    %5d of 3500\n' \
    "$envelope" "$sync" "$server" $((envelope + sync + server))
[ $((envelope + sync + server)) -le 3500 ]
