//! TCP port forwarding multiplexed over the reliable `tunnel` WebRTC data channel.
//!
//! * [`TunnelHost`] runs on the controlled machine (`waystone-host`) and dials
//!   `127.0.0.1:<remote_port>` for each stream opened by the controller.
//! * [`TunnelClient`] runs on the controller (`client-desktop` or CLI) and
//!   listens on `127.0.0.1:<local_port>`, forwarding every accepted TCP
//!   connection through [`Engine::send_tunnel`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use waystone_proto::tunnel::{TunnelFrame, MAX_TUNNEL_CHUNK};

use crate::engine::Engine;

const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Snapshot of one active port-forwarding rule on the controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardStatus {
    pub local_port: u16,
    pub remote_port: u16,
    pub active_connections: usize,
}

// MARK: Host side

/// Handles incoming `tunnel` data-channel frames on the host and proxies them
/// to local TCP services on `127.0.0.1`.
#[derive(Clone)]
pub struct TunnelHost {
    engine: Engine,
    streams: Arc<Mutex<HashMap<u32, mpsc::UnboundedSender<Vec<u8>>>>>,
}

impl TunnelHost {
    pub fn new(engine: Engine) -> Self {
        TunnelHost {
            engine,
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Processes one binary message received from `Event::TunnelData`.
    pub fn handle_frame(&self, bytes: &[u8]) {
        let frame = match TunnelFrame::decode(bytes) {
            Ok(frame) => frame,
            Err(error) => {
                warn!("ignoring malformed tunnel frame: {error:#}");
                return;
            }
        };
        match frame {
            TunnelFrame::Open { stream_id, port } => self.open_stream(stream_id, port),
            TunnelFrame::Data { stream_id, data } => {
                let sender = self
                    .streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&stream_id)
                    .cloned();
                if let Some(tx) = sender {
                    let _ = tx.send(data);
                }
            }
            TunnelFrame::Close { stream_id } => {
                self.streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&stream_id);
            }
            TunnelFrame::OpenOk { .. } | TunnelFrame::OpenErr { .. } => {}
        }
    }

    /// Closes all active forwarded TCP connections.
    pub fn shutdown(&self) {
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn open_stream(&self, stream_id: u32, port: u16) {
        let engine = self.engine.clone();
        let streams = self.streams.clone();
        tokio::spawn(async move {
            let addr: SocketAddr = ([127, 0, 0, 1], port).into();
            let stream = match tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    debug!("tunnel stream {stream_id} connect to {addr} failed: {error}");
                    engine.send_tunnel(
                        TunnelFrame::OpenErr {
                            stream_id,
                            message: error.to_string(),
                        }
                        .encode(),
                    );
                    return;
                }
                Err(_) => {
                    engine.send_tunnel(
                        TunnelFrame::OpenErr {
                            stream_id,
                            message: format!("timed out connecting to {addr}"),
                        }
                        .encode(),
                    );
                    return;
                }
            };
            let _ = stream.set_nodelay(true);
            let (mut tcp_read, mut tcp_write) = stream.into_split();
            let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
            streams
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(stream_id, tx);
            engine.send_tunnel(TunnelFrame::OpenOk { stream_id }.encode());

            let write_task = tokio::spawn(async move {
                while let Some(chunk) = rx.recv().await {
                    if tcp_write.write_all(&chunk).await.is_err() {
                        break;
                    }
                }
                let _ = tcp_write.shutdown().await;
            });

            let mut buf = vec![0u8; MAX_TUNNEL_CHUNK];
            loop {
                match tcp_read.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        engine.send_tunnel(
                            TunnelFrame::Data {
                                stream_id,
                                data: buf[..n].to_vec(),
                            }
                            .encode(),
                        );
                    }
                    Err(_) => break,
                }
            }

            streams
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&stream_id);
            write_task.abort();
            engine.send_tunnel(TunnelFrame::Close { stream_id }.encode());
        });
    }
}

// MARK: Controller side

struct ClientStream {
    open_reply: Option<oneshot::Sender<Result<()>>>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
}

struct ForwardEntry {
    local_port: u16,
    remote_port: u16,
    active_connections: Arc<AtomicUsize>,
    accept_task: JoinHandle<()>,
}

/// Manages local TCP listeners on the controller and multiplexes accepted
/// connections over the `tunnel` WebRTC data channel.
#[derive(Clone)]
pub struct TunnelClient {
    engine: Engine,
    next_stream_id: Arc<AtomicU32>,
    streams: Arc<Mutex<HashMap<u32, ClientStream>>>,
    forwards: Arc<Mutex<HashMap<u16, ForwardEntry>>>,
}

impl TunnelClient {
    pub fn new(engine: Engine) -> Self {
        TunnelClient {
            engine,
            next_stream_id: Arc::new(AtomicU32::new(1)),
            streams: Arc::new(Mutex::new(HashMap::new())),
            forwards: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Starts listening on `127.0.0.1:<local_port>` and forwarding connections
    /// to `127.0.0.1:<remote_port>` on the remote host. Pass `local_port = 0`
    /// to bind an ephemeral port; returns the bound local port.
    pub async fn add_forward(&self, local_port: u16, remote_port: u16) -> Result<u16> {
        if remote_port == 0 {
            return Err(anyhow!("remote port must be between 1 and 65535"));
        }
        if local_port != 0
            && self
                .forwards
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&local_port)
        {
            return Err(anyhow!("local port {local_port} is already forwarded"));
        }

        let listener = TcpListener::bind(("127.0.0.1", local_port))
            .await
            .with_context(|| format!("binding 127.0.0.1:{local_port}"))?;
        let bound_port = listener.local_addr()?.port();
        info!("port forward ready: 127.0.0.1:{bound_port} -> remote 127.0.0.1:{remote_port}");

        let active_connections = Arc::new(AtomicUsize::new(0));
        let engine = self.engine.clone();
        let next_stream_id = self.next_stream_id.clone();
        let streams = self.streams.clone();
        let conn_counter = active_connections.clone();

        let accept_task = tokio::spawn(async move {
            loop {
                let Ok((socket, _peer)) = listener.accept().await else {
                    break;
                };
                let _ = socket.set_nodelay(true);
                let stream_id = next_stream_id.fetch_add(1, Ordering::Relaxed);
                let engine = engine.clone();
                let streams = streams.clone();
                let counter = conn_counter.clone();
                tokio::spawn(async move {
                    run_client_stream(stream_id, remote_port, socket, engine, streams, counter)
                        .await;
                });
            }
        });

        self.forwards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                bound_port,
                ForwardEntry {
                    local_port: bound_port,
                    remote_port,
                    active_connections,
                    accept_task,
                },
            );
        Ok(bound_port)
    }

    /// Stops listening on `local_port`.
    pub fn remove_forward(&self, local_port: u16) -> bool {
        if let Some(entry) = self
            .forwards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&local_port)
        {
            entry.accept_task.abort();
            info!("port forward stopped: 127.0.0.1:{local_port}");
            true
        } else {
            false
        }
    }

    /// Returns a sorted snapshot of all active port-forwarding rules.
    pub fn list_forwards(&self) -> Vec<ForwardStatus> {
        let mut list: Vec<ForwardStatus> = self
            .forwards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|entry| ForwardStatus {
                local_port: entry.local_port,
                remote_port: entry.remote_port,
                active_connections: entry.active_connections.load(Ordering::Relaxed),
            })
            .collect();
        list.sort_by_key(|item| item.local_port);
        list
    }

    /// Processes one binary message received from `Event::TunnelData`.
    pub fn handle_frame(&self, bytes: &[u8]) {
        let frame = match TunnelFrame::decode(bytes) {
            Ok(frame) => frame,
            Err(error) => {
                warn!("ignoring malformed tunnel frame: {error:#}");
                return;
            }
        };
        match frame {
            TunnelFrame::OpenOk { stream_id } => {
                if let Some(stream) = self
                    .streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&stream_id)
                {
                    if let Some(reply) = stream.open_reply.take() {
                        let _ = reply.send(Ok(()));
                    }
                }
            }
            TunnelFrame::OpenErr { stream_id, message } => {
                if let Some(mut stream) = self
                    .streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&stream_id)
                {
                    if let Some(reply) = stream.open_reply.take() {
                        let _ = reply.send(Err(anyhow!("{message}")));
                    }
                }
            }
            TunnelFrame::Data { stream_id, data } => {
                let sender = self
                    .streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&stream_id)
                    .map(|s| s.tx.clone());
                if let Some(tx) = sender {
                    let _ = tx.send(data);
                }
            }
            TunnelFrame::Close { stream_id } => {
                self.streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&stream_id);
            }
            TunnelFrame::Open { .. } => {}
        }
    }

    /// Stops every listener and drops every active tunnel stream.
    pub fn shutdown(&self) {
        let entries: Vec<ForwardEntry> = self
            .forwards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in entries {
            entry.accept_task.abort();
        }
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

async fn run_client_stream(
    stream_id: u32,
    remote_port: u16,
    socket: TcpStream,
    engine: Engine,
    streams: Arc<Mutex<HashMap<u32, ClientStream>>>,
    counter: Arc<AtomicUsize>,
) {
    let (open_tx, open_rx) = oneshot::channel();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    streams.lock().unwrap_or_else(|e| e.into_inner()).insert(
        stream_id,
        ClientStream {
            open_reply: Some(open_tx),
            tx,
        },
    );
    engine.send_tunnel(
        TunnelFrame::Open {
            stream_id,
            port: remote_port,
        }
        .encode(),
    );

    match tokio::time::timeout(OPEN_TIMEOUT, open_rx).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(error))) => {
            debug!("remote rejected tunnel stream {stream_id} (port {remote_port}): {error}");
            streams
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&stream_id);
            return;
        }
        _ => {
            debug!("tunnel stream {stream_id} open timed out");
            streams
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&stream_id);
            engine.send_tunnel(TunnelFrame::Close { stream_id }.encode());
            return;
        }
    }

    counter.fetch_add(1, Ordering::Relaxed);
    let (mut tcp_read, mut tcp_write) = socket.into_split();

    let write_task = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if tcp_write.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = tcp_write.shutdown().await;
    });

    let mut buf = vec![0u8; MAX_TUNNEL_CHUNK];
    loop {
        match tcp_read.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                engine.send_tunnel(
                    TunnelFrame::Data {
                        stream_id,
                        data: buf[..n].to_vec(),
                    }
                    .encode(),
                );
            }
            Err(_) => break,
        }
    }

    streams
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&stream_id);
    write_task.abort();
    engine.send_tunnel(TunnelFrame::Close { stream_id }.encode());
    counter.fetch_sub(1, Ordering::Relaxed);
}
