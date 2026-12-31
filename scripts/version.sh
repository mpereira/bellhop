#!/bin/sh
# Checks that everything that names Bellhop's version names the one of the
# server's Cargo.toml. A release changes all of them, see docs/releasing.md.
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/bellhop-server/Cargo.toml)
wrong=
say() { echo "$1" >&2; wrong=yes; }

for crate in bellhop-protocol bellhop-sync; do
    grep -q "^version = \"$version\"\$" "crates/$crate/Cargo.toml" || say "crates/$crate/Cargo.toml has no version $version."
done

# In these, every number with three parts is this version. An address of a
# network has four.
for file in README.md docs/quickstart.md site/index.html deploy/try/docker-compose.yml docs/deploy.md; do
    numbers=$(grep -noE '[0-9]+(\.[0-9]+)+(-[a-z]+\.[0-9]+)?' "$file" | grep -E ':[0-9]+\.[0-9]+\.[0-9]+(-.*)?$' || true)
    [ -n "$numbers" ] || say "$file names no version."
    for number in $numbers; do
        [ "${number#*:}" = "$version" ] || say "$file, line ${number%%:*}, has ${number#*:} and not $version."
    done
done

# There a new value in the config on main cannot stop the released server.
if grep -n "raw/main/deploy/try" README.md docs/quickstart.md site/index.html; then
    say "Take deploy/try from raw/$version/ and not from raw/main/."
fi

grep -q "^version=$version\$" docs/releasing.md || say "docs/releasing.md has to install $version."

# Each other file too, because a text about an older release only confuses somebody who
# meets Bellhop now. The changelog has the history, and `tool@1.2.3` is a tool of CI.
others=$(git grep -nIE '(^|[^0-9.@])0\.[0-9]+\.[0-9]+([^0-9.]|$)|([Bb]ellhop|[Rr]eleases?|[Ss]ince|[Vv]ersions?) 0\.[0-9]+' -- \
    ':!Cargo.*' ':!crates/*/Cargo.toml' ':!CHANGELOG.md' ':!.github/scripts/links.sh' | grep -vF "$version" || true)
[ -z "$others" ] || say "These lines name another version than $version:
$others"

[ -z "$wrong" ] || exit 1
echo "Everything names $version."
