#!/usr/bin/env bash
# Build Strata for this machine and pack it: dist/NAME.tar.gz with the
# program, the web app and the license.
#
#   scripts/package.sh strata-v1.2.3-linux-amd64
set -euo pipefail
name="${1:?usage: package.sh NAME}"
cd "$(dirname "$0")/.."
(cd web && npm ci && npm run build)
cargo build --release --locked -p strata-server
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
mkdir -p "$out/$name" dist
cp "${CARGO_TARGET_DIR:-target}/release/strata" LICENSE README.md deploy/strata.env.example "$out/$name/"
cp -R web/build "$out/$name/web"
# (macOS: no ._ files with extended attributes.)
COPYFILE_DISABLE=1 tar -czf "dist/$name.tar.gz" -C "$out" "$name"
# What was packed runs.
mkdir "$out/check"
tar -xzf "dist/$name.tar.gz" -C "$out/check"
test -f "$out/check/$name/web/index.html"
hash=$("$out/check/$name/strata" hash LICENSE)
[[ "$hash" =~ ^[0-9a-f]{64}$ ]]
ls -lh "dist/$name.tar.gz"
