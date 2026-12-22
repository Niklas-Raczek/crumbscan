#!/usr/bin/env bash
# Starts the service. The first time, this creates the access token for the API.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p results secrets
if [ ! -s secrets/token ]; then
    (umask 077 && od -An -tx1 -N32 /dev/urandom | tr -d ' \n' >secrets/token)
    echo "New access token: secrets/token"
fi
docker image inspect crumbscan >/dev/null 2>&1 || ./build.sh
docker compose up --detach --no-build --wait
echo "The API runs at http://127.0.0.1:${CRUMBSCAN_PORT:-8090}, see API.md"
