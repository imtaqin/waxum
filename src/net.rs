use whatsapp_rust_ureq_http_client::UreqHttpClient;

pub fn build_http_client() -> UreqHttpClient {
    match proxy_url() {
        Some(url) => match build_proxied_agent(&url) {
            Ok(agent) => {
                tracing::info!("HTTP client using the proxy from the environment");
                UreqHttpClient::with_agent(agent)
            }
            Err(e) => {
                tracing::warn!("Failed to configure proxy, falling back to direct: {}", e);
                UreqHttpClient::new()
            }
        },
        None => UreqHttpClient::new(),
    }
}

/// HTTP client for a session with its own proxy (see [`crate::proxy`]).
/// `WA_PROXY` and friends do not apply to it, and nothing it sends goes
/// out directly: a request the proxy cannot carry fails.
///
/// The limits are those of the library's own default client, connect
/// timeout included, so a dead proxy cannot hang a media call.
pub fn build_proxied_http_client(proxy: &crate::proxy::SessionProxy) -> UreqHttpClient {
    let config = ureq::Agent::config_builder()
        .proxy(Some(proxy.to_ureq()))
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .input_buffer_size(16 * 1024)
        .output_buffer_size(16 * 1024)
        .max_idle_connections(3)
        .max_idle_connections_per_host(2)
        .tls_config(UreqHttpClient::tls_config_builder().build())
        .build();
    UreqHttpClient::with_agent(config.into())
}

fn proxy_url() -> Option<String> {
    for key in [
        "WA_PROXY",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn build_proxied_agent(url: &str) -> anyhow::Result<ureq::Agent> {
    let proxy = ureq::Proxy::new(url)?;
    let config = ureq::config::Config::builder()
        .proxy(Some(proxy))
        .input_buffer_size(16 * 1024)
        .output_buffer_size(16 * 1024)
        .max_idle_connections(3)
        .max_idle_connections_per_host(2)
        .build();
    Ok(config.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use wacore::net::{HttpClient, HttpRequest};

    fn proxied(port: u16) -> UreqHttpClient {
        let url = format!("http://user:pass@127.0.0.1:{port}");
        build_proxied_http_client(&crate::proxy::SessionProxy::parse(&url).unwrap())
    }

    fn read_head(peer: &mut impl Read) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            peer.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    #[tokio::test]
    async fn media_calls_go_through_the_session_proxy() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let connect = read_head(&mut peer);
            peer.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            read_head(&mut peer);
            peer.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nmedia")
                .unwrap();
            connect
        });

        let request = HttpRequest::get("http://media.test/file");
        let response = proxied(port).execute(request).await.unwrap();
        assert_eq!(&response.body[..], b"media");
        let connect = proxy.join().unwrap();
        assert!(connect.starts_with("CONNECT media.test:80 "), "{connect}");
    }

    #[tokio::test]
    async fn a_media_call_never_goes_around_a_dead_proxy() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let url = format!("http://{}/file", target.local_addr().unwrap());
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);

        assert!(proxied(port).execute(HttpRequest::get(url)).await.is_err());
        assert!(
            target.accept().is_err(),
            "the target was contacted directly"
        );
    }
}
