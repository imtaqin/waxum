//! Per-session outbound proxy.
//!
//! A session can be given its own HTTP CONNECT proxy
//! (`PUT /sessions/{id}/settings/proxy`), so several accounts on one waxum
//! each reach WhatsApp from their own address. Both ways a session talks to
//! WhatsApp go through it: the WebSocket ([`ProxyDialer`]) and the
//! media/version HTTP calls ([`crate::net::build_proxied_http_client`]).
//!
//! The rule everything here follows: a session with a proxy never falls
//! back to a direct connection. A proxy that cannot be used fails the
//! connection, and the client retries through the same proxy with its
//! usual growing delay. Call media is UDP, which a CONNECT proxy cannot
//! carry, so [`DirectMediaBlocked`] refuses it instead of letting it out
//! from the server's own address.
//!
//! [`ProxyHealth`] tracks whether the proxy works. The library reports no
//! event for a connect that fails before login, so without this a dead
//! proxy looks like a session that is forever "connecting".

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use wacore::voip_control::transport::RelayTransportError;
use whatsapp_rust::transport::{BoxedStream, StreamDialer, TokioTransportError};
use whatsapp_rust::voip::transport::{BoxedDatagram, DatagramDialer};

use crate::api::shared::sessions::models::{ProxyState, SessionProxyStatus};

/// Failed connects in a row before a proxy counts as down.
pub const FAILURES_BEFORE_DOWN: u32 = 3;

/// How long the proxy has to accept the connection and open the tunnel.
/// Below the 20 s the client allows for a whole connect, so a proxy that
/// never answers is reported as such.
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(15);

/// Largest CONNECT response head accepted from a proxy.
const MAX_RESPONSE_HEAD: usize = 8 * 1024;

/// A validated `http://[user:pass@]host:port` proxy.
///
/// Parsed by `ureq`, which also carries the media calls, so the two paths
/// cannot read one URL differently. `ureq` sends credentials exactly as
/// written and does not percent-decode them, hence the `%` check.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionProxy {
    url: String,
    parsed: ureq::Proxy,
}

impl SessionProxy {
    /// Parses and validates a proxy URL. Errors never repeat the URL, since
    /// it may hold a password.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let url = raw.trim();
        let parsed = ureq::Proxy::new(url)
            .map_err(|_| "invalid proxy URL, expected http://user:password@host:port")?;
        if parsed.protocol() != ureq::ProxyProtocol::Http {
            return Err("unsupported proxy scheme, only http:// (CONNECT) is supported".into());
        }
        let authority = parsed.uri().authority().ok_or("proxy URL has no host")?;
        if authority.host().is_empty() || authority.port_u16().unwrap_or(0) == 0 {
            return Err("proxy URL needs a host and a port".into());
        }
        if authority.as_str().contains('%') {
            return Err(
                "percent-encoded proxy credentials are not supported; use a username and password without reserved characters".into(),
            );
        }
        Ok(Self {
            url: url.to_string(),
            parsed,
        })
    }

    /// The URL as given, password included. For storage only.
    pub fn as_url(&self) -> &str {
        &self.url
    }

    /// `host:port`, for logs.
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.parsed.host(), self.parsed.port())
    }

    /// The URL with the password masked, for API responses and webhooks.
    pub fn redacted(&self) -> String {
        match (self.parsed.username(), self.parsed.password()) {
            (Some(user), Some(_)) => format!("http://{user}:***@{}", self.endpoint()),
            (Some(user), None) => format!("http://{user}@{}", self.endpoint()),
            _ => format!("http://{}", self.endpoint()),
        }
    }

    pub(crate) fn to_ureq(&self) -> ureq::Proxy {
        self.parsed.clone()
    }

    /// The `Proxy-Authorization` value, if the URL carries credentials.
    fn authorization(&self) -> Option<String> {
        let user = self.parsed.username()?;
        let pass = self.parsed.password().unwrap_or_default();
        let encoded = base64::prelude::BASE64_STANDARD.encode(format!("{user}:{pass}"));
        Some(format!("Basic {encoded}"))
    }

    /// Opens a tunnel to `host:port`. The name is resolved by the proxy.
    async fn connect(&self, host: &str, port: u16) -> io::Result<TcpStream> {
        let proxy_host = self
            .parsed
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let mut stream = TcpStream::connect((proxy_host, self.parsed.port())).await?;
        stream.set_nodelay(true)?;

        let target = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if let Some(value) = self.authorization() {
            request.push_str(&format!("Proxy-Authorization: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;

        let status = read_connect_status(&mut stream).await?;
        if !(200..300).contains(&status) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("the proxy answered {status} to CONNECT"),
            ));
        }
        Ok(stream)
    }
}

impl fmt::Debug for SessionProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SessionProxy")
            .field(&self.redacted())
            .finish()
    }
}

/// Reads a CONNECT response head and returns its status code.
///
/// Reads one byte at a time so nothing past the blank line is consumed:
/// what follows belongs to the tunnel. This runs once per connection and
/// the head is a few hundred bytes.
async fn read_connect_status(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<u16> {
    let invalid = |msg: &'static str| io::Error::new(io::ErrorKind::InvalidData, msg);
    let mut head = Vec::with_capacity(256);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_RESPONSE_HEAD {
            return Err(invalid("the proxy sent an oversized CONNECT response"));
        }
        head.push(stream.read_u8().await.map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => io::Error::new(
                io::ErrorKind::ConnectionReset,
                "the proxy closed the connection before answering CONNECT",
            ),
            _ => e,
        })?);
    }
    let line = head.split(|b| *b == b'\r').next().unwrap_or_default();
    let line = std::str::from_utf8(line).unwrap_or_default();
    let mut parts = line.split(' ');
    if !parts.next().is_some_and(|v| v.starts_with("HTTP/1.")) {
        return Err(invalid("the proxy did not answer CONNECT with HTTP"));
    }
    parts
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| invalid("the proxy sent a malformed CONNECT response"))
}

/// A change worth telling the operator about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyTransition {
    Down,
    /// Back up after being down for this many seconds.
    Up {
        down_secs: i64,
    },
}

#[derive(Debug, Default)]
struct HealthInner {
    state: ProxyState,
    failures: u32,
    last_error: Option<String>,
    down_since: Option<i64>,
}

/// Whether one session's proxy is working, from its WhatsApp connections.
///
/// Belongs to one proxy: changing a session's proxy installs a new one, so
/// late results from a connection through the old proxy cannot affect it.
#[derive(Debug)]
pub struct ProxyHealth {
    proxy: SessionProxy,
    inner: Mutex<HealthInner>,
}

impl ProxyHealth {
    pub fn new(proxy: SessionProxy) -> Self {
        Self {
            proxy,
            inner: Mutex::default(),
        }
    }

    pub fn proxy(&self) -> &SessionProxy {
        &self.proxy
    }

    pub fn is_down(&self) -> bool {
        self.inner.lock().state == ProxyState::Down
    }

    pub fn snapshot(&self) -> SessionProxyStatus {
        let inner = self.inner.lock();
        SessionProxyStatus {
            url: self.proxy.redacted(),
            state: inner.state,
            consecutive_failures: inner.failures,
            last_error: inner.last_error.clone(),
            down_since: inner.down_since,
        }
    }

    fn record_success(&self) -> Option<ProxyTransition> {
        let mut inner = self.inner.lock();
        let previous = std::mem::take(&mut *inner);
        inner.state = ProxyState::Up;
        (previous.state == ProxyState::Down).then(|| ProxyTransition::Up {
            down_secs: previous
                .down_since
                .map_or(0, |since| (chrono::Utc::now().timestamp() - since).max(0)),
        })
    }

    fn record_failure(&self, error: String) -> Option<ProxyTransition> {
        let mut inner = self.inner.lock();
        inner.failures = inner.failures.saturating_add(1);
        inner.last_error = Some(error);
        if inner.state == ProxyState::Down || inner.failures < FAILURES_BEFORE_DOWN {
            return None;
        }
        inner.state = ProxyState::Down;
        inner.down_since = Some(chrono::Utc::now().timestamp());
        Some(ProxyTransition::Down)
    }
}

/// Called when a proxy goes down or comes back.
pub type TransitionHook = Arc<dyn Fn(ProxyTransition) + Send + Sync>;

#[derive(Clone)]
struct Reporter {
    health: Arc<ProxyHealth>,
    hook: TransitionHook,
}

impl Reporter {
    fn success(&self) {
        if let Some(transition) = self.health.record_success() {
            (self.hook)(transition);
        }
    }

    fn failure(&self, error: String) {
        tracing::warn!(
            proxy = %self.health.proxy.endpoint(),
            error = %error,
            "connection through the session proxy failed; retrying through the same proxy"
        );
        if let Some(transition) = self.health.record_failure(error) {
            (self.hook)(transition);
        }
    }
}

/// Dials the WhatsApp socket through a session's proxy, and only through it.
pub struct ProxyDialer {
    reporter: Reporter,
}

impl ProxyDialer {
    pub fn new(health: Arc<ProxyHealth>, hook: TransitionHook) -> Self {
        Self {
            reporter: Reporter { health, hook },
        }
    }
}

#[async_trait]
impl StreamDialer for ProxyDialer {
    async fn dial(&self, host: &str, port: u16) -> Result<BoxedStream, TokioTransportError> {
        let proxy = &self.reporter.health.proxy;
        let opened = tokio::time::timeout(TUNNEL_TIMEOUT, proxy.connect(host, port))
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "the proxy did not open a tunnel within {} s",
                        TUNNEL_TIMEOUT.as_secs()
                    ),
                ))
            });
        match opened {
            Ok(stream) => Ok(Box::new(Tunnel {
                stream,
                unproven: Some(self.reporter.clone()),
            })),
            Err(e) => {
                self.reporter.failure(e.to_string());
                Err(e.into())
            }
        }
    }
}

/// An open tunnel that has not proven itself until data comes back.
///
/// Some proxies answer CONNECT with 200 before they have reached the
/// target. Counting that as success would hide a proxy that never carries
/// anything, so the first byte received is what counts, and a tunnel
/// dropped without one is a failure.
struct Tunnel {
    stream: TcpStream,
    unproven: Option<Reporter>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(reporter) = self.unproven.take() {
            reporter.failure("the tunnel closed before WhatsApp answered through it".into());
        }
    }
}

impl AsyncRead for Tunnel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.stream).poll_read(cx, buf);
        if buf.filled().len() > before {
            if let Some(reporter) = self.unproven.take() {
                reporter.success();
            }
        }
        polled
    }
}

impl AsyncWrite for Tunnel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

/// Refuses call media for a session with a proxy.
///
/// Media goes over UDP straight to a WhatsApp relay, which a CONNECT proxy
/// cannot carry. The call endpoints already refuse such a session; this is
/// the guarantee underneath them.
pub struct DirectMediaBlocked;

#[async_trait]
impl DatagramDialer for DirectMediaBlocked {
    async fn dial(&self, _relay: SocketAddr) -> Result<BoxedDatagram, RelayTransportError> {
        Err(RelayTransportError::adapter(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "call media is not available on a session with a proxy",
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn proxy(url: &str) -> SessionProxy {
        SessionProxy::parse(url).expect("valid proxy")
    }

    /// Accepts one connection, returns the request head it saw and answers
    /// with `response`, then `tunnel` as the first bytes from the target.
    async fn fake_proxy(
        response: &'static str,
        tunnel: &'static [u8],
    ) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = tokio::spawn(async move {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(peer.read_u8().await.unwrap());
            }
            peer.write_all(response.as_bytes()).await.unwrap();
            peer.write_all(tunnel).await.unwrap();
            String::from_utf8(head).unwrap()
        });
        (port, served)
    }

    type Seen = Arc<Mutex<Vec<ProxyTransition>>>;

    fn dialer(proxy: SessionProxy) -> (ProxyDialer, Arc<ProxyHealth>, Seen) {
        let health = Arc::new(ProxyHealth::new(proxy));
        let seen: Seen = Arc::default();
        let sink = seen.clone();
        let hook: TransitionHook = Arc::new(move |t| sink.lock().push(t));
        (ProxyDialer::new(health.clone(), hook), health, seen)
    }

    #[test]
    fn urls_are_validated_and_errors_never_repeat_them() {
        for bad in [
            "",
            "http://",
            "http://host",
            "http://host:0",
            "socks5://u:hunter2@host:1080",
            "https://u:hunter2@host:443",
            "ftp://u:hunter2@host:21",
            "http://u:hunter2%40@host:8080",
            "http://u:hunter2 @host:8080",
        ] {
            let error = SessionProxy::parse(bad).expect_err(bad);
            assert!(!error.contains("hunter2"), "{error}");
        }
        assert_eq!(proxy("http://10.0.0.1:8080").endpoint(), "10.0.0.1:8080");
    }

    #[test]
    fn the_password_is_masked_everywhere_but_storage() {
        let p = proxy("http://user-ip-1:hunter2@proxy.test:8080");
        assert_eq!(p.redacted(), "http://user-ip-1:***@proxy.test:8080");
        assert_eq!(p.as_url(), "http://user-ip-1:hunter2@proxy.test:8080");
        let health = ProxyHealth::new(p.clone());
        for shown in [
            format!("{p:?}"),
            format!("{health:?}"),
            p.endpoint(),
            serde_json::to_string(&health.snapshot()).unwrap(),
        ] {
            assert!(!shown.contains("hunter2"), "{shown}");
        }
    }

    #[tokio::test]
    async fn the_tunnel_names_the_target_and_authenticates() {
        let (port, served) =
            fake_proxy("HTTP/1.1 200 Connection established\r\n\r\n", b"hello").await;
        let (dialer, health, _) = dialer(proxy(&format!("http://user:pa:ss@127.0.0.1:{port}")));
        let mut stream = dialer.dial("web.whatsapp.com", 443).await.unwrap();
        assert_eq!(
            health.snapshot().state,
            ProxyState::Unknown,
            "an open tunnel alone proves nothing"
        );

        let mut got = [0; 5];
        stream.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hello", "tunnel bytes must not be swallowed");
        assert_eq!(health.snapshot().state, ProxyState::Up);

        let head = served.await.unwrap();
        assert!(head.starts_with("CONNECT web.whatsapp.com:443 HTTP/1.1\r\n"));
        assert!(head.contains("Proxy-Authorization: Basic dXNlcjpwYTpzcw==\r\n"));
    }

    #[tokio::test]
    async fn a_refused_connect_is_an_error_with_the_status() {
        for (response, expected) in [
            ("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n", "407"),
            ("HTTP/1.1 502 Bad Gateway\r\n\r\n", "502"),
            ("SSH-2.0-OpenSSH\r\n\r\n", "did not answer CONNECT"),
            ("HTTP/1.1 200", "closed the connection"),
        ] {
            let (port, _served) = fake_proxy(response, b"").await;
            let (dialer, health, _) = dialer(proxy(&format!("http://127.0.0.1:{port}")));
            assert!(dialer.dial("web.whatsapp.com", 443).await.is_err());
            let error = health.snapshot().last_error.unwrap();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn down_and_up_are_each_announced_once() {
        let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        let (dialer, health, seen) = dialer(proxy(&format!("http://127.0.0.1:{port}")));

        for attempt in 1..=FAILURES_BEFORE_DOWN + 2 {
            assert!(dialer.dial("web.whatsapp.com", 443).await.is_err());
            assert_eq!(health.is_down(), attempt >= FAILURES_BEFORE_DOWN);
        }
        assert_eq!(*seen.lock(), [ProxyTransition::Down]);
        assert!(health.snapshot().down_since.is_some());

        dialer.reporter.success();
        dialer.reporter.success();
        assert!(matches!(
            seen.lock().as_slice(),
            [ProxyTransition::Down, ProxyTransition::Up { .. }]
        ));
        assert_eq!(health.snapshot().consecutive_failures, 0);
    }

    #[tokio::test]
    async fn a_tunnel_that_never_carries_data_counts_as_a_failure() {
        let (port, _served) = fake_proxy("HTTP/1.1 200 OK\r\n\r\n", b"").await;
        let (dialer, health, _) = dialer(proxy(&format!("http://127.0.0.1:{port}")));
        drop(dialer.dial("web.whatsapp.com", 443).await.unwrap());
        assert_eq!(health.snapshot().consecutive_failures, 1);
    }

    #[tokio::test]
    async fn call_media_is_refused() {
        let relay = "127.0.0.1:3478".parse().unwrap();
        assert!(DirectMediaBlocked.dial(relay).await.is_err());
    }
}
