use crate::resp::{self, Reply};
use percent_encoding::percent_decode_str;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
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
}

fn decode(s: &str) -> String {
    percent_decode_str(s)
        .decode_utf8()
        .expect("invalid URL encoding")
        .into_owned()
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
                Some(TlsConnector::from(Arc::new(
                    ClientConfig::builder_with_provider(
                        rustls::crypto::aws_lc_rs::default_provider().into(),
                    )
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
                )))
            }
            "redis" if !iam && ca.is_none() => None,
            _ => panic!("expected redis or rediss URL, TLS required with IAM or CA"),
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
        }
    }

    pub async fn connect(&self) -> io::Result<Socket> {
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
        let _permit = self.slots.acquire().await.unwrap();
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
        }
        Ok(replies)
    }
}
