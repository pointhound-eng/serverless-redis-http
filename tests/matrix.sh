#!/bin/sh
# Run the native release image against a standalone database without module adapters.
set -eu
case "${1:-}" in
  8) image=valkey/valkey:8@sha256:d7fbb828d41b0d6859be1f33d53f65b5f7c3f07a4052e6b83b3b3664d2f147cd ;;
  9.0) image=valkey/valkey:9.0@sha256:576f01afef3e5fa0110d73dfc24b33369a16c74c16d5f31846c71fc345355d9d ;;
  9.1) image=valkey/valkey:9.1@sha256:92ba8a0e8a8830667bf251bf1784f154bbe9ac3087d80d2c65463ac079f4397e ;;
  *) exit 2 ;;
esac
shift
network="srh-matrix-$(openssl rand -hex 8)"
docker network create "$network" >/dev/null
cleanup() {
  docker rm -f "$network-gateway" "$network-db" >/dev/null
  docker network rm "$network" >/dev/null
}
trap cleanup EXIT
docker run -d --name "$network-db" --network "$network" --network-alias valkey "$image" >/dev/null
SRH_TOKEN=$(openssl rand -hex 32)
export SRH_TOKEN SRH_URL=http://127.0.0.1:18109
docker run -d --name "$network-gateway" --network "$network" \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  -e SRH_TOKEN -e SRH_CONNECTION_STRING=redis://valkey:6379 -e SRH_HEADER_TIMEOUT_MS=1000 \
  -p 127.0.0.1:18109:8080 "${SRH_IMAGE:-srh:matrix}" >/dev/null
curl --retry 10 --retry-all-errors --retry-delay 1 -fsS "$SRH_URL/readyz"
node --test tests/transport.test.mjs
tests/runtime.sh "$@"
