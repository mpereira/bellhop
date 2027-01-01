#!/bin/sh
# Counts the lines of Bellhop, for the readme and the website.
#
#   scripts/lines.sh                   prints the numbers
#   scripts/lines.sh --write           also puts them into both, for a release
#   scripts/lines.sh --write <page>    also puts them into one page of the website
#   scripts/lines.sh --check           also fails when one of both has other numbers
#   scripts/lines.sh --test            tests what counts as a line
#
# Between two releases both can have older numbers. So a change to the code edits
# neither, and two such changes do not collide there. scripts/site.py puts the
# numbers of the commit into the page that it publishes.
#
# A line counts when it has code. Blank lines and comments do not count. Everything
# that ships counts: the three crates and the migrations of the server. Unit tests,
# the test vectors and the server in memory do not ship.
set -eu
cd "$(dirname "$0")/.."

count() {
    for file in "$@"; do
        case "$file" in
        crates/bellhop-protocol/src/vectors.rs | crates/bellhop-sync/src/testing.rs) continue ;;
        esac
        # A module of unit tests goes from its attribute to the first brace in
        # the first column. SQL also stands in Rust files, so both kinds of comment
        # go from each file. The crates have no comment like /* this */.
        awk '
            /^#\[cfg\(test\)\]$/ { held = 1; next }
            held { held = 0; if (/^mod [a-z_]+ \{$/) { tests = 1; next } if (/^mod [a-z_]+;$/) next; print "#[cfg(test)]" }
            tests { if (/^\}/) tests = 0; next }
            NF && !/^[ \t]*(\/\/|--)/' "$file"
    done | wc -l | tr -d ' '
}

if [ "${1:-}" = --test ]; then
    counted=$(count - <<'EOF'
//! Seven lines of this have code.

/// Adds one:
///
/// ```
/// assert_eq!(next(1), 2);
/// ```
fn next(number: i64) -> i64 {
    // A comment of its own does not count.
    number + 1 // This line does.
}

const TABLE: &str = "
    -- Neither does a comment in SQL,
    --with or without a space.
    CREATE TABLE numbers (number INTEGER) -- This line does.
";

#[cfg(test)]
mod tests {
    #[test]
    fn adds() {
        assert_eq!(super::next(1), 2);
    }
}

const AFTER_THE_TESTS: i64 = 1;
EOF
    )
    if [ "$counted" != 7 ]; then
        echo "The example has 7 lines of code, and $counted were counted." >&2
        exit 1
    fi
    exit
fi

# 5102 becomes 5,102.
group() { echo "$1" | sed 's/\([0-9]\)\([0-9]\{3\}\)$/\1,\2/'; }

crate_files() { find "crates/$1/src" "crates/$1/migrations" -type f \( -name '*.rs' -o -name '*.sql' \) 2>/dev/null | sort; }

# The paths have no spaces.
# shellcheck disable=SC2046
{
    client=$(count $(crate_files bellhop-sync))
    server=$(count $(crate_files bellhop-server))
    protocol=$(count $(crate_files bellhop-protocol))
    sql=$(count $(crate_files bellhop-server | grep '\.sql$'))
}
core=$((client + server + protocol))

table="| Part | What it is | Lines of code |
| --- | --- | ---: |
| [\`bellhop-sync\`](crates/bellhop-sync) | **Client library.** Handles sync, conflict resolution, device pairing, and large files, and recovers an account | $(group "$client") |
| [\`bellhop-server\`](crates/bellhop-server) | **Sync server.** Stores encrypted records and coordinates devices | $(group "$server") |
| [\`bellhop-protocol\`](crates/bellhop-protocol) | **Shared core.** Used by both client and server. Defines the cryptography, wire protocol, and write rules | $(group "$protocol") |
| **All of it** | | **$(group "$core")** |

$sql lines are SQL; the rest is Rust."

# The same for the website, which draws a square for every ten lines. The
# largest part decides how large a square can be.
squares() { echo $((($1 + 5) / 10)); }
most=$(for part in "$client" "$server" "$protocol"; do squares "$part"; done | sort -n | tail -1)
part() { printf '    <li style="--squares: %d; --most: %d"><p><b>%s lines</b> <strong>%s</strong> %s</p></li>\n' "$(squares "$1")" "$most" "$(group "$1")" "$2" "$3"; }
list=$(
    part "$client" "Client library" "Handles sync, conflict resolution, device pairing, and large files, and recovers an account."
    part "$server" "Sync server" "Stores encrypted records and coordinates devices."
    part "$protocol" "Shared core" "Used by both client and server. Defines the cryptography, wire protocol, and write rules."
)

printf 'client      %5d\nserver      %5d\nprotocol    %5d\nall         %5d\n' "$client" "$server" "$protocol" "$core"

# The parts stand between two marks. Every other "1,234 lines" is the number for
# all of it.
rewritten() {
    case "$1" in README.md) parts=$table ;; *) parts=$list ;; esac
    PARTS=$parts CORE="$(group "$core") lines" awk '
        /^<!-- lines:end -->$/ { inside = 0 }
        !inside {
            gsub(/[0-9]+,[0-9][0-9][0-9] lines/, ENVIRON["CORE"])
            print
        }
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
    shift
    [ $# -gt 0 ] || set -- README.md site/index.html
    for page in "$@"; do marked "$page"; done
    for page in "$@"; do
        new=$(rewritten "$page") && printf '%s\n' "$new" >"$page"
    done
    ;;
--check)
    for page in README.md site/index.html; do
        marked "$page"
        if [ "$(rewritten "$page")" != "$(cat "$page")" ]; then
            echo "$page has other numbers. The pull request for a release runs scripts/lines.sh --write." >&2
            exit 1
        fi
    done
    ;;
esac
