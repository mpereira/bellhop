#!/bin/sh
# Checks that everything that names Bellhop's version names the one of the
# server's Cargo.toml. A release changes all of them, see docs/releasing.md.
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/bellhop-server/Cargo.toml)
wrong=
say() { echo "$1" >&2; wrong=yes; }

for crate in bellhop-protocol bellhop-sync bellhop-files; do
    grep -q "^version = \"$version\"\$" "crates/$crate/Cargo.toml" || say "crates/$crate/Cargo.toml has no version $version."
done

# In these, every number with three parts is this version. An address of a
# network has four.
for file in README.md site/index.html deploy/try/docker-compose.yml; do
    numbers=$(grep -noE '[0-9]+(\.[0-9]+)+(-[a-z]+\.[0-9]+)?' "$file" | grep -E ':[0-9]+\.[0-9]+\.[0-9]+(-.*)?$' || true)
    [ -n "$numbers" ] || say "$file names no version."
    for number in $numbers; do
        [ "${number#*:}" = "$version" ] || say "$file, line ${number%%:*}, has ${number#*:} and not $version."
    done
done

# The first release had no deploy/try yet, so its readers get the folder from
# main. A later one has it, and there a new value in the config cannot stop the
# released server.
if [ "$version" != 0.1.0 ] && grep -n "raw/main/deploy/try" README.md site/index.html; then
    say "Take deploy/try from raw/v$version/ and not from raw/main/."
fi

# These also show an update to a later version, so only the parts that install
# have to name this one: the first version= below each such heading.
installs() {
    found=$(awk -v heading="$2" 'index($0, "#") == 1 {here = index($0, heading) == 1} here && sub(/^version=/, "") {print; here = 0}' "$1")
    [ "$found" = "$3" ] || say "$1 has to install $version below each \"$2\", and has: $(echo $found)"
}
installs docs/deploy.md "### 1. " "$version
$version"
installs docs/releasing.md "### Install the server" "$version"

[ -z "$wrong" ] || exit 1
echo "Everything names $version."
