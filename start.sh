#!/usr/bin/env bash
# Starts the service. The first time, this creates the access token for the API.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p results secrets
# crumbscan runs as the owner of the results folder, so that it may write there. Never as root.
read -r _ _ CRUMBSCAN_UID CRUMBSCAN_GID _ < <(ls -nd results)
if [ "$CRUMBSCAN_UID" = 0 ]; then
    echo "results/ belongs to root. Give it to a normal user, for example: sudo chown -R 1000:1000 results secrets" >&2
    exit 1
fi
export CRUMBSCAN_UID CRUMBSCAN_GID
if [ ! -s secrets/token ]; then
    (umask 077 && od -An -tx1 -N32 /dev/urandom | tr -d ' \n' >secrets/token)
    echo "New access token: secrets/token"
fi
docker image inspect crumbscan >/dev/null 2>&1 || ./build.sh
docker compose up --detach --no-build --wait
echo "The API runs at http://127.0.0.1:${CRUMBSCAN_PORT:-8090}, see API.md"
