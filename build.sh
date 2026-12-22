#!/usr/bin/env bash
# Builds the image. With --fresh, Chromium and the base images are renewed as well.
set -euo pipefail
cd "$(dirname "$0")"
options=()
if [ "${1:-}" = --fresh ]; then options=(--pull --no-cache); fi
log=$(mktemp)
trap 'rm -f "$log"' EXIT
if docker build --progress=plain "${options[@]}" -t crumbscan . >"$log" 2>&1; then
    echo "Built."
else
    grep -vE ' (Compiling|Downloaded|Downloading) ' "$log" | tail -60
    exit 1
fi
