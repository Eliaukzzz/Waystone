//! Background signaling pool manager and active controller WebRTC session.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use waystone_proto::device::{DeviceId, VideoCodec, Viewport};
use waystone_proto::identity::Challenge;
use waystone_proto::pairing::PairingUri;
use waystone_proto::signal::{
    ByeReason, ClientMessage, PeerState, RtcSignal, ServerMessage, SessionControl, TurnCredentials,
};
use waystone_proto::PROTOCOL_VERSION;
use waystone_rtc::engine::{sink, Engine, EngineConfig, Event, Role, SessionOptions, TurnConfig};
use waystone_rtc::tunnel::{ForwardStatus, TunnelClient};

use crate::config::{
    current_platform, default_device_name, state_dir, DesktopConfig, DeviceKey, SavedForwardRule,
};
use crate::signal::Signal;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolStatus {
    Unpaired,
    Connecting,
    Online,
    Offline { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub peer_platform: String,
    pub headless: bool,
    pub codec: String,
    pub status: String, // "connecting" | "connected" | "reconnecting"
    pub relayed: bool,
    pub rtt_ms: Option<u32>,
    pub tunnel_ready: bool,
    pub forwards: Vec<ForwardStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub paired: bool,
    pub device_id: Option<String>,
    pub device_name: String,
    pub platform: String,
    pub endpoint: Option<String>,
    pub pool_status: PoolStatus,
    pub peers: Vec<PeerState>,
    pub session: Option<SessionSnapshot>,
    pub saved_forwards: std::collections::HashMap<String, Vec<SavedForwardRule>>,
    pub last_error: Option<String>,
}

pub enum ControllerCmd {
    Reload,
    StartSession {
        target: DeviceId,
        headless: bool,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        audio: bool,
        video_channel: Channel<InvokeResponseBody>,
    },
    Disconnect {
        lock_screen: bool,
    },
    SendControl(SessionControl),
    AddForward {
        local_port: u16,
        remote_port: u16,
        reply: oneshot::Sender<Result<u16>>,
    },
    RemoveForward {
        local_port: u16,
    },
}

#[derive(Clone)]
pub struct ControllerHandle {
    pub tx: mpsc::UnboundedSender<ControllerCmd>,
    pub snapshot: Arc<Mutex<AppSnapshot>>,
    pub active_engine: Arc<Mutex<Option<Engine>>>,
    pub dir: PathBuf,
}

impl ControllerHandle {
    pub fn start(app: AppHandle) -> Self {
        let dir = state_dir();
        let cfg = DesktopConfig::load(&dir.join("config.json")).ok();
        let device_id = DeviceKey::load_or_create(&dir.join("device.key"))
            .ok()
            .map(|k| k.device_id().to_string());
        let initial = AppSnapshot {
            paired: cfg.is_some(),
            device_id,
            device_name: cfg
                .as_ref()
                .map(|c| c.name.clone())
                .unwrap_or_else(default_device_name),
            platform: current_platform().label().to_string(),
            endpoint: cfg.as_ref().map(|c| c.endpoint.clone()),
            pool_status: if cfg.is_some() {
                PoolStatus::Connecting
            } else {
                PoolStatus::Unpaired
            },
            peers: Vec::new(),
            session: None,
            saved_forwards: cfg.map(|c| c.forwards).unwrap_or_default(),
            last_error: None,
        };
        let snapshot = Arc::new(Mutex::new(initial));
        let active_engine = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::unbounded_channel();

        let handle = ControllerHandle {
            tx,
            snapshot: snapshot.clone(),
            active_engine: active_engine.clone(),
            dir: dir.clone(),
        };

        tauri::async_runtime::spawn(pool_loop(app, dir, rx, snapshot, active_engine));
        handle
    }

    pub fn snapshot(&self) -> AppSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn pair(&self, uri_str: &str, name: Option<String>) -> Result<AppSnapshot> {
        let uri: PairingUri = uri_str.parse().context("parsing pairing link")?;
        let key = DeviceKey::load_or_create(&self.dir.join("device.key"))?;
        let display_name = name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(default_device_name);

        let mut signal = Signal::connect(&uri.endpoint, &uri.fingerprint).await?;
        let _challenge = expect_challenge(&mut signal).await?;
        signal
            .send(&ClientMessage::PairRequest {
                token: uri.token.clone(),
                device: key.device_info(display_name.clone()),
            })
            .await?;

        match signal.next().await? {
            Some(ServerMessage::PairAccepted { .. }) => {}
            Some(ServerMessage::PairRejected { reason }) => bail!("pairing rejected: {reason}"),
            Some(other) => bail!("unexpected server response: {other:?}"),
            None => bail!("server closed connection during pairing"),
        }

        let existing_forwards = DesktopConfig::load(&self.dir.join("config.json"))
            .map(|c| c.forwards)
            .unwrap_or_default();
        let config = DesktopConfig {
            endpoint: uri.endpoint,
            turn: uri.turn,
            fingerprint: uri.fingerprint,
            name: display_name.clone(),
            forwards: existing_forwards.clone(),
        };
        config.save(&self.dir.join("config.json"))?;

        {
            let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snap.paired = true;
            snap.device_id = Some(key.device_id().to_string());
            snap.device_name = display_name;
            snap.endpoint = Some(config.endpoint.clone());
            snap.pool_status = PoolStatus::Connecting;
            snap.saved_forwards = existing_forwards;
            snap.last_error = None;
        }
        let _ = self.tx.send(ControllerCmd::Reload);
        Ok(self.snapshot())
    }

    pub fn save_forward_rules(
        &self,
        peer_id: &str,
        rules: Vec<SavedForwardRule>,
    ) -> Result<AppSnapshot> {
        let path = self.dir.join("config.json");
        let mut config = DesktopConfig::load(&path).context("not paired yet")?;
        config.forwards.insert(peer_id.to_string(), rules.clone());
        config.save(&path)?;
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snap.saved_forwards.insert(peer_id.to_string(), rules);
        Ok(snap.clone())
    }

    pub fn unpair(&self) -> Result<AppSnapshot> {
        let _ = std::fs::remove_file(self.dir.join("config.json"));
        let _ = self
            .tx
            .send(ControllerCmd::Disconnect { lock_screen: false });
        let _ = self.tx.send(ControllerCmd::Reload);
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snap.paired = false;
        snap.endpoint = None;
        snap.pool_status = PoolStatus::Unpaired;
        snap.peers.clear();
        snap.session = None;
        snap.last_error = None;
        Ok(snap.clone())
    }
}

struct PendingStart {
    video_channel: Channel<InvokeResponseBody>,
    headless: bool,
    width: u32,
    height: u32,
    fps: u32,
    audio: bool,
}

struct ActiveSession {
    session_id: String,
    peer_id: String,
    engine: Engine,
    tunnel: TunnelClient,
    events: mpsc::UnboundedReceiver<Event>,
    video_channel: Channel<InvokeResponseBody>,
    tunnel_opened: bool,
}

async fn pool_loop(
    app: AppHandle,
    dir: PathBuf,
    mut rx: mpsc::UnboundedReceiver<ControllerCmd>,
    snapshot: Arc<Mutex<AppSnapshot>>,
    active_engine: Arc<Mutex<Option<Engine>>>,
) {
    let mut backoff = Duration::from_secs(1);

    loop {
        let Ok(config) = DesktopConfig::load(&dir.join("config.json")) else {
            update_snapshot(&app, &snapshot, |s| {
                s.paired = false;
                s.pool_status = PoolStatus::Unpaired;
                s.peers.clear();
                s.session = None;
            });
            match rx.recv().await {
                Some(_) => continue,
                None => return,
            }
        };
        let Ok(key) = DeviceKey::load_or_create(&dir.join("device.key")) else {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        };

        update_snapshot(&app, &snapshot, |s| {
            s.paired = true;
            s.device_id = Some(key.device_id().to_string());
            s.device_name = config.name.clone();
            s.endpoint = Some(config.endpoint.clone());
            s.pool_status = PoolStatus::Connecting;
        });

        let mut signal = match connect_and_auth(&config, &key).await {
            Ok((sig, peers, turn)) => {
                backoff = Duration::from_secs(1);
                update_snapshot(&app, &snapshot, |s| {
                    s.pool_status = PoolStatus::Online;
                    s.peers = peers;
                    s.last_error = None;
                });
                (sig, turn)
            }
            Err(error) => {
                warn!("signaling connect failed: {error:#}");
                update_snapshot(&app, &snapshot, |s| {
                    s.pool_status = PoolStatus::Offline {
                        reason: format!("{error:#}"),
                    };
                });
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    cmd = rx.recv() => {
                        if cmd.is_none() { return; }
                    }
                }
                backoff = (backoff * 2).min(Duration::from_secs(10));
                continue;
            }
        };

        let mut pending: Option<PendingStart> = None;
        let mut active: Option<ActiveSession> = None;
        let mut forward_tick = tokio::time::interval(Duration::from_secs(1));

        loop {
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(ControllerCmd::Reload) => {
                        teardown_session(&app, &snapshot, &active_engine, &mut active, Some(&mut signal.0), ByeReason::UserHangup).await;
                        break;
                    }
                    Some(ControllerCmd::StartSession {
                        target,
                        headless,
                        codec,
                        width,
                        height,
                        fps,
                        audio,
                        video_channel,
                    }) => {
                        teardown_session(&app, &snapshot, &active_engine, &mut active, Some(&mut signal.0), ByeReason::UserHangup).await;
                        pending = Some(PendingStart {
                            video_channel,
                            headless,
                            width,
                            height,
                            fps,
                            audio,
                        });
                        update_snapshot(&app, &snapshot, |s| s.last_error = None);
                        let msg = ClientMessage::SessionStart {
                            target,
                            viewport: Viewport { width, height, dpi: 2, fps },
                            audio: if headless { false } else { audio },
                            video_codec: codec,
                            headless,
                        };
                        if let Err(error) = signal.0.send(&msg).await {
                            warn!("failed to send SessionStart: {error:#}");
                            break;
                        }
                    }
                    Some(ControllerCmd::Disconnect { lock_screen }) => {
                        let reason = if lock_screen { ByeReason::LockAndExit } else { ByeReason::UserHangup };
                        teardown_session(&app, &snapshot, &active_engine, &mut active, Some(&mut signal.0), reason).await;
                    }
                    Some(ControllerCmd::SendControl(control)) => {
                        if let Some(sess) = &active {
                            let _ = signal.0.send(&ClientMessage::SessionControl {
                                session_id: sess.session_id.clone(),
                                control,
                            }).await;
                        }
                    }
                    Some(ControllerCmd::AddForward { local_port, remote_port, reply }) => {
                        if let Some(sess) = &active {
                            let res = sess.tunnel.add_forward(local_port, remote_port).await;
                            let list = sess.tunnel.list_forwards();
                            update_snapshot(&app, &snapshot, |s| {
                                if let Some(ss) = s.session.as_mut() {
                                    ss.forwards = list;
                                }
                            });
                            let _ = reply.send(res);
                        } else {
                            let _ = reply.send(Err(anyhow!("no active session")));
                        }
                    }
                    Some(ControllerCmd::RemoveForward { local_port }) => {
                        if let Some(sess) = &active {
                            sess.tunnel.remove_forward(local_port);
                            let list = sess.tunnel.list_forwards();
                            update_snapshot(&app, &snapshot, |s| {
                                if let Some(ss) = s.session.as_mut() {
                                    ss.forwards = list;
                                }
                            });
                        }
                    }
                    None => {
                        teardown_session(&app, &snapshot, &active_engine, &mut active, Some(&mut signal.0), ByeReason::UserHangup).await;
                        return;
                    }
                },
                msg = signal.0.next() => match msg {
                    Ok(Some(ServerMessage::PeerUpdate { peers })) => {
                        update_snapshot(&app, &snapshot, |s| s.peers = peers);
                    }
                    Ok(Some(ServerMessage::SessionAccepted {
                        session_id,
                        is_host: false,
                        peer,
                        audio,
                        video_codec,
                        headless,
                        ..
                    })) => {
                        let Some(req) = pending.take() else { continue; };
                        match start_controller_engine(
                            &config,
                            signal.1.as_ref(),
                            video_codec,
                            headless || req.headless,
                            req.width,
                            req.height,
                            req.fps,
                            audio && req.audio,
                        ).await {
                            Ok((engine, tunnel, events)) => {
                                *active_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(engine.clone());
                                engine.offer();
                                let peer_id = peer.id.to_string();
                                let peer_name = peer.name.clone();
                                let peer_platform = peer.platform.label().to_string();
                                active = Some(ActiveSession {
                                    session_id: session_id.clone(),
                                    peer_id: peer_id.clone(),
                                    engine,
                                    tunnel,
                                    events,
                                    video_channel: req.video_channel,
                                    tunnel_opened: false,
                                });
                                update_snapshot(&app, &snapshot, |s| {
                                    s.session = Some(SessionSnapshot {
                                        session_id,
                                        peer_id,
                                        peer_name,
                                        peer_platform,
                                        headless: headless || req.headless,
                                        codec: video_codec.to_string(),
                                        status: "connecting".into(),
                                        relayed: false,
                                        rtt_ms: None,
                                        tunnel_ready: false,
                                        forwards: Vec::new(),
                                    });
                                });
                            }
                            Err(error) => {
                                warn!("starting controller engine failed: {error:#}");
                                let _ = signal.0.send(&ClientMessage::SessionBye {
                                    session_id,
                                    reason: ByeReason::HostError,
                                }).await;
                                update_snapshot(&app, &snapshot, |s| {
                                    s.last_error = Some(format!("Engine start failed: {error:#}"));
                                });
                            }
                        }
                    }
                    Ok(Some(ServerMessage::SessionRejected { reason })) => {
                        pending = None;
                        update_snapshot(&app, &snapshot, |s| {
                            s.last_error = Some(reason);
                        });
                    }
                    Ok(Some(ServerMessage::RtcSignal { session_id, signal: rtc })) => {
                        if let Some(sess) = active.as_ref().filter(|s| s.session_id == session_id) {
                            match rtc {
                                RtcSignal::Answer { sdp } => sess.engine.accept_answer(sdp),
                                RtcSignal::Ice { candidate, .. } => sess.engine.add_remote_candidate(candidate),
                                _ => {}
                            }
                        }
                    }
                    Ok(Some(ServerMessage::SessionEnded { session_id, reason, detail })) => {
                        if active.as_ref().is_some_and(|s| s.session_id == session_id) {
                            teardown_session(&app, &snapshot, &active_engine, &mut active, None, reason).await;
                            if !matches!(reason, ByeReason::UserHangup | ByeReason::LockAndExit) {
                                update_snapshot(&app, &snapshot, |s| {
                                    s.last_error = Some(detail.unwrap_or_else(|| format!("Session ended: {reason:?}")));
                                });
                            }
                        }
                    }
                    Ok(Some(ServerMessage::Error { message })) => {
                        warn!("server error: {message}");
                        update_snapshot(&app, &snapshot, |s| s.last_error = Some(message));
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => {
                        teardown_session(&app, &snapshot, &active_engine, &mut active, None, ByeReason::NetworkTimeout).await;
                        break;
                    }
                },
                rtc_event = async { active.as_mut().unwrap().events.recv().await }, if active.is_some() => {
                    match rtc_event {
                        Some(Event::LocalOffer(sdp)) => {
                            if let Some(sess) = &active {
                                let _ = signal.0.send(&ClientMessage::RtcSignal {
                                    session_id: sess.session_id.clone(),
                                    signal: RtcSignal::Offer { sdp },
                                }).await;
                            }
                        }
                        Some(Event::LocalCandidate(candidate)) => {
                            if let Some(sess) = &active {
                                let _ = signal.0.send(&ClientMessage::RtcSignal {
                                    session_id: sess.session_id.clone(),
                                    signal: RtcSignal::Ice { candidate, sdp_mid: None, sdp_mline_index: None },
                                }).await;
                            }
                        }
                        Some(Event::Connected) => {
                            info!("controller session connected");
                            update_snapshot(&app, &snapshot, |s| {
                                if let Some(ss) = s.session.as_mut() {
                                    ss.status = "connected".into();
                                }
                            });
                        }
                        Some(Event::Disconnected) => {
                            update_snapshot(&app, &snapshot, |s| {
                                if let Some(ss) = s.session.as_mut() {
                                    ss.status = "reconnecting".into();
                                }
                            });
                        }
                        Some(Event::PathUpdate { rtt_ms, relayed, .. }) => {
                            update_snapshot(&app, &snapshot, |s| {
                                if let Some(ss) = s.session.as_mut() {
                                    ss.rtt_ms = rtt_ms;
                                    ss.relayed = relayed;
                                }
                            });
                        }
                        Some(Event::VideoFrame { data, keyframe, rtp_time }) => {
                            if let Some(sess) = &active {
                                let mut pkt = Vec::with_capacity(9 + data.len());
                                pkt.push(u8::from(keyframe));
                                pkt.extend_from_slice(&rtp_time.to_le_bytes());
                                pkt.extend_from_slice(&data);
                                let _ = sess.video_channel.send(InvokeResponseBody::Raw(pkt));
                            }
                        }
                        Some(Event::ChannelOpen(label)) if label == "tunnel" => {
                            if let Some(sess) = active.as_mut() {
                                if !sess.tunnel_opened {
                                    sess.tunnel_opened = true;
                                    let auto_rules: Vec<SavedForwardRule> = snapshot
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .saved_forwards
                                        .get(&sess.peer_id)
                                        .cloned()
                                        .unwrap_or_default()
                                        .into_iter()
                                        .filter(|r| r.auto_start)
                                        .collect();
                                    for rule in auto_rules {
                                        if let Err(err) = sess.tunnel.add_forward(rule.local_port, rule.remote_port).await {
                                            warn!("auto-start forward {}->{}: {err:#}", rule.local_port, rule.remote_port);
                                        }
                                    }
                                    let list = sess.tunnel.list_forwards();
                                    update_snapshot(&app, &snapshot, |s| {
                                        if let Some(ss) = s.session.as_mut() {
                                            ss.tunnel_ready = true;
                                            ss.forwards = list;
                                        }
                                    });
                                }
                            }
                        }
                        Some(Event::TunnelData(data)) => {
                            if let Some(sess) = &active {
                                sess.tunnel.handle_frame(&data);
                            }
                        }
                        Some(Event::Closed(reason)) => {
                            warn!("controller engine closed: {reason}");
                            teardown_session(&app, &snapshot, &active_engine, &mut active, Some(&mut signal.0), ByeReason::NetworkTimeout).await;
                        }
                        Some(other) => debug!("controller event: {other:?}"),
                        None => {
                            teardown_session(&app, &snapshot, &active_engine, &mut active, Some(&mut signal.0), ByeReason::NetworkTimeout).await;
                        }
                    }
                }
                _ = forward_tick.tick() => {
                    if let Some(sess) = &active {
                        let list = sess.tunnel.list_forwards();
                        let changed = snapshot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .session
                            .as_ref()
                            .is_some_and(|ss| ss.forwards != list);
                        if changed {
                            update_snapshot(&app, &snapshot, |s| {
                                if let Some(ss) = s.session.as_mut() {
                                    ss.forwards = list;
                                }
                            });
                        }
                    }
                }
            }
        }
    }
}

async fn teardown_session(
    app: &AppHandle,
    snapshot: &Arc<Mutex<AppSnapshot>>,
    active_engine: &Arc<Mutex<Option<Engine>>>,
    active: &mut Option<ActiveSession>,
    signal: Option<&mut Signal>,
    reason: ByeReason,
) {
    *active_engine.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Some(sess) = active.take() {
        sess.tunnel.shutdown();
        sess.engine.shutdown();
        if let Some(sig) = signal {
            let _ = sig
                .send(&ClientMessage::SessionBye {
                    session_id: sess.session_id,
                    reason,
                })
                .await;
        }
    }
    update_snapshot(app, snapshot, |s| s.session = None);
}

#[allow(clippy::too_many_arguments)]
async fn start_controller_engine(
    config: &DesktopConfig,
    turn: Option<&TurnCredentials>,
    codec: VideoCodec,
    headless: bool,
    width: u32,
    height: u32,
    fps: u32,
    audio: bool,
) -> Result<(Engine, TunnelClient, mpsc::UnboundedReceiver<Event>)> {
    let (tx, rx) = mpsc::unbounded_channel();
    let session_opts = if headless {
        SessionOptions::headless()
    } else {
        SessionOptions::new(
            Viewport {
                width,
                height,
                dpi: 2,
                fps,
            },
            audio,
        )
    };
    let mut cfg = EngineConfig::new(
        Role::Controller,
        sink(move |event| {
            let _ = tx.send(event);
        }),
    )
    .with_video_codec(codec)
    .with_session(session_opts);

    if let Some(stun) = resolve(&config.turn) {
        cfg = cfg.with_stun(stun);
    }
    if let Some(turn) = turn {
        if let Some(server) = resolve(&turn.server) {
            cfg = cfg.with_turn(TurnConfig {
                server,
                username: turn.username.clone(),
                password: turn.password.clone(),
                relay_bitrate_ceiling: turn.relay_bitrate_ceiling.unwrap_or(0),
            });
        }
    }
    let engine = Engine::start(cfg)
        .await
        .context("starting controller WebRTC engine")?;
    let tunnel = TunnelClient::new(engine.clone());
    Ok((engine, tunnel, rx))
}

async fn connect_and_auth(
    config: &DesktopConfig,
    key: &DeviceKey,
) -> Result<(Signal, Vec<PeerState>, Option<TurnCredentials>)> {
    let mut signal = Signal::connect(&config.endpoint, &config.fingerprint).await?;
    let challenge = expect_challenge(&mut signal).await?;
    let signature = key.sign(&challenge);
    signal
        .send(&ClientMessage::Auth {
            identity: key.identity(),
            signature,
            protocol_version: PROTOCOL_VERSION,
            name: config.name.clone(),
        })
        .await?;
    match signal.next().await? {
        Some(ServerMessage::AuthOk { peers, turn }) => Ok((signal, peers, turn)),
        Some(ServerMessage::AuthRejected { reason }) => bail!("auth rejected: {reason}"),
        Some(other) => bail!("unexpected auth reply: {other:?}"),
        None => bail!("server closed connection during auth"),
    }
}

async fn expect_challenge(signal: &mut Signal) -> Result<Challenge> {
    match signal.next().await? {
        Some(ServerMessage::Challenge {
            nonce, server_id, ..
        }) => Ok(Challenge { nonce, server_id }),
        Some(other) => bail!("expected Challenge, got {other:?}"),
        None => bail!("server closed before Challenge"),
    }
}

fn update_snapshot<F: FnOnce(&mut AppSnapshot)>(
    app: &AppHandle,
    snapshot: &Arc<Mutex<AppSnapshot>>,
    mutate: F,
) {
    let next = {
        let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        mutate(&mut guard);
        guard.clone()
    };
    let _ = app.emit("waystone:snapshot", &next);
}

fn resolve(authority: &str) -> Option<SocketAddr> {
    authority
        .to_socket_addrs()
        .ok()?
        .find(SocketAddr::is_ipv4)
        .or_else(|| authority.to_socket_addrs().ok()?.next())
}
