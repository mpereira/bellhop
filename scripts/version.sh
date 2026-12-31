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
    say "Take deploy/try from raw/v$version/ and not from raw/main/."
fi

# Later versions of bellhop-sync move large files themselves.
if [ "$version" != 0.2.0 ] && grep -n "bellhop-files" README.md site/index.html; then
    say "The crate bellhop-files ended with 0.2.0."
fi

grep -q "^version=$version\$" docs/releasing.md || say "docs/releasing.md has to install $version."

[ -z "$wrong" ] || exit 1
echo "Everything names $version."
