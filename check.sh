#!/usr/bin/env bash
# Checks everything: formatting, lints, unit tests, dependencies and a real scan of the test websites.
set -euo pipefail
cd "$(dirname "$0")"
docker build --quiet --target tools -t crumbscan-tools . >/dev/null
docker run --rm -v "$PWD:/app:ro" \
    -v crumbscan-target:/target -v crumbscan-registry:/usr/local/cargo/registry \
    -e CARGO_TARGET_DIR=/target -e CARGO_TERM_QUIET=true crumbscan-tools bash -euc '
        echo "== Formatting"; cargo fmt --check
        echo "== Lints"; cargo clippy --locked --all-targets -- -D warnings
        echo "== Unit tests"; cargo test --locked
        echo "== Dependencies"; cargo deny check'
./build.sh
echo "== Test websites"
./testsite/test.sh
