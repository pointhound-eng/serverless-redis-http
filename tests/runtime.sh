#!/bin/sh
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp "$(dirname "$0")/runtime.mjs" "$tmp/"
npm install --prefix "$tmp" --no-save --no-audit --no-fund --ignore-scripts @upstash/redis@1.41.1
for runtime in "$@"; do
  case "$runtime" in
    node|bun) "$runtime" "$tmp/runtime.mjs" ;;
    deno) deno run --no-prompt --node-modules-dir=manual --allow-env --allow-net=127.0.0.1:18109 "$tmp/runtime.mjs" ;;
    *) exit 2 ;;
  esac
done
