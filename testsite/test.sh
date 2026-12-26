#!/usr/bin/env bash
# Scans the test websites through the API and compares the results with what is hidden there.
set -euo pipefail
cd "$(dirname "$0")"
export CRUMBSCAN_DIR=..
rm -rf .results
mkdir -p .certs .results/data
echo "only-for-this-test-0123456789-abcdefgh" >.results/token
# Like start.sh: the service runs as the owner of the results.
CRUMBSCAN_UID=${CRUMBSCAN_UID:-$(id -u)}
CRUMBSCAN_GID=${CRUMBSCAN_GID:-$(id -g)}
export CRUMBSCAN_UID CRUMBSCAN_GID
[ -f .certs/test.crt ] || openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj /CN=test \
    -keyout .certs/test.key -out .certs/test.crt 2>/dev/null
trap 'docker compose logs crumbscan --no-log-prefix >.results/service.log 2>&1; docker compose down >/dev/null 2>&1' EXIT
docker compose up -d --force-recreate >/dev/null 2>&1
CRUMBSCAN_URL="http://$(docker compose port crumbscan 8080)"
export CRUMBSCAN_URL
echo "Scanning the test websites, this takes a few minutes ..."
python3 run.py
docker compose logs web --no-log-prefix >.results/access.log 2>&1
python3 check.py
