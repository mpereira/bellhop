#!/bin/sh
# Checks what only the pull request for a release does: the count of lines, and
# a changelog with every change. CI asks when the version changes, and
# release.yml asks once more. docs/releasing.md says how to do it.
set -eu
cd "$(dirname "$0")/.."

scripts/lines.sh --check
if [ "$(ls changes)" != README.md ]; then
    echo "changes/ still has texts. Put them into CHANGELOG.md, as docs/releasing.md says." >&2
    exit 1
fi
if grep -n '^## Next' CHANGELOG.md; then
    echo "CHANGELOG.md still has this part. Join it with the one of the release." >&2
    exit 1
fi
