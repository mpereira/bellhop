#!/bin/sh
# Counts the lines of Bellhop, and checks that the readme and the website say
# the same.
#
#   scripts/lines.sh            prints the numbers
#   scripts/lines.sh --write    also puts the numbers into both
#   scripts/lines.sh --check    also fails when one has other numbers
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

# The same for the website, which draws a square for every ten lines. The
# largest part decides how large a square can be.
squares() { echo $((($1 + 5) / 10)); }
most=$(for part in "$client" "$server" "$protocol" "$files"; do squares "$part"; done | sort -n | tail -1)
part() { printf '    <li style="--squares: %d; --most: %d"><p><b>%s lines</b> <strong>%s</strong> %s</p></li>\n' "$(squares "$1")" "$most" "$(group "$1")" "$2" "$3"; }
list=$(
    part "$client" "Library for your app" "It syncs, sorts out conflicts, adds devices and gets a lost account back."
    part "$server" "Server" "It stores the encrypted data and passes it on to the devices."
    part "$protocol" "Shared core" "The library and the server are both built on it. It has the encryption, the messages between them and the rules for saving a change."
    part "$files" "Optional library for files" "You add it when notes can hold images or recordings."
)

printf 'client      %5d\nserver      %5d\nprotocol    %5d\nfiles       %5d\neverything  %5d\n' "$client" "$server" "$protocol" "$files" "$everything"

# The parts stand between two marks. Every other "1,234 lines" is the number for
# everything.
rewritten() {
    case "$1" in README.md) parts=$table ;; *) parts=$list ;; esac
    PARTS=$parts TOTAL="$(group "$everything") lines" awk '
        /^<!-- lines:end -->$/ { inside = 0 }
        !inside { gsub(/[0-9]+,[0-9][0-9][0-9] lines/, ENVIRON["TOTAL"]); print }
        /^<!-- lines:start -->$/ { inside = 1; print ENVIRON["PARTS"] }' "$1"
}
# Without its second mark, --write would drop the rest of the page.
marked() {
    if [ "$(grep -o '^<!-- lines:[a-z]* -->$' "$1" | tr -d '\n')" != "<!-- lines:start --><!-- lines:end -->" ]; then
        echo "$1 needs one line <!-- lines:start -->, and after it one line <!-- lines:end -->." >&2
        exit 1
    fi
}
case "${1:-}" in
--write)
    marked README.md
    marked site/index.html
    for page in README.md site/index.html; do
        new=$(rewritten "$page") && printf '%s\n' "$new" >"$page"
    done
    ;;
--check)
    for page in README.md site/index.html; do
        marked "$page"
        if [ "$(rewritten "$page")" != "$(cat "$page")" ]; then
            echo "$page has other numbers. Run scripts/lines.sh --write." >&2
            exit 1
        fi
    done
    ;;
esac
