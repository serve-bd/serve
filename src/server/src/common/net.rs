//! Requests to addresses people type. They reach the internet only, never this server, its network or a cloud's
//! metadata service.

use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use ipnet::IpNet;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    Client, ClientBuilder, Method, Response, StatusCode, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{HeaderMap, LOCATION},
    redirect::Policy,
};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

/// Loopback, private, link-local (cloud metadata), carrier, multicast and reserved ranges.
const PRIVATE: [&str; 18] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/3",
    // Unspecified, loopback and the old form that carries an IPv4 address.
    "::/96",
    // NAT64 and 6to4 carry one too.
    "64:ff9b::/96",
    "64:ff9b:1::/48",
    "2002::/16",
    "fc00::/7",
    "fe80::/10",
    "fec0::/10",
    "ff00::/8",
];

/// Encodes what encodeURIComponent does.
pub fn component(s: &str) -> String {
    const KEPT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');
    utf8_percent_encode(s, KEPT).to_string()
}

/// Whether an address is not one on the internet. `::ffff:127.0.0.1` counts as the IPv4 address in it.
pub fn is_private(ip: IpAddr) -> bool {
    static RANGES: LazyLock<Vec<IpNet>> = LazyLock::new(|| PRIVATE.iter().map(|r| r.parse().expect("the range is valid")).collect());
    let ip = ip.to_canonical();
    RANGES.iter().any(|r| r.contains(&ip))
}

/// The addresses of a name; an IP address is its own.
pub async fn addresses(host: &str) -> std::io::Result<Vec<IpAddr>> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse() {
        return Ok(vec![ip]);
    }
    Ok(tokio::net::lookup_host((host, 0)).await?.map(|a| a.ip()).collect())
}

/// Whether a host is on a private network, or does not resolve.
pub async fn host_is_private(host: &str) -> bool {
    addresses(host).await.map_or(true, |list| list.is_empty() || list.into_iter().any(is_private))
}

/// Looks names up and refuses private answers. The connection is made to what was checked here: a name
/// cannot be public for a check and private for the request.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if found.is_empty() || found.iter().any(|a| is_private(a.ip())) {
                return Err(format!("{} points at a private network address.", name.as_str()).into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// Every client starts here. It says who asks: GitHub refuses a request that does not, and so do firewalls such as
/// Cloudflare's. reqwest does not say it by itself.
#[expect(clippy::disallowed_methods, reason = "this is the one place")]
pub fn builder() -> ClientBuilder {
    Client::builder().user_agent("serve")
}

/// No redirects and no proxy: each would lead past the check.
fn client() -> &'static Client {
    static CLIENT: LazyLock<Client> = LazyLock::new(|| builder().dns_resolver(Arc::new(PublicOnly)).redirect(Policy::none()).no_proxy().build().expect("the TLS library starts"));
    &CLIENT
}

/// Which certificates a connection takes.
pub enum Trust {
    /// Those browsers trust.
    Public,
    /// Any, where someone chose that for a server of their own. What it showed can be kept.
    Any(Option<Arc<Mutex<Option<CertificateDer<'static>>>>>),
    /// This one, which someone accepted as it is.
    Only(CertificateDer<'static>),
}

/// A client that waits long for an answer: an AI can think for minutes before it says a word.
pub fn patient_client(private: bool) -> anyhow::Result<Client> {
    let make = builder().redirect(Policy::none()).no_proxy().connect_timeout(Duration::from_secs(20)).read_timeout(Duration::from_secs(600));
    Ok(if private { make } else { make.dns_resolver(Arc::new(PublicOnly)) }.build()?)
}

/// A client for a server people run themselves. `private`: it may be on our own network. `insecure`: its
/// certificate may be one it made itself.
pub fn client_for(private: bool, insecure: bool) -> anyhow::Result<Client> {
    client_with(private, if insecure { Trust::Any(None) } else { Trust::Public })
}

pub fn client_with(private: bool, trust: Trust) -> anyhow::Result<Client> {
    let make = builder().redirect(Policy::none()).connect_timeout(Duration::from_secs(20)).read_timeout(Duration::from_secs(120));
    let make = if matches!(trust, Trust::Public) { make } else { make.use_preconfigured_tls(tls_with(trust)?) };
    Ok(if private { make } else { make.dns_resolver(Arc::new(PublicOnly)).no_proxy() }.build()?)
}

/// TLS for connections that are not HTTP.
pub fn tls(insecure: bool) -> anyhow::Result<rustls::ClientConfig> {
    tls_with(if insecure { Trust::Any(None) } else { Trust::Public })
}

/// Our cryptography for TLS. The other one that rustls has, with protection against quantum computers, needs a C
/// compiler for each platform.
#[allow(deprecated)]
pub fn crypto() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub fn tls_with(trust: Trust) -> anyhow::Result<rustls::ClientConfig> {
    let provider = Arc::new(crypto());
    let make = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions()?;
    if !matches!(trust, Trust::Public) {
        return Ok(make.dangerous().with_custom_certificate_verifier(Arc::new(Chosen { trust, provider })).with_no_client_auth());
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Ok(make.with_root_certificates(roots).with_no_client_auth())
}

/// Checks a certificate against what someone chose. That the server has its key is checked as always.
struct Chosen {
    trust: Trust,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl std::fmt::Debug for Chosen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chosen")
    }
}

impl ServerCertVerifier for Chosen {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        match &self.trust {
            Trust::Any(Some(shown)) => *shown.lock().expect("nothing panics while it is held") = Some(cert.clone().into_owned()),
            Trust::Only(known) if known != cert => return Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)),
            _ => {}
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// An address the client above may open: an IP address in it is not looked up, so it is checked here.
fn checked(url: &Url) -> anyhow::Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        bail!("Only http and https URLs are allowed.");
    }
    let ip = match url.host() {
        Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        Some(url::Host::Domain(_)) => None,
        None => bail!("The URL has no host."),
    };
    if ip.is_some_and(is_private) { Err(anyhow!("That address points at a private network.")) } else { Ok(()) }
}

/// The reason at the bottom of an error: "connection refused", not "error sending request for url".
pub fn reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "The server did not answer in time.".into();
    }
    let mut cause: &dyn std::error::Error = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// Opens a public address and follows its redirects, each checked again. `headers` go to its own host only.
pub async fn get(url: &str, headers: HeaderMap, redirects: usize, timeout: Duration) -> anyhow::Result<Response> {
    let mut url = Url::parse(url)?;
    let origin = url.origin();
    for _ in 0..=redirects {
        checked(&url)?;
        let own = if url.origin() == origin { headers.clone() } else { HeaderMap::new() };
        let res = client().get(url.clone()).headers(own).timeout(timeout).send().await.map_err(|e| anyhow!(reason(&e)))?;
        match res.headers().get(LOCATION).filter(|_| res.status().is_redirection()) {
            Some(to) => url = url.join(to.to_str().context("The redirect is not a valid address.")?)?,
            None => return Ok(res),
        }
    }
    bail!("Too many redirects.")
}

/// Sends something to a public address and reads the answer, up to 64 KB. A redirect is an answer.
pub async fn send(method: Method, url: &str, headers: HeaderMap, body: Option<String>, timeout: Duration) -> anyhow::Result<(StatusCode, String)> {
    let (status, bytes) = send_limited(method, url, headers, body, timeout, 64 * 1024).await?;
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

/// The same for an answer of up to `limit` bytes.
pub async fn send_limited(method: Method, url: &str, headers: HeaderMap, body: Option<String>, timeout: Duration, limit: usize) -> anyhow::Result<(StatusCode, Vec<u8>)> {
    ask(method, url, headers, body, timeout, limit).await.map(|(status, _, body)| (status, body))
}

/// The same with the answer's headers.
pub async fn ask(method: Method, url: &str, headers: HeaderMap, body: Option<String>, timeout: Duration, limit: usize) -> anyhow::Result<(StatusCode, HeaderMap, Vec<u8>)> {
    let url = Url::parse(url)?;
    checked(&url)?;
    let ask = client().request(method, url).headers(headers).timeout(timeout);
    let ask = if let Some(body) = body { ask.body(body) } else { ask };
    let res = ask.send().await.map_err(|e| anyhow!(reason(&e)))?;
    Ok((res.status(), res.headers().clone(), read(res, limit).await?))
}

/// An answer's body, refused once it is larger than `limit` bytes.
pub async fn read(mut res: Response, limit: usize) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(part) = res.chunk().await.map_err(|e| anyhow!(reason(&e)))? {
        if out.len() + part.len() > limit {
            bail!("The answer is larger than {} KB.", limit / 1024);
        }
        out.extend_from_slice(&part);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of client says who asks, and a request may still say something else.
    #[tokio::test]
    async fn says_who_asks() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        let heard = async || {
            let (mut c, _) = server.accept().await.unwrap();
            let mut said = vec![0; 4096];
            let n = c.read(&mut said).await.unwrap();
            c.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await.unwrap();
            String::from_utf8_lossy(&said[..n]).to_lowercase()
        };
        for client in [
            crate::instance::http().clone(),
            crate::instance::http_direct().clone(),
            patient_client(true).unwrap(),
            client_for(true, false).unwrap(),
            client_for(true, true).unwrap(),
        ] {
            let (said, _) = tokio::join!(heard(), client.get(&url).send());
            assert!(said.contains("\r\nuser-agent: serve\r\n"), "{said}");
            let (said, _) = tokio::join!(heard(), client.get(&url).header("user-agent", "other").send());
            assert!(said.contains("\r\nuser-agent: other\r\n") && !said.contains("serve"), "{said}");
        }
    }

    #[test]
    fn private_addresses() {
        for ip in
            ["127.0.0.1", "10.1.2.3", "169.254.169.254", "100.100.0.1", "0.0.0.0", "255.255.255.255", "::1", "::ffff:127.0.0.1", "::7f00:1", "fd00::1", "fe80::1", "64:ff9b::a00:1"]
        {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "172.32.0.1", "192.0.2.1", "2606:4700::1111", "::ffff:8.8.8.8"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test]
    async fn nothing_private_is_opened() {
        let wait = Duration::from_secs(2);
        for url in ["http://127.0.0.1:1/", "http://[::1]:1/", "http://2130706433/", "http://0x7f.1/", "http://localhost:1/", "ftp://example.com/", "file:///etc/passwd"] {
            let e = get(url, HeaderMap::new(), 0, wait).await.unwrap_err().to_string();
            assert!(e.contains("private network") || e.contains("Only http"), "{url}: {e}");
            assert!(send(Method::POST, url, HeaderMap::new(), None, wait).await.is_err());
        }
    }
}
