# TLS and hybrid key exchange

Set `SRH_CONNECTION_STRING` to a `rediss://` URL in production. Each new Valkey connection verifies the server's certificate chain and DNS name or IP address before sending AUTH or application data. The gateway trusts the bundled public roots unless `SRH_CA_FILE` points to a replacement PEM bundle. Include every active chain during CA rotation and deploy fresh instances to load changes.

| `SRH_TLS_HYBRID` | Backend negotiation |
| --- | --- |
| Unset | On `rediss://`, prefer hybrid key exchange. Plain `redis://` remains available for local services without IAM or a CA file. |
| `prefer` | Require TLS. Offer X25519MLKEM768 first and allow classical TLS 1.3 or TLS 1.2 when selected by the server. |
| `require` | Offer only TLS 1.3 with X25519MLKEM768. A classical-only endpoint fails the handshake and `/readyz` returns 503. |

An explicit mode with a plaintext URL or an unknown mode prevents startup. A failed TLS connection never triggers a plaintext retry. Use `require` for a mandatory hybrid policy. Preference alone allows classical key exchange.

## What the policy covers

The [rustls AWS-LC group](https://docs.rs/rustls/0.23.49/rustls/crypto/aws_lc_rs/kx_group/static.X25519MLKEM768.html) combines X25519 with [ML-KEM-768](https://csrc.nist.gov/pubs/fips/203/final). The hybrid exchange helps protect recorded backend traffic against future decryption. Server authentication still depends on the certificate chain and its signature algorithms. This setting makes no claim about post-quantum signatures, stored data, provider compliance or FIPS validation.

The HTTP listener expects a trusted ingress. Configure and test HTTPS separately at the client-facing load balancer. Protect any hop from the TLS terminator to the gateway using private networking and transport encryption appropriate to your threat model. The optional embedding service and cloud metadata client have their own transport settings. If a proxy terminates Valkey TLS, this policy reaches only that proxy.

## Validate before rollout

1. Test the actual primary endpoint and a failover endpoint from the deployment network. With OpenSSL supporting the hybrid group, a DNS endpoint and a private CA, use the following probe. Replace the port as needed. For an IP endpoint use `-verify_ip "$PRIMARY"` in place of the SNI and hostname flags.

   ```sh
   openssl s_client -connect "$PRIMARY:6379" -servername "$PRIMARY" \
     -verify_hostname "$PRIMARY" -CAfile ca.pem -verify_return_error \
     -tls1_3 -groups X25519MLKEM768 -brief </dev/null
   ```

2. Roll out a canary with `SRH_TLS_HYBRID=require`. Verify readiness, authenticated reads and writes on disposable keys, reconnections, failover and latency. Managed service support can vary by endpoint and version. Keep the current revision serving until the canary passes.
3. If the peer lacks the group, choose a compatible endpoint or explicitly review whether policy permits classical negotiation. Preserve certificate verification in both modes.

## Regression tests

Run `cargo test --locked negotiated_backend_key_exchange` with the OpenSSL CLI installed. This generates an ephemeral identity and checks the negotiated group on both ends of real rustls handshakes, including rejection of classical-only TLS 1.3 and TLS 1.2 peers in strict mode.

Run `cargo build --locked && SRH_TLS_DOCKER=1 SRH_BIN=target/debug/srh tests/tls.sh` with Docker, curl and OpenSSL. The test uses the Valkey image pinned in Compose, a disposable CA and loopback ports 16397 and 18097. It checks TLS 1.2 compatibility, strict rejection, hostname verification, backend authentication and invalid startup configurations. Omit `SRH_TLS_DOCKER` to prefer a locally installed TLS-capable `valkey-server`.
