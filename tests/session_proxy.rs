//! Per-session proxy: the setting, and what a client does with it.
//!
//! Unlike the other contract tests, some of these do start a client. They
//! point it at a proxy on localhost that answers CONNECT itself, so
//! nothing reaches WhatsApp and every connection the client opens for its
//! socket is one the test can see.
mod common;

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{call, req_delete, req_get, req_json, Harness, TEST_TOKEN};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use waxum::api::shared::sessions::handlers::run_reconnect_watchdog;
use waxum::api::shared::sessions::models::SessionStatus;

const PASSWORD: &str = "hunter2";

fn path(id: &str) -> String {
    format!("/api/v1/sessions/{id}/settings/proxy")
}

/// A proxy that records the head of every request and answers each with
/// the current status. It never opens a tunnel.
struct FakeProxy {
    port: u16,
    status: Arc<AtomicU16>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl FakeProxy {
    async fn start(status: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Self {
            port: listener.local_addr().unwrap().port(),
            status: Arc::new(AtomicU16::new(status)),
            heads: Arc::default(),
        };
        let (status, heads) = (proxy.status.clone(), proxy.heads.clone());
        tokio::spawn(async move {
            while let Ok((mut peer, _)) = listener.accept().await {
                let (status, heads) = (status.clone(), heads.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match peer.read_u8().await {
                            Ok(byte) => head.push(byte),
                            Err(_) => return,
                        }
                    }
                    heads.lock().push(String::from_utf8_lossy(&head).into());
                    let status = status.load(Ordering::Relaxed);
                    let answer = format!("HTTP/1.1 {status} Test\r\n\r\n");
                    let _ = peer.write_all(answer.as_bytes()).await;
                    if status == 200 {
                        let _ = peer.write_all(b"not a TLS server").await;
                    }
                });
            }
        });
        proxy
    }

    fn url(&self) -> String {
        format!("http://user-ip-1:{PASSWORD}@127.0.0.1:{}", self.port)
    }

    fn masked(&self) -> String {
        format!("http://user-ip-1:***@127.0.0.1:{}", self.port)
    }

    /// How many requests arrived so far.
    fn seen(&self) -> usize {
        self.heads.lock().len()
    }
}

async fn create(h: &Harness, body: Value) -> (StatusCode, Value) {
    call(
        &h.app,
        req_json(Method::POST, "/api/v1/sessions", Some(TEST_TOKEN), body),
    )
    .await
}

async fn put(h: &Harness, id: &str, url: &str) -> (StatusCode, Value) {
    call(
        &h.app,
        req_json(
            Method::PUT,
            &path(id),
            Some(TEST_TOKEN),
            json!({"url": url}),
        ),
    )
    .await
}

async fn status(h: &Harness, id: &str) -> Value {
    let route = format!("/api/v1/sessions/{id}/status");
    call(&h.app, req_get(&route, Some(TEST_TOKEN))).await.1
}

async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// A row with no client, so a test can use the setting on its own.
async fn dormant_session(h: &Harness, id: &str) {
    h.state
        .session_manager()
        .create_session(id, None, h._tmp.path().to_str().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_setting_is_validated_masked_and_removable() {
    let h = Harness::new().await;
    dormant_session(&h, "px-1").await;

    let (code, body) = call(&h.app, req_get(&path("px-1"), Some(TEST_TOKEN))).await;
    assert_eq!(code, StatusCode::OK);
    assert!(body["proxy"].is_null(), "no proxy by default: {body}");

    for bad in [
        "nonsense",
        "http://host-without-port",
        "socks5://u:hunter2@h:1",
    ] {
        let (code, body) = put(&h, "px-1", bad).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{bad}");
        assert!(!body.to_string().contains(PASSWORD), "{body}");
    }

    let url = format!("http://user:{PASSWORD}@203.0.113.10:8080");
    let (code, body) = put(&h, "px-1", &url).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["proxy"]["url"], "http://user:***@203.0.113.10:8080");
    assert_eq!(body["proxy"]["state"], "unknown");
    let stored = h.state.session_manager().get_proxy_url("px-1").await;
    assert_eq!(stored.unwrap(), Some(url));
    for route in ["", "/status", "/settings/proxy"] {
        let route = format!("/api/v1/sessions/px-1{route}");
        let (_, body) = call(&h.app, req_get(&route, Some(TEST_TOKEN))).await;
        assert!(!body.to_string().contains(PASSWORD), "{route}: {body}");
    }

    let (code, body) = call(&h.app, req_delete(&path("px-1"), Some(TEST_TOKEN))).await;
    assert_eq!(code, StatusCode::OK);
    assert!(body["proxy"].is_null());

    let (code, _) = put(&h, "nope", "http://203.0.113.10:8080").await;
    assert_eq!(code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_scoped_token_cannot_choose_a_proxy() {
    let h = Harness::new().await;
    dormant_session(&h, "px-2").await;
    let (code, minted) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/tokens",
            Some(TEST_TOKEN),
            json!({"session_ids": ["px-2"]}),
        ),
    )
    .await;
    assert!(code.is_success(), "{minted}");
    let token = minted["token"].as_str().unwrap();

    let (code, _) = call(&h.app, req_get(&path("px-2"), Some(token))).await;
    assert_eq!(code, StatusCode::OK, "reading it is fine");
    let body = json!({"url": "http://127.0.0.1:22"});
    let (code, _) = call(
        &h.app,
        req_json(Method::PUT, &path("px-2"), Some(token), body),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN);
    let (code, _) = call(&h.app, req_delete(&path("px-2"), Some(token))).await;
    assert_eq!(code, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_dead_proxy_is_retried_reported_and_never_bypassed() {
    let h = Harness::new().await;
    let proxy = FakeProxy::start(407).await;
    dormant_session(&h, "px-3").await;
    let runtime = h.state.get_or_create_session("px-3", "unused");
    let mut events = runtime.subscribe_events();
    h.state
        .session_manager()
        .set_proxy_url("px-3", Some(&proxy.url()))
        .await
        .unwrap();
    let route = "/api/v1/sessions/px-3/connect";
    let (code, _) = call(
        &h.app,
        req_json(Method::POST, route, Some(TEST_TOKEN), json!({})),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    eventually("the proxy to be reported down", async || {
        status(&h, "px-3").await["proxy"]["state"] == "down"
    })
    .await;
    let body = status(&h, "px-3").await;
    assert_eq!(body["proxy"]["url"], proxy.masked());
    assert!(body["proxy"]["consecutive_failures"].as_u64() >= Some(3));
    assert!(body["proxy"]["last_error"]
        .as_str()
        .unwrap()
        .contains("407"));
    assert!(body["proxy"]["down_since"].is_i64());
    assert_eq!(body["socket_alive"], false);
    assert_eq!(body["diagnostics"]["client_frames_received"], 0);

    let connects = proxy.heads.lock().clone();
    assert!(connects
        .iter()
        .any(|head| head.starts_with("CONNECT web.whatsapp.com:443 ")));
    assert!(connects
        .iter()
        .all(|head| head.to_lowercase().contains("proxy-authorization: basic ")));

    proxy.status.store(200, Ordering::Relaxed);
    eventually("the proxy to be reported up", async || {
        status(&h, "px-3").await["proxy"]["state"] == "up"
    })
    .await;

    let mut announced = Vec::new();
    while let Ok(Ok(event)) = tokio::time::timeout(Duration::from_secs(1), events.recv()).await {
        assert!(!event.contains(PASSWORD), "{event}");
        let event: Value = serde_json::from_str(&event).unwrap();
        let name = event["event"].as_str().unwrap().to_string();
        if name.starts_with("proxy_") {
            assert_eq!(event["session_id"], "px-3");
            assert_eq!(event["data"]["url"], proxy.masked());
            announced.push(name);
        }
    }
    assert_eq!(announced, ["proxy_down", "proxy_up"]);
}

/// The working case end to end: a real tunnel, the library's own WebSocket
/// upgrade over it, and data both ways.
#[tokio::test]
async fn a_websocket_works_through_the_tunnel() {
    use axum::extract::ws::WebSocketUpgrade;
    use wacore::net::{TransportEvent, TransportFactory};
    use waxum::api::shared::sessions::models::ProxyState;
    use waxum::proxy::{ProxyDialer, ProxyHealth, SessionProxy};
    use whatsapp_rust_tokio_transport::TokioWebSocketTransportFactory;

    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_addr = server.local_addr().unwrap();
    let echo = axum::routing::get(|ws: WebSocketUpgrade| async {
        ws.on_upgrade(|mut socket| async move {
            while let Some(Ok(message)) = socket.recv().await {
                let _ = socket.send(message).await;
            }
        })
    });
    let app = axum::Router::new().route("/ws/chat", echo);
    tokio::spawn(async move { axum::serve(server, app).await });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut peer, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(peer.read_u8().await.unwrap());
        }
        assert!(head.starts_with(b"CONNECT whatsapp.test:80 "));
        let mut upstream = tokio::net::TcpStream::connect(server_addr).await.unwrap();
        peer.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut peer, &mut upstream).await;
    });

    let proxy = SessionProxy::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let health = Arc::new(ProxyHealth::new(proxy));
    let (transport, events) = TokioWebSocketTransportFactory::new()
        .with_url("ws://whatsapp.test/ws/chat")
        .with_dialer(ProxyDialer::new(health.clone(), Arc::new(|_| {})))
        .create_transport()
        .await
        .unwrap();
    assert_eq!(health.snapshot().state, ProxyState::Up);

    transport.send("ping".into()).await.unwrap();
    let echoed = async {
        loop {
            if let TransportEvent::DataReceived(data) = events.recv().await.unwrap() {
                break data;
            }
        }
    };
    let echoed = tokio::time::timeout(Duration::from_secs(5), echoed).await;
    assert_eq!(&echoed.unwrap()[..], b"ping");
}

#[tokio::test]
async fn changing_the_proxy_moves_a_running_client() {
    let h = Harness::new().await;
    let (first, second) = (FakeProxy::start(502).await, FakeProxy::start(502).await);
    let (code, body) = create(&h, json!({"id": "px-4", "proxy": first.url()})).await;
    assert!(code.is_success(), "{body}");
    assert!(!body.to_string().contains(PASSWORD));
    eventually("a connect through the first proxy", async || {
        first.seen() > 0
    })
    .await;
    assert_eq!(second.seen(), 0);

    let (code, body) = put(&h, "px-4", &second.url()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["proxy"]["url"], second.masked());
    let settled = first.seen();
    eventually("connects through the second proxy", async || {
        second.seen() >= 4
    })
    .await;
    assert_eq!(first.seen(), settled, "the old proxy is no longer used");
}

/// A rebuild cannot fix a dead proxy, and it would start the client's
/// growing retry delay over.
#[tokio::test]
async fn the_watchdog_leaves_a_session_with_a_dead_proxy_alone() {
    unsafe {
        std::env::set_var("RECONNECT_WATCHDOG_POLL_MS", "50");
        std::env::set_var("RECONNECT_MAX_ATTEMPTS", "1");
    }
    let h = Harness::new().await;
    let proxy = FakeProxy::start(502).await;
    let (code, _) = create(&h, json!({"id": "px-8", "proxy": proxy.url()})).await;
    assert!(code.is_success());
    let runtime = h.state.get_session("px-8").unwrap();
    eventually("the proxy to be down", async || {
        runtime
            .proxy_health()
            .is_some_and(|health| health.is_down())
    })
    .await;

    let client = runtime.get_client().unwrap();
    runtime.set_status(SessionStatus::Connecting);
    let watchdog = tokio::spawn(run_reconnect_watchdog(h.state.clone()));
    tokio::time::sleep(Duration::from_secs(1)).await;
    watchdog.abort();
    let current = runtime.get_client().expect("the client is still there");
    assert!(Arc::ptr_eq(&client, &current), "the client was rebuilt");
}

#[tokio::test]
async fn reuse_does_not_silently_keep_a_different_proxy() {
    let h = Harness::new().await;
    dormant_session(&h, "px-5").await;
    let body = json!({"id": "px-5", "reuse": true, "proxy": "http://127.0.0.1:9"});
    let (code, body) = create(&h, body).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn calls_are_refused_on_a_session_with_a_proxy() {
    let h = Harness::new().await;
    let proxy = FakeProxy::start(502).await;
    let (code, _) = create(&h, json!({"id": "px-6", "proxy": proxy.url()})).await;
    assert!(code.is_success());
    eventually("a connect through the proxy", async || proxy.seen() > 0).await;

    let (code, body) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions/px-6/calls/ring",
            Some(TEST_TOKEN),
            json!({"to": "628111111111"}),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn an_unreadable_proxy_stops_the_session_instead_of_going_direct() {
    let h = Harness::new().await;
    dormant_session(&h, "px-7").await;
    h.state
        .session_manager()
        .set_proxy_url("px-7", Some("garbage from another version"))
        .await
        .unwrap();
    let route = "/api/v1/sessions/px-7/connect";
    let (code, _) = call(
        &h.app,
        req_json(Method::POST, route, Some(TEST_TOKEN), json!({})),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let runtime = h.state.get_session("px-7").unwrap();
    eventually("the connect to be refused", async || {
        runtime.get_pair_state().last_error.is_some()
    })
    .await;
    assert!(runtime.get_client().is_none());
}
