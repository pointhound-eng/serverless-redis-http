#!/bin/sh
# Exercise TLS and backend authentication against a disposable local Valkey.
set -eu
tmp=$(mktemp -d)
gateway=
db=
cleanup() {
  if [ -n "$gateway" ]; then kill "$gateway" 2>/dev/null || true; fi
  if [ -n "$db" ]; then kill "$db" 2>/dev/null || true; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
export SRH_CA_FILE="$tmp/ca.pem"
SRH_TOKEN=$(openssl rand -hex 32)
export SRH_TOKEN
export PORT=18097
openssl req -new -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=TestCA \
  -keyout "$tmp/ca.key" -out "$SRH_CA_FILE" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj /CN=localhost \
  -keyout "$tmp/key.pem" -out "$tmp/server.csr" 2>/dev/null
echo 'subjectAltName=DNS:localhost' > "$tmp/ext"
openssl x509 -req -in "$tmp/server.csr" -CA "$SRH_CA_FILE" -CAkey "$tmp/ca.key" \
  -CAcreateserial -days 1 -extfile "$tmp/ext" -out "$tmp/cert.pem"
valkey-server --port 0 --tls-port 16397 --dir "$tmp" --save "" --bind 127.0.0.1 \
  --tls-key-file "$tmp/key.pem" --tls-cert-file "$tmp/cert.pem" --tls-ca-cert-file "$SRH_CA_FILE" \
  --tls-auth-clients no --requirepass 'test@password' > "$tmp/db.log" 2>&1 &
db=$!
check() {
  SRH_CONNECTION_STRING="rediss://default:$1@$2:16397" "${SRH_BIN:-target/release/srh}" &
  gateway=$!
  status=$(curl -sS --retry 2 --retry-connrefused --retry-delay 1 -o /dev/null \
    -w '%{http_code}' "http://127.0.0.1:$PORT/readyz")
  kill -0 "$db"
  kill "$gateway"
  wait "$gateway"
  gateway=
  echo "$2 readiness $status (expected $3)"
  test "$status" = "$3"
}
check test%40password localhost 200
check wrong localhost 503
check test%40password 127.0.0.1 503
