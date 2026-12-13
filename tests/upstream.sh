#!/bin/sh
# The SDK package suite creates and drops indexes, keys and function libraries.
# Never target a remote deployment or a database shared with another workload.
set -eu
: "${SRH_TOKEN:?set the token of the disposable local gateway}"
: "${SRH_DISPOSABLE:?set SRH_DISPOSABLE=yes for a disposable database}"
test "$SRH_DISPOSABLE" = yes
port=${PORT:-8080}
case "$port" in ''|*[!0-9]*) echo "invalid local port" >&2; exit 1;; esac
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
commit=25524427a3f0c1411d4258e19fa4b73cd42e1bba
curl -fsSL --retry 3 "https://codeload.github.com/upstash/redis-js/tar.gz/$commit" -o "$tmp/sdk.tgz"
echo "789584033a54d7f185d4e3f6b4633618b6871f8ad50c001d348570fa3c7a72aa  $tmp/sdk.tgz" | shasum -a 256 -c -
mkdir "$tmp/source"
tar -xzf "$tmp/sdk.tgz" --strip-components=1 -C "$tmp/source"
npm install --prefix "$tmp" --no-save --ignore-scripts --no-audit --no-fund uncrypto@0.1.3
export UPSTASH_REDIS_REST_URL="http://127.0.0.1:$port"
export UPSTASH_REDIS_REST_TOKEN="$SRH_TOKEN"
bun test --cwd "$tmp/source/packages/redis" ./pkg --timeout 20000
