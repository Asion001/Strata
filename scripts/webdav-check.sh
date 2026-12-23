#!/usr/bin/env bash
# WebDAV conformance: the litmus suite against the phone apps' WebDAV of a
# running server. Fails on any failure that isn't one of the known differences.
#
#   scripts/webdav-check.sh http://127.0.0.1:8080 admin password-file
set -euo pipefail
B=$1 NAME=$2
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# Where Strata differs on purpose:
# - a file never replaces a folder nor a folder anything (copy_overwrite,
#   move, move_coll): 409 rather than losing what is there;
# - properties of a client's own making aren't kept (propset, propmanyns,
#   and the propget after it).
KNOWN='copy_overwrite|move|move_coll|propset|propmanyns|propget'

field() { python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }
TOKEN=$(python3 -c 'import json,sys; print(json.dumps({"username": sys.argv[1], "password": open(sys.argv[2]).read()}))' "$NAME" "$3" |
  curl -fsS -H 'content-type: application/json' --data-binary @- "$B/api/auth/login" | field token)
ME=(-fsS -H "Cookie: strata_session=$TOKEN" -H 'x-strata: 1')
# The apps' own password, as the QR code gives it.
CODE=$(curl "${ME[@]}" -X POST "$B/api/app-passwords")
trap 'curl "${ME[@]}" -o /dev/null -X DELETE "$B/api/app-passwords/$(field id <<<"$CODE")" || true
  curl "${ME[@]}" -o /dev/null -X POST "$B/api/auth/logout" || true
  rm -rf "$WORK"' EXIT
APP=$(field link <<<"$CODE")
APP=${APP##*&password:} APP=${APP%%&*}
[ -n "${GITHUB_ACTIONS:-}" ] && echo "::add-mask::$APP"

cd "$WORK" # (litmus writes its logs here)
litmus -k "$B/remote.php/dav/files/$NAME/" "$NAME" "$APP" 2>&1 | tr '\r' '\n' | tee out || true
[ "$(grep -c '^<- summary' out)" = 5 ] || { echo "a suite didn't run to its end" >&2; exit 1; }
if grep -E 'FAIL' out | grep -vE "^ *[0-9]+\. ($KNOWN)\.+ .*FAIL"; then
  echo 'unexpected WebDAV failures (above)' >&2
  exit 1
fi
echo 'WebDAV: only the known differences.'
