#!/bin/sh
# Makes the download of the server for this kind of computer, and the image
# with the same program in it. release.yml runs it on x86-64 and on ARM.
#
#   scripts/package.sh
#
# out/ gets the download and its SHA-256. It needs Docker.
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/bellhop-server/Cargo.toml)
image=ghcr.io/mpereira/bellhop-server:$version
docker build --tag "$image" .

# The words of `uname -m`, so that a command can pick the right one.
name=bellhop-server-$version-linux-$(docker run --rm --entrypoint uname "$image" -m)
rm -rf "out/$name"
mkdir -p "out/$name"
container=$(docker create "$image")
docker cp "$container:/usr/local/bin/bellhop-server" "out/$name/"
docker rm "$container" >/dev/null
cp crates/bellhop-server/LICENSE crates/bellhop-server/bellhop.example.toml "out/$name/"
cd out
tar --create --gzip --owner 0 --group 0 --file "$name.tar.gz" "$name"
rm -r "$name"
sha256sum "$name.tar.gz" >"$name.tar.gz.sha256"
cat "$name.tar.gz.sha256"
