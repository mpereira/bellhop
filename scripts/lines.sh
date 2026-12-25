#!/bin/sh
# Counts the lines of Bellhop, and checks that the readme says the same.
#
#   scripts/lines.sh            prints the numbers
#   scripts/lines.sh --write    also puts the numbers into the readme
#   scripts/lines.sh --check    also fails when the readme has other numbers
#
# A line counts when it is not blank. Comments count. Everything that ships
# counts: the four crates and the migrations of the server. Unit tests, the
# test vectors and the server in memory do not ship.
set -eu
cd "$(dirname "$0")/.."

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
# shellcheck disable=SC2046
{
    client=$(count $(crate_files bellhop-sync))
    server=$(count $(crate_files bellhop-server))
    protocol=$(count $(crate_files bellhop-protocol))
    files=$(count $(crate_files bellhop-files))
    sql=$(count $(crate_files bellhop-server | grep '\.sql$'))
}
everything=$((client + server + protocol + files))

table="| Part | What it is | Lines of code |
| --- | --- | ---: |
| [\`bellhop-sync\`](crates/bellhop-sync) | **Library for your app.** It syncs, sorts out conflicts, adds devices and gets a lost account back | $(group "$client") |
| [\`bellhop-server\`](crates/bellhop-server) | **Server.** It stores the encrypted data and passes it on to the devices | $(group "$server") |
| [\`bellhop-protocol\`](crates/bellhop-protocol) | **Shared core.** The library and the server are both built on it. It has the encryption, the messages between them and the rules for saving a change | $(group "$protocol") |
| [\`bellhop-files\`](crates/bellhop-files) | **Optional library for files.** You add it when notes can hold images or recordings | $(group "$files") |
| **Everything** | | **$(group "$everything")** |

$sql of these lines are SQL, and the rest is Rust."

printf 'client      %5d\nserver      %5d\nprotocol    %5d\nfiles       %5d\neverything  %5d\n' "$client" "$server" "$protocol" "$files" "$everything"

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
