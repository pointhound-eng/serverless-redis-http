use crate::metrics;
use crate::resp::{self, Reply};
use percent_encoding::percent_decode_str;
use rustls::{
    ClientConfig, RootCertStore,
    crypto::aws_lc_rs::{self, kx_group::X25519MLKEM768},
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
use std::sync::atomic::Ordering::Relaxed;
use std::{
    env, io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::Semaphore,
};
use tokio_rustls::TlsConnector;
use url::Url;

pub(crate) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}
pub type Socket = BufReader<Box<dyn Transport>>;

pub struct Backend {
    url: Url,
    tls: Option<TlsConnector>,
    metadata: Option<reqwest::Client>,
    idle: Mutex<Vec<(Instant, Instant, Socket)>>,
    slots: Semaphore,
    connect_timeout: Duration,
}

fn decode(s: &str) -> String {
    percent_decode_str(s)
        .decode_utf8()
        .expect("invalid URL encoding")
        .into_owned()
}

fn tls_connector(roots: RootCertStore, require_hybrid: bool) -> TlsConnector {
    let mut provider = aws_lc_rs::default_provider();
    // Restrict the handshake itself, before a password or IAM token is available.
    let versions = if require_hybrid {
        provider.kx_groups = vec![X25519MLKEM768];
        &[&rustls::version::TLS13][..]
    } else {
        provider
            .kx_groups
            .retain(|group| group.name() != X25519MLKEM768.name());
        provider.kx_groups.insert(0, X25519MLKEM768);
        rustls::DEFAULT_VERSIONS
    };
    let config = ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(versions)
        .expect("backend TLS configuration")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

impl Backend {
    pub fn new(size: usize) -> Self {
        let url = Url::parse(&env::var("SRH_CONNECTION_STRING").expect("missing backend"))
            .expect("invalid backend URL");
        assert!(url.host().is_some() && url.query().is_none() && url.fragment().is_none());
        assert!(
            matches!(url.path(), "" | "/" | "/0"),
            "only database 0 is supported"
        );
        let iam = crate::flag("SRH_GCP_IAM");
        let ca = env::var_os("SRH_CA_FILE");
        let hybrid = env::var_os("SRH_TLS_HYBRID");
        let require_hybrid = match hybrid.as_deref() {
            None => false,
            Some(mode) if mode == "prefer" => false,
            Some(mode) if mode == "require" => true,
            _ => panic!("SRH_TLS_HYBRID must be prefer or require"),
        };
        let tls = match url.scheme() {
            "rediss" => {
                let mut roots = RootCertStore::empty();
                if let Some(file) = ca {
                    for cert in CertificateDer::pem_file_iter(file).expect("CA file") {
                        roots.add(cert.expect("CA PEM")).expect("CA certificate");
                    }
                    assert!(!roots.is_empty(), "CA bundle is empty");
                } else {
                    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                }
                Some(tls_connector(roots, require_hybrid))
            }
            "redis" if !iam && ca.is_none() && hybrid.is_none() => None,
            _ => {
                panic!("expected redis or rediss URL, TLS required with IAM, CA or SRH_TLS_HYBRID")
            }
        };
        if iam {
            assert!(url.password().is_none() && url.username().is_empty());
        }
        let metadata = iam.then(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap()
        });
        Self {
            url,
            tls,
            metadata,
            idle: Mutex::new(Vec::new()),
            slots: Semaphore::new(size),
            connect_timeout: Duration::from_millis(
                crate::setting("SRH_CONNECT_TIMEOUT_MS", 3000) as u64
            ),
        }
    }

    pub async fn connect(&self) -> io::Result<Socket> {
        let result = tokio::time::timeout(self.connect_timeout, self.open())
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
        if result.is_err() {
            metrics::CONNECT_FAILED.fetch_add(1, Relaxed);
        }
        result
    }

    async fn open(&self) -> io::Result<Socket> {
        let host = self.url.host_str().unwrap().trim_matches(['[', ']']);
        let tcp = TcpStream::connect((host, self.url.port().unwrap_or(6379))).await?;
        tcp.set_nodelay(true)?;
        let stream: Box<dyn Transport> = match &self.tls {
            Some(tls) => Box::new(
                tls.connect(
                    ServerName::try_from(host.to_owned()).map_err(io::Error::other)?,
                    tcp,
                )
                .await?,
            ),
            None => Box::new(tcp),
        };
        let mut socket = BufReader::new(stream);
        let mut auth = Vec::new();
        if let Some(client) = &self.metadata {
            const TOKEN_URL: &str = "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";
            let token: serde_json::Value = client
                .get(TOKEN_URL)
                .header("Metadata-Flavor", "Google")
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(io::Error::other)?
                .json()
                .await
                .map_err(io::Error::other)?;
            resp::pack(
                &mut auth,
                &[
                    "AUTH",
                    token["access_token"]
                        .as_str()
                        .ok_or(io::ErrorKind::PermissionDenied)?,
                ],
            );
        } else if let Some(password) = self.url.password() {
            let password = decode(password);
            if self.url.username().is_empty() {
                resp::pack(&mut auth, &["AUTH", &password]);
            } else {
                resp::pack(
                    &mut auth,
                    &["AUTH", &decode(self.url.username()), &password],
                );
            }
        }
        if !auth.is_empty() {
            socket.write_all(&auth).await?;
            if !matches!(resp::read(&mut socket,&mut 4096,0).await?,Reply::Data(s) if s==b"OK") {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(socket)
    }

    pub async fn execute(&self, commands: &[Vec<String>], atomic: bool) -> io::Result<Vec<Reply>> {
        let _permit = match self.slots.try_acquire() {
            Ok(slot) => slot,
            Err(_) => {
                metrics::POOL_WAIT.fetch_add(1, Relaxed);
                self.slots.acquire().await.unwrap()
            }
        };
        let idle = self.idle.lock().unwrap().pop();
        let (opened, mut socket) = match idle {
            Some((opened, at, socket))
                if at.elapsed() < Duration::from_secs(30)
                    && opened.elapsed() < Duration::from_secs(300) =>
            {
                (opened, socket)
            }
            _ => (Instant::now(), self.connect().await?),
        };
        // Track early returns and cancelled operations, including deadline expiry.
        struct Checkout {
            returned: bool,
        }
        impl Drop for Checkout {
            fn drop(&mut self) {
                if !self.returned {
                    metrics::DISCARDED.fetch_add(1, Relaxed);
                }
            }
        }
        let mut checkout = Checkout { returned: false };
        let mut bytes = Vec::new();
        let mut budget = resp::MAX_REPLY;
        if atomic {
            // Confirm MULTI before sending writes, even when ACLs reject transactions.
            resp::pack(&mut bytes, &["MULTI"]);
            socket.write_all(&bytes).await?;
            if !matches!(resp::read(&mut socket,&mut budget,0).await?,Reply::Data(s) if s==b"OK") {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            bytes.clear();
        }
        for command in commands {
            resp::pack(&mut bytes, command);
        }
        if atomic {
            resp::pack(&mut bytes, &["EXEC"]);
        }
        socket.write_all(&bytes).await?;
        let mut replies = Vec::with_capacity(commands.len());
        for _ in commands {
            replies.push(resp::read(&mut socket, &mut budget, 0).await?);
        }
        if atomic {
            match resp::read(&mut socket, &mut budget, 0).await? {
                Reply::Array(results) if results.len() == commands.len() => replies = results,
                Reply::Error(e) => {
                    budget
                        .checked_sub(e.len().saturating_mul(replies.len()))
                        .ok_or(io::ErrorKind::InvalidData)?;
                    for item in &mut replies {
                        if !matches!(item, Reply::Error(_)) {
                            *item = Reply::Error(e.clone());
                        }
                    }
                }
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
        // Cancellation, timeouts and incomplete replies drop the entire socket.
        if !replies.iter().any(
            |r| matches!(r,Reply::Error(s) if s.starts_with("READONLY") || s.starts_with("NOAUTH")),
        ) {
            self.idle
                .lock()
                .unwrap()
                .push((opened, Instant::now(), socket));
            checkout.returned = true;
        }
        Ok(replies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{
        ProtocolVersion, ServerConfig,
        crypto::aws_lc_rs::kx_group::X25519,
        pki_types::PrivateKeyDer,
        version::{TLS12, TLS13},
    };
    use tokio_rustls::TlsAcceptor;

    #[tokio::test]
    async fn negotiated_backend_key_exchange() {
        // Generate a short-lived identity in memory. No test keys enter the repository.
        let output = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
                "-",
            ])
            .output()
            .expect("OpenSSL CLI for TLS tests");
        assert!(output.status.success());
        let cert = CertificateDer::from_pem_slice(&output.stdout).unwrap();
        let key = PrivateKeyDer::from_pem_slice(&output.stdout).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();

        for (version, groups, expected) in [
            (&TLS13, vec![X25519MLKEM768, X25519], X25519MLKEM768),
            (&TLS13, vec![X25519], X25519),
            (&TLS12, vec![X25519], X25519),
        ] {
            let mut provider = aws_lc_rs::default_provider();
            provider.kx_groups = groups;
            let server = ServerConfig::builder_with_provider(provider.into())
                .with_protocol_versions(&[version])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.clone()], key.clone_key())
                .unwrap();
            let acceptor = TlsAcceptor::from(Arc::new(server));
            for require in [false, true] {
                let connector = tls_connector(roots.clone(), require);
                let (client, peer) = tokio::io::duplex(65536);
                let (client, peer) = tokio::join!(
                    connector.connect(ServerName::try_from("localhost").unwrap(), client),
                    acceptor.accept(peer)
                );
                if require && expected.name() != X25519MLKEM768.name() {
                    assert!(client.is_err() && peer.is_err());
                    continue;
                }
                let client = client.unwrap();
                let session = client.get_ref().1;
                assert_eq!(session.protocol_version(), Some(version.version));
                assert_eq!(
                    session.negotiated_key_exchange_group().unwrap().name(),
                    expected.name()
                );
                assert_eq!(
                    peer.unwrap()
                        .get_ref()
                        .1
                        .negotiated_key_exchange_group()
                        .unwrap()
                        .name(),
                    expected.name()
                );
                if require {
                    assert_eq!(session.protocol_version(), Some(ProtocolVersion::TLSv1_3));
                }
            }
        }
    }
}
