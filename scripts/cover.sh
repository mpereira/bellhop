#!/bin/sh
# Makes the cover picture from scripts/cover.html, with Chrome and ImageMagick:
#
#   CHROME=<program> scripts/cover.sh              the one at the top of the readme,
#                                                  and the one for a shared link
#   CHROME=<program> scripts/cover.sh <file.png>   the one for GitHub's settings,
#                                                  under Social preview
#
# The letters are in the system's own font, so make them all on the same system.
set -eu
cd "$(dirname "$0")/.."
page="file://$PWD/scripts/cover.html"
work=$(mktemp -d "${TMPDIR:-/tmp}/cover.XXXXXX")
trap 'rm -rf "$work"' EXIT

shoot() { # <width> <scale> <page>, always 630 high before it is scaled
  rm -f "$work/shot.png"
  "${CHROME:-google-chrome}" --headless --hide-scrollbars --default-background-color=00000000 \
    --user-data-dir="$work/chrome" --window-size="$1,630" --force-device-scale-factor="$2" \
    --screenshot="$work/shot.png" "$3" >/dev/null 2>&1
}

if [ $# -gt 0 ]; then
  shoot 1260 1.015873 "$page"
  magick "$work/shot.png" -background white -alpha remove -alpha off -strip "$1"
  magick identify "$1"
  exit
fi
shoot 1200 1 "$page"
magick "$work/shot.png" -background white -alpha remove -alpha off -strip -define png:compression-level=9 site/images/share.png
# Twice as large as the readme shows it, for a sharp picture on every screen.
shoot 1200 1.5 "$page#readme"
magick "$work/shot.png" -strip -define webp:method=6 -quality 88 docs/cover.webp
magick identify site/images/share.png docs/cover.webp
