#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export SRH_ALLOW_ADMIN=true
SRH_TOKEN=$(openssl rand -hex 32)
export SRH_TOKEN
project="srh-canary-$(openssl rand -hex 6)"
compose() {
  docker compose -p "$project" -f compose.yaml -f compose.semantic.yaml -f compose.canary.yaml "$@"
}
trap 'compose down --volumes --remove-orphans --rmi local' EXIT
compose build canary
compose up --build -d gateway
compose run --no-deps --rm -T canary
