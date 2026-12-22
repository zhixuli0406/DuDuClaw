use super::*;
use http_body_util::Full;
use hyper::{
    Request,
    body::Bytes,
    client::conn::http1,
    header::{AUTHORIZATION, HOST, HeaderValue},
};
use hyper_util::rt::TokioIo;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::net::{TcpStream, lookup_host};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{
        self, ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName},
    },
};

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            !v.is_private()
                && !matches!(
                    v.octets(),
                    [0 | 10 | 127 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [169, 254, ..]
                        | [168, 63, 129, 16]
                        | [192, 0, 0 | 2, ..]
                        | [192, 88, 99, ..]
                        | [192, 31, 196, ..]
                        | [192, 52, 193, ..]
                        | [192, 175, 48, ..]
                        | [198, 18 | 19, ..]
                        | [198, 51, 100, ..]
                        | [203, 0, 113, ..]
                )
        }
        // Only global unicast, excluding protocol allocations, transition
        // mechanisms and documentation ranges. Never unwrap mapped addresses.
        IpAddr::V6(v) => {
            matches!(v.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    v.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..]
                        | [0x2002, ..]
                        | [0x3fff, 0..=0xfff, ..]
                        | [0x2620, 0x4f, 0x8000, ..]
                )
        }
    }
}

fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() && !matches!(v.octets()[3], 0 | 255),
        IpAddr::V6(v) => v.octets()[0] == 0xfd && !matches!(v.segments(), [0xfd00, 0xec2, ..]),
    }
}

impl Network {
    pub(super) fn approved(&self) -> Option<BTreeSet<IpAddr>> {
        match self {
            Self::Public { addresses }
                if (1..=16).contains(&addresses.len()) && addresses.iter().copied().all(public) =>
            {
                let set: BTreeSet<_> = addresses.iter().copied().collect();
                (set.len() == addresses.len()).then_some(set)
            }
            Self::Private {
                address,
                leaf_sha256,
                ..
            } if private(*address) && is_digest(leaf_sha256) => Some(BTreeSet::from([*address])),
            _ => None,
        }
    }

    pub(super) fn resolve(
        &self,
        port: u16,
        answers: impl Iterator<Item = SocketAddr>,
    ) -> Option<SocketAddr> {
        let approved = self.approved()?;
        let mut observed = BTreeSet::new();
        for (i, addr) in answers.enumerate() {
            if i >= 32
                || addr.port() != port
                || !approved.contains(&addr.ip())
                || addr != SocketAddr::new(addr.ip(), port)
            {
                return None;
            }
            observed.insert(addr.ip());
        }
        (observed == approved).then(|| SocketAddr::new(*approved.first().unwrap(), port))
    }

    pub(super) fn roots(&self) -> Option<RootCertStore> {
        let mut roots = RootCertStore::empty();
        if let Self::Private {
            ca_der_hex: Some(hex),
            ..
        } = self
        {
            roots
                .add(CertificateDer::from(hex::decode(hex).ok()?))
                .ok()?;
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        Some(roots)
    }

    pub(super) fn leaf_allowed(&self, der: &[u8]) -> bool {
        match self {
            Self::Public { .. } => true,
            Self::Private { leaf_sha256, .. } => digest(der) == *leaf_sha256,
        }
    }
}

impl Registration {
    pub(super) fn endpoint(&self) -> Option<Url> {
        self.network.approved()?;
        let u = Url::parse(&self.url).ok()?;
        let host = u.domain()?;
        if self.url.len() > 2048
            || u.as_str() != self.url
            || u.scheme() != "https"
            || !u.username().is_empty()
            || u.password().is_some()
            || u.fragment().is_some()
            || u.query().is_some()
            || u.port_or_known_default()? == 0
            || !host.contains('.')
            || host.ends_with('.')
            || host.ends_with(".localhost")
            || host.ends_with(".local")
            || host.ends_with(".home.arpa")
            || matches!(
                host,
                "metadata.google.internal"
                    | "metadata.azure.internal"
                    | "instance-data.ec2.internal"
            )
            || !host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || !u
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
            || u.path().contains("//")
        {
            return None;
        }
        Some(u)
    }

    pub(super) fn request(&self, url: &Url, body: Vec<u8>) -> Option<Request<Full<Bytes>>> {
        let request = Request::post(url.path())
            .header(
                HOST,
                &url[url::Position::BeforeHost..url::Position::AfterPort],
            )
            .header("content-type", "application/json")
            .header("connection", "close")
            .body(Full::new(Bytes::from(body)))
            .ok()?;
        Some(request)
    }
}

type Body = Full<Bytes>;
pub(crate) struct Ready<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin = TcpStream> {
    selection: Selection,
    bearer: Option<credentials::Source>,
    sender: http1::SendRequest<Body>,
    connection: http1::Connection<TokioIo<TlsStream<T>>, Body>,
    request: Request<Body>,
}

pub(super) async fn connect_pinned(
    selection: Selection,
    r: Registration,
    url: Url,
    body: Vec<u8>,
) -> Option<Ready> {
    let host = url.domain()?;
    let port = url.port_or_known_default()?;
    // Absolute DNS query. No proxy, fallback lookup, redirect or connection pool.
    let absolute = format!("{host}.");
    let answers = lookup_host((absolute.as_str(), port)).await.ok()?;
    let peer = r.network.resolve(port, answers)?;
    let socket = TcpStream::connect(peer).await.ok()?;
    if socket.peer_addr().ok()? != peer || socket.local_addr().ok()?.ip() == peer.ip() {
        return None;
    }
    handshake(selection, r, url, body, socket).await
}

pub(super) async fn handshake<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    selection: Selection,
    r: Registration,
    url: Url,
    body: Vec<u8>,
    socket: T,
) -> Option<Ready<T>> {
    let host = url.domain()?;
    let name = ServerName::try_from(host.to_owned()).ok()?;
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(r.network.roots()?)
            .with_no_client_auth();
    let stream = TlsConnector::from(Arc::new(config))
        .connect(name, socket)
        .await
        .ok()?;
    if !r
        .network
        .leaf_allowed(stream.get_ref().1.peer_certificates()?.first()?.as_ref())
    {
        return None;
    }
    let (sender, connection) = http1::Builder::new()
        .max_buf_size(16384)
        .handshake(TokioIo::new(stream))
        .await
        .ok()?;
    Some(Ready {
        bearer: r.use_bearer.then_some(r.bearer_source),
        selection,
        sender,
        connection,
        request: r.request(&url, body)?,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    Accepted(u16),
    NotSent,
    Unknown(Option<u16>),
}

impl Delivery {
    pub(crate) fn receipt(&self) -> String {
        match self {
            Self::Accepted(code) => format!("webhook_accepted_http_{code}"),
            Self::NotSent => "webhook_not_sent".into(),
            Self::Unknown(Some(code)) => format!("webhook_unknown_http_{code}"),
            Self::Unknown(None) => "webhook_unknown".into(),
        }
    }
}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Ready<T> {
    // Read exactly one revision-bound source before acquiring database
    // reservations. Never downgrade or try another source on failure.
    pub(crate) fn seal(mut self) -> Option<Sealed<T>> {
        if let Some(source) = self.bearer {
            let token = source.read(&self.selection.revision)?;
            self.request
                .headers_mut()
                .insert(AUTHORIZATION, bearer_header(token.expose())?);
        }
        Some(Sealed(self))
    }
}

pub(super) fn bearer_header(token: &str) -> Option<HeaderValue> {
    if !(1..=2048).contains(&token.len())
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
    {
        return None;
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

pub(crate) struct Sealed<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(Ready<T>);

impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Sealed<T> {
    // The closure consumes and releases all fences before the first HTTP poll.
    pub(crate) fn enqueue(
        self,
        home: &Path,
        authorize: impl FnOnce(&mut dyn FnMut()) -> bool,
    ) -> Option<impl std::future::Future<Output = Delivery>> {
        if registered(home, &self.0.selection).is_none() {
            return None;
        }
        let Ready {
            mut sender,
            mut connection,
            request,
            ..
        } = self.0;
        // Queue exactly one request within the synchronous ACL fence. Even if
        // its commit fails after enqueue, dropping the unpolled driver sends nothing.
        let mut pending = Some(request);
        let mut queued = None;
        if !authorize(&mut || {
            if let Some(request) = pending.take() {
                queued = Some(sender.send_request(request));
            }
        }) {
            return None;
        }
        let Some(response) = queued else {
            return None;
        };
        Some(async move {
            tokio::pin!(response);
            let result = tokio::time::timeout(Duration::from_secs(8), async {
                tokio::select! {
                    biased;
                    result = &mut response => result,
                    _ = &mut connection => response.await,
                }
            })
            .await;
            match result {
                Ok(Ok(r)) if r.status().is_success() => Delivery::Accepted(r.status().as_u16()),
                Ok(Ok(r)) => Delivery::Unknown(Some(r.status().as_u16())),
                _ => Delivery::Unknown(None),
            }
        })
    }
}
