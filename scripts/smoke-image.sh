#!/usr/bin/env bash
# Start a Strata image with a throwaway PostgreSQL and run smoke.sh on it.
#
#   scripts/smoke-image.sh ghcr.io/example/strata:latest
set -euo pipefail
image="${1:?usage: smoke-image.sh IMAGE}"
id="strata-smoke-$$"
export STRATA_USER=smoke STRATA_PASSWORD="smoke-$RANDOM$RANDOM$RANDOM"
trap 'docker rm -fv "$id" "$id-db" >/dev/null 2>&1 || true; docker network rm "$id" >/dev/null 2>&1 || true' EXIT
docker network create "$id" >/dev/null
docker run -d --name "$id-db" --network "$id" -e POSTGRES_USER=strata -e POSTGRES_PASSWORD=strata \
  postgres:18-alpine >/dev/null
# (Over TCP: the server that sets the database up listens on a socket only.)
for _ in $(seq 120); do
  docker exec "$id-db" pg_isready -q -h 127.0.0.1 -U strata && break
  sleep 0.5
done
docker run -d --name "$id" --network "$id" -p 127.0.0.1::8080 \
  -e DATABASE_URL="postgres://strata:strata@$id-db:5432/strata" \
  -e STRATA_COOKIE_SECURE=false -e STRATA_SECRET_KEY="$STRATA_PASSWORD" \
  -e STRATA_ADMIN_USER="$STRATA_USER" -e STRATA_ADMIN_PASSWORD="$STRATA_PASSWORD" \
  "$image" >/dev/null
url="http://$(docker port "$id" 8080/tcp | head -1)"
for _ in $(seq 120); do
  curl -fsS "$url/healthz" >/dev/null 2>&1 && break
  sleep 0.5
done
export STRATA_BIN="docker run --rm -v /tmp:/tmp:ro $image strata"
"$(dirname "$0")/smoke.sh" "$url" || { docker logs --tail 50 "$id"; exit 1; }
# The web app is in the image, too.
page=$(curl -fsS "$url/")
grep -qi '<!doctype html' <<<"$page" || { echo "no web app in the image"; exit 1; }
