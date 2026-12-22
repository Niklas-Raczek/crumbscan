#!/usr/bin/env bash
# Gets the latest version of the banner rules from npm and verifies its checksum.
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -sSf https://registry.npmjs.org/@duckduckgo/autoconsent/latest -o "$tmp/meta.json"
read -r version url integrity < <(python3 -I -c '
import json, sys
meta = json.load(open(sys.argv[1]))
print(meta["version"], meta["dist"]["tarball"], meta["dist"]["integrity"])' "$tmp/meta.json")
curl -sSf "$url" -o "$tmp/package.tgz"
actual="sha512-$(openssl dgst -sha512 -binary "$tmp/package.tgz" | base64 -w0)"
[ "$actual" = "$integrity" ] || { echo "The checksum is wrong, nothing was changed." >&2; exit 1; }
tar -xzf "$tmp/package.tgz" -C "$tmp"
target=vendor/autoconsent
cp "$tmp/package/dist/autoconsent.playwright.js" "$target/autoconsent.js"
cp "$tmp/package/rules/rules.json" "$tmp/package/LICENSE" "$target/"
sed -i "1s/.*/# autoconsent $version/" "$target/README.md"
echo "The banner rules are now at version $version. Next: ./check.sh"
