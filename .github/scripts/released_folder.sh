#!/bin/sh
# Builds the folder example of the last release into target/debug/examples/folder.
# The released server speaks its protocol, and maybe not the one of this commit.
set -eu
cd "$(dirname "$0")/../.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/bellhop-server/Cargo.toml)
source=$(mktemp -d)
git clone --quiet --depth 1 --branch "v$version" https://github.com/mpereira/bellhop "$source"
cargo build --locked --manifest-path "$source/Cargo.toml" --target-dir target -p bellhop-sync --example folder
