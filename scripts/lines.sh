#!/bin/sh
# Counts the lines of Bellhop, and checks that the readme says the same.
#
#   scripts/lines.sh            prints the numbers and checks the limits
#   scripts/lines.sh --write    also puts the numbers into the readme
#   scripts/lines.sh --check    also fails when the readme has other numbers
#
# A line counts when it is not blank. Comments count. Everything that ships
# counts: the three crates and the migrations of the server. Unit tests, the
# test vectors and the server in memory do not ship.
set -eu
cd "$(dirname "$0")/.."

everything_limit=5500
core_limit=4000
# The core is the server, the sync loop and the envelope: everything without
# pairing, the recovery words and the change of keys, which are in these files.
# They may hold this many lines, and each line above that counts as core. So
# moving code into them does not make the core smaller. Lower the number when
# they shrink.
keys_allowance=1180
keys_files="
crates/bellhop-protocol/src/bundle.rs
crates/bellhop-protocol/src/devices.rs
crates/bellhop-protocol/src/pairing.rs
crates/bellhop-protocol/src/recovery.rs
crates/bellhop-server/src/devices.rs
crates/bellhop-sync/src/account.rs
crates/bellhop-sync/src/pairing.rs
"

count() {
    for file in "$@"; do
        case "$file" in
        crates/bellhop-protocol/src/vectors.rs | crates/bellhop-sync/src/testing.rs) continue ;;
        esac
        # A module of unit tests goes from its attribute to the first brace in
        # the first column.
        awk '
            /^#\[cfg\(test\)\]$/ { held = 1; next }
            held { held = 0; if (/^mod [a-z_]+ \{$/) { tests = 1; next } if (/^mod [a-z_]+;$/) next; print "#[cfg(test)]" }
            tests { if (/^\}/) tests = 0; next }
            NF' "$file"
    done | wc -l | tr -d ' '
}

# 5102 becomes 5,102.
group() { echo "$1" | sed 's/\([0-9]\)\([0-9]\{3\}\)$/\1,\2/'; }

crate_files() { find "crates/$1/src" "crates/$1/migrations" -type f \( -name '*.rs' -o -name '*.sql' \) 2>/dev/null | sort; }

# The paths have no spaces.
# shellcheck disable=SC2046,SC2086
{
    client=$(count $(crate_files bellhop-sync))
    server=$(count $(crate_files bellhop-server))
    protocol=$(count $(crate_files bellhop-protocol))
    sql=$(count $(crate_files bellhop-server | grep '\.sql$'))
    keys=$(count $keys_files)
}
everything=$((client + server + protocol))
allowed=$((keys < keys_allowance ? keys : keys_allowance))
core=$((everything - allowed))

table="| Part | What it does | Lines |
| --- | --- | ---: |
| [\`bellhop-sync\`](crates/bellhop-sync) | The library in your app: the sync loop, conflicts, pairing, recovery | $(group "$client") |
| [\`bellhop-server\`](crates/bellhop-server) | The server | $(group "$server") |
| [\`bellhop-protocol\`](crates/bellhop-protocol) | What both must agree on: the encryption, the messages, the rules for a write | $(group "$protocol") |
| **Everything** | | **$(group "$everything")** |

$sql of these lines are SQL, and the rest is Rust."

printf 'client      %5d\nserver      %5d\nprotocol    %5d\neverything  %5d of %d\ncore        %5d of %d\n' \
    "$client" "$server" "$protocol" "$everything" "$everything_limit" "$core" "$core_limit"

# The table stands between two marks. Every other "1,234 lines" in the readme
# is the number for everything.
rewritten() {
    TABLE=$table TOTAL="$(group "$everything") lines" awk '
        /^<!-- lines:end -->$/ { inside = 0 }
        !inside { gsub(/[0-9]+,[0-9][0-9][0-9] lines/, ENVIRON["TOTAL"]); print }
        /^<!-- lines:start -->$/ { inside = 1; print ENVIRON["TABLE"] }' README.md
}
case "${1:-}" in
--write) new=$(rewritten) && printf '%s\n' "$new" >README.md ;;
--check)
    if ! grep -q '^<!-- lines:start -->$' README.md || [ "$(rewritten)" != "$(cat README.md)" ]; then
        echo "The readme has other numbers. Run scripts/lines.sh --write." >&2
        exit 1
    fi
    ;;
esac
if [ "$everything" -gt "$everything_limit" ] || [ "$core" -gt "$core_limit" ]; then
    echo "Bellhop is larger than its limit. Stop and think: see AGENTS.md." >&2
    exit 1
fi
