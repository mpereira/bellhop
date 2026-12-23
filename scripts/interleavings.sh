#!/bin/sh
# Runs the interleaving test with many seeds: scripts/interleavings.sh <seeds> [first seed]
set -eu
cd "$(dirname "$0")/.."
BELLHOP_SEEDS="${1:?how many seeds}" BELLHOP_FIRST_SEED="${2:-0}" \
    exec cargo test --release -p bellhop-sync --test interleavings
