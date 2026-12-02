//! HTTPS/WSS signaling surface.
//!
//! Only `/ws` is exposed on the public listener: there is no web admin panel or
//! HTTP management API. All administration happens locally via the `waystoned`
//! CLI and its private Unix control socket.
//!
//! `/ws` is authenticated by Ed25519 device signatures and guarded by per-IP
//! pre-auth rate limiting and pending-connection caps. Native clients send no
//! `Origin`; browser pages from foreign origins are refused up front.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{close_code, CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use waystone_proto::signal::{ClientMessage, ServerMessage};

use crate::hub::{Connection, ConnectionState, Hub, OUTBOX_CAPACITY};
use crate::ratelimit::{PendingGuard, RateLimiter, RejectReason};

/// Time a new socket has to authenticate (or pair, which extends it once).
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Interval between WebSocket pings, which also measure the RTT.
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
/// A socket that sent nothing (not even a pong) for this long is dropped.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// Largest signaling message accepted; SDP offers are a few KiB.
pub const MAX_MESSAGE_SIZE: usize = 64 * 1024;
/// A socket write that takes longer than this means the peer stopped reading.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// State shared with the signaling listener.
#[derive(Clone)]
pub struct AppState {
    pub hub: Hub,
    pub endpoint: String,
    pub limiter: RateLimiter,
}

/// Builds the signaling-only router served on `TCP 8443`.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws", get(signaling))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// True when a request may open `/ws` from a browser's point of view.
///
/// Without `Origin` the request did not come from a web page (native app),
/// unless `Sec-Fetch-Site` says otherwise. With `Origin`, it must match the
/// server's own host or configured public endpoint.
pub fn origin_allowed(headers: &HeaderMap, uri: &Uri, endpoint: &str) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            .is_none_or(|site| site == "same-origin" || site == "none");
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let authority = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| uri.authority().map(|authority| authority.as_str()));
    let matches = |host: &str| origin.eq_ignore_ascii_case(&format!("https://{host}"));
    authority.is_some_and(matches) || matches(endpoint)
}

/// Upgrades a connection to the WSS signaling channel.
async fn signaling(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    // Origin first, so a foreign page learns nothing beyond "forbidden".
    if !origin_allowed(&headers, &uri, &state.endpoint) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ip = peer_addr.ip();
    let pending_guard = match state.limiter.try_acquire_pending(ip) {
        Ok(guard) => guard,
        Err(RejectReason::Banned { retry_after_secs }) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, retry_after_secs.to_string())],
            )
                .into_response();
        }
        Err(RejectReason::TooManyPending) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "5".to_string())],
            )
                .into_response();
        }
    };
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let limiter = state.limiter.clone();
    upgrade
        .max_message_size(MAX_MESSAGE_SIZE)
        .max_frame_size(MAX_MESSAGE_SIZE)
        .on_upgrade(move |socket| handle_socket(socket, state.hub, limiter, ip, pending_guard))
}

async fn handle_socket(
    mut socket: WebSocket,
    hub: Hub,
    limiter: RateLimiter,
    ip: IpAddr,
    pending_guard: PendingGuard,
) {
    let (outbox, mut queue) = mpsc::channel::<ServerMessage>(OUTBOX_CAPACITY);
    let kick = CancellationToken::new();
    let connection_id = hub.connect(Connection {
        outbox,
        kick: kick.clone(),
    });
    let reason = run_socket(
        &mut socket,
        &hub,
        &limiter,
        ip,
        pending_guard,
        connection_id,
        &kick,
        &mut queue,
    )
    .await;
    hub.disconnect(connection_id);
    debug!("signaling connection {connection_id} ({ip}) closed: {reason}");
    let _ = tokio::time::timeout(
        SEND_TIMEOUT,
        socket.send(Message::Close(Some(CloseFrame {
            code: close_code::POLICY,
            reason: reason.into(),
        }))),
    )
    .await;
}

/// Drives one socket until it should close; returns the close reason.
#[allow(clippy::too_many_arguments)]
async fn run_socket(
    socket: &mut WebSocket,
    hub: &Hub,
    limiter: &RateLimiter,
    ip: IpAddr,
    pending_guard: PendingGuard,
    connection_id: u64,
    kick: &CancellationToken,
    queue: &mut mpsc::Receiver<ServerMessage>,
) -> &'static str {
    if send(socket, &hub.challenge(connection_id)).await.is_err() {
        return "send failed";
    }

    let auth_deadline = tokio::time::sleep(AUTH_TIMEOUT);
    tokio::pin!(auth_deadline);
    let mut pending_guard = Some(pending_guard);
    let mut authenticated = false;
    let mut extended = false;

    let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
    let mut last_received = Instant::now();
    let mut ping_sequence: u64 = 0;
    let mut outstanding: Option<(u64, Instant)> = None;

    loop {
        tokio::select! {
            _ = kick.cancelled() => {
                // Flush what the hub queued before kicking (e.g. AuthRejected).
                while let Ok(message) = queue.try_recv() {
                    if send(socket, &message).await.is_err() {
                        break;
                    }
                }
                return "closed by the server";
            }
            _ = &mut auth_deadline, if !authenticated => {
                match hub.connection_state(connection_id) {
                    ConnectionState::Authenticated => {
                        authenticated = true;
                        if let Some(guard) = pending_guard.take() {
                            guard.mark_authenticated();
                        }
                    }
                    ConnectionState::Pending { paired: true } if !extended => {
                        // Pairing succeeded; give the same socket time to log in.
                        extended = true;
                        auth_deadline.as_mut().reset(Instant::now() + AUTH_TIMEOUT);
                    }
                    _ => {
                        limiter.record_failure(ip);
                        let _ = send(socket, &ServerMessage::Error {
                            message: "authentication timed out".into(),
                        }).await;
                        return "authentication timed out";
                    }
                }
            }
            _ = ping.tick() => {
                if last_received.elapsed() > IDLE_TIMEOUT {
                    return "idle timeout";
                }
                ping_sequence += 1;
                outstanding = Some((ping_sequence, Instant::now()));
                let payload = ping_sequence.to_be_bytes().to_vec();
                if send_frame(socket, Message::Ping(payload.into())).await.is_err() {
                    return "send failed";
                }
            }
            incoming = socket.recv() => {
                last_received = Instant::now();
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let parsed = ClientMessage::from_json(&text);
                        let kind = parsed.as_ref().ok().map(|msg| match msg {
                            ClientMessage::PairRequest { .. } => HandshakeKind::Pair,
                            ClientMessage::Auth { .. } => HandshakeKind::Auth,
                            _ => HandshakeKind::Other,
                        });
                        let reply = match parsed {
                            Ok(message) => dispatch(hub, connection_id, message).await,
                            Err(error) => {
                                debug!("bad client message: {error}");
                                if !authenticated && limiter.record_failure(ip) {
                                    return "rate limited";
                                }
                                Some(format!("malformed message: {error}"))
                            }
                        };
                        if let Some(kind) = kind {
                            if !authenticated {
                                match (kind, hub.connection_state(connection_id)) {
                                    (HandshakeKind::Auth, ConnectionState::Authenticated) => {
                                        authenticated = true;
                                        if let Some(guard) = pending_guard.take() {
                                            guard.mark_authenticated();
                                        }
                                    }
                                    (HandshakeKind::Auth, _) => {
                                        limiter.record_failure(ip);
                                    }
                                    (
                                        HandshakeKind::Pair,
                                        ConnectionState::Pending { paired: true },
                                    ) => {}
                                    (HandshakeKind::Pair, _) => {
                                        if limiter.record_failure(ip) {
                                            // Flush PairRejected before closing.
                                            while let Ok(message) = queue.try_recv() {
                                                if send(socket, &message).await.is_err() {
                                                    break;
                                                }
                                            }
                                            return "rate limited";
                                        }
                                    }
                                    (HandshakeKind::Other, _) => {}
                                }
                            }
                        }
                        if let Some(message) = reply {
                            if send(socket, &ServerMessage::Error { message }).await.is_err() {
                                return "send failed";
                            }
                        }
                    }
                    Some(Ok(Message::Pong(payload))) => {
                        if let Some((sequence, sent_at)) = outstanding {
                            if payload.as_ref() == sequence.to_be_bytes() {
                                outstanding = None;
                                hub.record_rtt(connection_id, sent_at.elapsed());
                            }
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        if !authenticated && limiter.record_failure(ip) {
                            return "rate limited";
                        }
                        let _ = send(socket, &ServerMessage::Error {
                            message: "binary frames are not supported".into(),
                        }).await;
                    }
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(_))) | None => return "closed by the peer",
                    Some(Err(error)) => {
                        debug!("socket error: {error}");
                        return "socket error";
                    }
                }
            }
            outgoing = queue.recv() => {
                let Some(message) = outgoing else {
                    return "hub dropped the connection";
                };
                if send(socket, &message).await.is_err() {
                    return "send failed";
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum HandshakeKind {
    Pair,
    Auth,
    Other,
}

/// Runs one client message through the hub; returns an error text for the client.
async fn dispatch(hub: &Hub, connection_id: u64, message: ClientMessage) -> Option<String> {
    // Pairing and authentication touch SQLite; keep them off the async workers.
    let touches_disk = matches!(
        message,
        ClientMessage::PairRequest { .. } | ClientMessage::Auth { .. }
    );
    let result = if touches_disk {
        let hub = hub.clone();
        tokio::task::spawn_blocking(move || hub.handle(connection_id, message))
            .await
            .unwrap_or_else(|error| Err(anyhow::anyhow!("hub task failed: {error}")))
    } else {
        hub.handle(connection_id, message)
    };
    result.err().map(|error| {
        warn!("hub error on connection {connection_id}: {error:#}");
        "internal server error".to_string()
    })
}

async fn send(socket: &mut WebSocket, message: &ServerMessage) -> Result<(), ()> {
    send_frame(socket, Message::Text(message.to_json().into())).await
}

async fn send_frame(socket: &mut WebSocket, frame: Message) -> Result<(), ()> {
    match tokio::time::timeout(SEND_TIMEOUT, socket.send(frame)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn origin_must_be_the_servers_own() {
        let uri: Uri = "/ws".parse().unwrap();
        let endpoint = "192.168.1.10:8443";
        // Native clients send no Origin.
        assert!(origin_allowed(&headers(&[]), &uri, endpoint));
        // Same origin as the Host header, or the advertised endpoint.
        assert!(origin_allowed(
            &headers(&[("origin", "https://nas.lan:8443"), ("host", "nas.lan:8443")]),
            &uri,
            endpoint
        ));
        assert!(origin_allowed(
            &headers(&[("origin", "https://192.168.1.10:8443"), ("host", "other")]),
            &uri,
            endpoint
        ));
        // Any other https page is refused, as are http and opaque origins.
        for origin in [
            "https://evil.example",
            "http://nas.lan:8443",
            "null",
            "https://nas.lan:8443.evil.example",
        ] {
            assert!(
                !origin_allowed(
                    &headers(&[("origin", origin), ("host", "nas.lan:8443")]),
                    &uri,
                    endpoint
                ),
                "{origin} must be refused"
            );
        }
        // A cross-site fetch that stripped Origin is still refused.
        assert!(!origin_allowed(
            &headers(&[("sec-fetch-site", "cross-site")]),
            &uri,
            endpoint
        ));
    }
}
