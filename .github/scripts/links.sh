#!/bin/sh
# Follows the links in the documents: .github/scripts/links.sh [option of lychee ...]
#
# Uses the lychee that is installed, or else gets one for Linux on x86-64.
set -eu
cd "$(dirname "$0")/../.."

version=0.24.2
sum=1f4e0ef7f6554a6ed33dd7ac144fb2e1bbed98598e7af973042fc5cd43951c9a

if ! command -v lychee >/dev/null; then
    folder=$(mktemp -d)
    curl --proto '=https' --tlsv1.2 --retry 5 -sSfL -o "$folder/lychee.tar.gz" \
        "https://github.com/lycheeverse/lychee/releases/download/lychee-v$version/lychee-x86_64-unknown-linux-gnu.tar.gz"
    echo "$sum  $folder/lychee.tar.gz" | sha256sum --check --quiet
    tar -xzf "$folder/lychee.tar.gz" -C "$folder" --strip-components=1
    PATH=$folder:$PATH
fi
exec lychee --no-progress --include-fragments "$@" './*.md' './docs/*.md' './changes/*.md'
