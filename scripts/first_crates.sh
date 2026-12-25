#!/usr/bin/env bash
# Uploads the three crates of the very first release, because crates.io trusts a
# workflow only for a crate that exists. Then it makes crates.io trust
# release.yml, and revokes the token. docs/releasing.md says when to run it.
#
#   scripts/first_crates.sh <version>
#
# After a mistake it can run again: it leaves out what is done.
set -euo pipefail
version=$1

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
# A fresh clone, because the release checks that the crates come from the tag.
git clone --quiet https://github.com/mpereira/bellhop "$folder/bellhop"
# The full name, because a branch could be called the same.
git -C "$folder/bellhop" checkout --quiet "refs/tags/v$version"
# Outside of the clone, so that no Cargo config in there gets the token.
cd "$folder"

read -rsp "Paste the token from crates.io and press Return. Nothing shows up: " token
echo
export CARGO_REGISTRY_TOKEN=$token

api() {
  # The token stays out of the list of processes.
  curl --silent --show-error --fail-with-body --user-agent "github.com/mpereira/bellhop" \
    --header @<(echo "Authorization: $token") "https://crates.io/api/v1/$1" "${@:2}"
}

for crate in bellhop-protocol bellhop-sync bellhop-files; do
  if curl --silent --fail "https://index.crates.io/be/ll/$crate" | grep -qF "\"vers\":\"$version\""; then
    echo "$crate $version is on crates.io already."
  else
    # The run on GitHub has compiled it.
    cargo publish --manifest-path bellhop/Cargo.toml -p "$crate" --locked --no-verify
  fi
  trusted=$(api "trusted_publishing/github_configs?crate=$crate")
  if ! jq --exit-status 'any(.github_configs[]; .repository_owner == "mpereira" and .repository_name == "bellhop"
      and .workflow_filename == "release.yml" and .environment == "release")' <<< "$trusted" > /dev/null; then
    api trusted_publishing/github_configs --header "Content-Type: application/json" --output /dev/null --data '{"github_config": {
      "crate": "'"$crate"'", "repository_owner": "mpereira", "repository_name": "bellhop",
      "workflow_filename": "release.yml", "environment": "release"}}'
  fi
  echo "crates.io trusts release.yml for $crate."
done

api tokens/current --request DELETE
echo "Done. The token is revoked. Now approve the run on GitHub."
