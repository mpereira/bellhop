#!/bin/sh
# Runs the end-to-end tests: the real server, Postgres in Docker, and each device
# as a process of its own. It needs Docker, and nothing has to run already.
#
#   scripts/e2e.sh                     every scenario
#   scripts/e2e.sh crashes             those whose name starts like this
#   scripts/e2e.sh crashes::a_device   more of the name
#
# target/e2e gets the report, and for each scenario its story, logs and files.
# docs/testing.md says what these tests are for.
set -eu
cd "$(dirname "$0")/.."

cargo build --locked -p bellhop-server -p bellhop-e2e
# The program of the commands in the readme.
cargo build --locked -p bellhop-sync --example folder
exec cargo run --quiet --locked -p bellhop-e2e -- "$@"
