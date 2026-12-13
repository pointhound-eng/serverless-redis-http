#!/bin/sh
# Exercise TLS and backend authentication against a disposable local Valkey.
set -eu
tmp=$(mktemp -d)
gateway=
db=
container=
cleanup() {
  if [ -n "$gateway" ]; then kill "$gateway" 2>/dev/null || true; fi
  if [ -n "$db" ]; then kill "$db" 2>/dev/null || true; fi
  if [ -n "$container" ]; then docker rm -f "$container" >/dev/null; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
mkdir "$tmp/server"
export SRH_CA_FILE="$tmp/server/ca.pem"
SRH_TOKEN=$(openssl rand -hex 32)
export SRH_TOKEN
export PORT=18097
bin=${SRH_BIN:-target/release/srh}
openssl req -new -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=TestCA \
  -keyout "$tmp/ca.key" -out "$SRH_CA_FILE" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj /CN=localhost \
  -keyout "$tmp/server/key.pem" -out "$tmp/server.csr" 2>/dev/null
echo 'subjectAltName=DNS:localhost' > "$tmp/ext"
openssl x509 -req -in "$tmp/server.csr" -CA "$SRH_CA_FILE" -CAkey "$tmp/ca.key" \
  -CAcreateserial -days 1 -extfile "$tmp/ext" -out "$tmp/server/cert.pem"

# Force a classical-only backend for the strict policy rejection test.
set -- --port 0 --tls-port 16397 --dir "$tmp/server" --save "" --tls-protocols TLSv1.2 \
  --tls-key-file "$tmp/server/key.pem" --tls-cert-file "$tmp/server/cert.pem" \
  --tls-ca-cert-file "$SRH_CA_FILE" --tls-auth-clients no --requirepass 'test@password'
if [ "${SRH_TLS_DOCKER:-0}" = 1 ] || ! command -v valkey-server >/dev/null; then
  image=$(awk '$1=="image:" && $2 ~ /^valkey\/valkey-bundle@sha256:/ { print $2; exit }' compose.yaml)
  container=$(docker run -d --user "$(id -u):$(id -g)" --cap-drop ALL \
    --entrypoint valkey-server -v "$tmp/server:$tmp/server:ro" \
    -p 127.0.0.1:16397:16397 "$image" "$@" --bind 0.0.0.0)
else
  valkey-server "$@" --bind 127.0.0.1 > "$tmp/db.log" 2>&1 &
  db=$!
fi

check() {
  SRH_CONNECTION_STRING="rediss://default:$1@$2:16397" SRH_TLS_HYBRID="$3" "$bin" &
  gateway=$!
  curl -fs --retry 5 --retry-connrefused --retry-delay 1 --max-time 4 \
    -o /dev/null "http://127.0.0.1:$PORT/healthz"
  # A container can still be starting when the HTTP listener comes up.
  retries=0
  if [ "$4" = 200 ]; then retries=6; fi
  status=$(curl -sS --retry "$retries" --retry-delay 1 --max-time 4 \
    -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT/readyz")
  kill "$gateway"
  wait "$gateway"
  gateway=
  echo "$2 ($3) readiness $status (expected $4)"
  test "$status" = "$4"
}
check test%40password localhost prefer 200
check wrong localhost prefer 503
check test%40password 127.0.0.1 prefer 503
check test%40password localhost require 503
# Public roots must reject the private CA even with a matching hostname.
unset SRH_CA_FILE
check test%40password localhost prefer 503
export SRH_CA_FILE="$tmp/server/ca.pem"
check test%40password localhost prefer 200

reject_config() {
  (
    unset SRH_CA_FILE
    SRH_CONNECTION_STRING="$1://localhost:16397" SRH_TLS_HYBRID="$2" exec "$bin"
  ) > "$tmp/startup.log" 2>&1 &
  gateway=$!
  sleep 1
  if kill -0 "$gateway" 2>/dev/null || wait "$gateway"; then
    echo "gateway accepted invalid TLS configuration" >&2
    exit 1
  fi
  gateway=
  grep -q 'SRH_TLS_HYBRID' "$tmp/startup.log"
}
reject_config redis require
reject_config rediss required
