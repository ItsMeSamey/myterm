#!/bin/sh
# The product and the direct pane-lifetime QA must compile the same exact
# frontend composition. Never write into the pinned shared source cache.
set -eu
input=${1:?provide pinned frontend main.cpp}
correction=${2:?provide frontend patch}
output=${3:?provide private composed output}
trap 'rm -f "$output.tmp"' EXIT
patch --batch --forward --fuzz=0 -o "$output.tmp" "$input" "$correction"
mv "$output.tmp" "$output"
