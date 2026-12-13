#!/bin/sh
set -eu
# Install the pinned, unmodified SDK away from the checkout.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp "$(dirname "$0")"/*.mjs "$tmp/"
npm install --prefix "$tmp" --silent --ignore-scripts --no-audit --no-fund --no-save @upstash/redis@1.41.1
case "${1:-test}" in
  inventory|probe) node "$tmp/sdk-inventory.mjs" "$@" ;;
  test)
    node "$tmp/sdk-inventory.mjs" check "$(dirname "$0")/../src/commands.txt"
    set -- "$tmp/sdk.test.mjs"
    if [ "${SRH_SEARCH:-false}" = true ]; then set -- "$@" "$tmp/search.test.mjs"; fi
    if [ "${SRH_ARRAYS:-false}" = true ]; then set -- "$@" "$tmp/arrays.test.mjs"; fi
    if [ "${SRH_VECTOR:-false}" = true ]; then set -- "$@" "$tmp/vector.test.mjs"; fi
    if [ "${SRH_ALLOW_ADMIN:-false}" = true ]; then set -- "$@" "$tmp/functions.test.mjs"; fi
    node --test --test-timeout=15000 "$@"
    ;;
  *) echo "usage: $0 [test|inventory|probe [valkey-cli options]]" >&2; exit 2 ;;
esac
