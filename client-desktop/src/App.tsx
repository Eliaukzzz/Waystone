import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Cpu,
  Laptop,
  Link2,
  LogOut,
  Monitor,
  Network,
  PhoneOff,
  Play,
  RefreshCw,
  ShieldCheck,
  Terminal,
  Wifi,
} from "lucide-react";
import { PortForwardPanel } from "./components/PortForwardPanel";
import { StreamStage } from "./components/StreamStage";
import type {
  AppSnapshot,
  PeerState,
  SavedForwardRule,
  StreamPreset,
} from "./types";

const IS_TAURI =
  typeof window !== "undefined" &&
  ("__TAURI_INTERNALS__" in window || "__TAURI__" in window);

const MOCK_SNAPSHOT: AppSnapshot = {
  paired: true,
  device_id: "a84f92c1e03b417d",
  device_name: "MacBook Pro (Desktop)",
  platform: "macOS",
  endpoint: "relay.waystone.local:8443",
  pool_status: "online",
  peers: [
    {
      device: {
        id: "6d1f711d8afcf64f",
        name: "game-pc",
        platform: "windows",
        role: "host",
        public_key: "",
      },
      online: true,
      rtt_ms: 7,
      busy: false,
    },
    {
      device: {
        id: "3e92ab4401cc7a12",
        name: "Studio Mac",
        platform: "macos",
        role: "host",
        public_key: "",
      },
      online: true,
      rtt_ms: 14,
      busy: false,
    },
    {
      device: {
        id: "90c14f2a77be1109",
        name: "Workstation",
        platform: "windows",
        role: "host",
        public_key: "",
      },
      online: false,
      rtt_ms: null,
      busy: false,
    },
  ],
  session: null,
  saved_forwards: {
    "6d1f711d8afcf64f": [
      {
        id: "ssh-1",
        label: "SSH",
        local_port: 10022,
        remote_port: 22,
        auto_start: true,
      },
      {
        id: "dev-1",
        label: "Vite Dev",
        local_port: 5173,
        remote_port: 5173,
        auto_start: true,
      },
    ],
  },
  last_error: null,
};

function platformIcon(platform: string) {
  if (platform === "macos") return <Laptop size={15} />;
  return <Monitor size={15} />;
}

function platformLabel(platform: string) {
  switch (platform) {
    case "windows":
      return "Windows";
    case "macos":
      return "macOS";
    case "linux":
      return "Linux";
    default:
      return platform;
  }
}

const IS_MACOS =
  typeof navigator !== "undefined" && /mac/i.test(navigator.platform || navigator.userAgent);

export default function App() {
  const [snapshot, setSnapshot] = useState<AppSnapshot | null>(
    IS_TAURI ? null : MOCK_SNAPSHOT,
  );
  const [selectedId, setSelectedId] = useState<string | null>(
    IS_TAURI ? null : MOCK_SNAPSHOT.peers[0].device.id,
  );
  const [pairUri, setPairUri] = useState("");
  const [pairName, setPairName] = useState("");
  const [pairing, setPairing] = useState(false);
  const [pairError, setPairError] = useState<string | null>(null);
  const [preset, setPreset] = useState<StreamPreset>({
    codec: "h264",
    width: 1920,
    height: 1080,
    fps: 60,
    audio: true,
  });

  const frameHandlerRef = useRef<((pkt: ArrayBuffer) => void) | null>(null);
  const registerFrameHandler = useCallback(
    (cb: ((pkt: ArrayBuffer) => void) | null) => {
      frameHandlerRef.current = cb;
    },
    [],
  );

  useEffect(() => {
    if (!IS_TAURI) return;
    invoke<AppSnapshot>("get_snapshot")
      .then((snap) => setSnapshot(snap))
      .catch(() => {});

    const unlistenPromise = listen<AppSnapshot>("waystone:snapshot", (e) => {
      setSnapshot(e.payload);
    });
    return () => {
      unlistenPromise.then((u) => u());
    };
  }, []);

  const hosts = useMemo<PeerState[]>(() => {
    if (!snapshot) return [];
    return snapshot.peers.filter((p) => p.device.role === "host");
  }, [snapshot]);

  useEffect(() => {
    if (hosts.length === 0) {
      setSelectedId(null);
      return;
    }
    if (!selectedId || !hosts.some((h) => h.device.id === selectedId)) {
      const online = hosts.find((h) => h.online) ?? hosts[0];
      setSelectedId(online.device.id);
    }
  }, [hosts, selectedId]);

  const selectedPeer = useMemo(
    () => hosts.find((h) => h.device.id === selectedId) ?? null,
    [hosts, selectedId],
  );

  async function handlePair(e: React.FormEvent) {
    e.preventDefault();
    if (!pairUri.trim()) return;
    setPairError(null);
    setPairing(true);
    try {
      if (IS_TAURI) {
        const snap = await invoke<AppSnapshot>("pair_device", {
          uri: pairUri.trim(),
          name: pairName.trim() || null,
        });
        setSnapshot(snap);
      }
      setPairUri("");
    } catch (err) {
      setPairError(String(err));
    } finally {
      setPairing(false);
    }
  }

  async function handleConnect(peer: PeerState, headless: boolean) {
    if (!IS_TAURI) {
      setSnapshot((prev) =>
        prev
          ? {
              ...prev,
              session: {
                session_id: "preview-session",
                peer_id: peer.device.id,
                peer_name: peer.device.name,
                peer_platform: platformLabel(peer.device.platform),
                headless,
                codec: preset.codec,
                status: "connected",
                relayed: false,
                rtt_ms: peer.rtt_ms ?? 7,
                tunnel_ready: true,
                forwards: (prev.saved_forwards[peer.device.id] ?? []).map(
                  (r) => ({
                    local_port: r.local_port,
                    remote_port: r.remote_port,
                    active_connections: r.remote_port === 22 ? 1 : 0,
                  }),
                ),
              },
            }
          : prev,
      );
      return;
    }

    const channel = new Channel<ArrayBuffer>();
    channel.onmessage = (pkt) => {
      frameHandlerRef.current?.(pkt);
    };
    await invoke("connect_host", {
      targetId: peer.device.id,
      headless,
      codec: preset.codec,
      width: preset.width,
      height: preset.height,
      fps: preset.fps,
      audio: preset.audio,
      videoChannel: channel,
    });
  }

  function handleDisconnect(lockScreen: boolean) {
    if (!IS_TAURI) {
      setSnapshot((prev) => (prev ? { ...prev, session: null } : prev));
      return;
    }
    invoke("disconnect_session", { lockScreen }).catch(() => {});
  }

  async function handleSaveRules(peerId: string, rules: SavedForwardRule[]) {
    if (!IS_TAURI) {
      setSnapshot((prev) =>
        prev
          ? {
              ...prev,
              saved_forwards: { ...prev.saved_forwards, [peerId]: rules },
            }
          : prev,
      );
      return;
    }
    const snap = await invoke<AppSnapshot>("save_forward_rules", {
      peerId,
      rules,
    });
    setSnapshot(snap);
  }

  async function handleStartForward(localPort: number, remotePort: number) {
    if (!IS_TAURI) {
      setSnapshot((prev) => {
        if (!prev?.session) return prev;
        return {
          ...prev,
          session: {
            ...prev.session,
            forwards: [
              ...prev.session.forwards.filter(
                (f) => f.local_port !== localPort,
              ),
              { local_port: localPort, remote_port: remotePort, active_connections: 0 },
            ],
          },
        };
      });
      return;
    }
    await invoke<number>("add_port_forward", { localPort, remotePort });
  }

  async function handleStopForward(localPort: number) {
    if (!IS_TAURI) {
      setSnapshot((prev) => {
        if (!prev?.session) return prev;
        return {
          ...prev,
          session: {
            ...prev.session,
            forwards: prev.session.forwards.filter(
              (f) => f.local_port !== localPort,
            ),
          },
        };
      });
      return;
    }
    await invoke("remove_port_forward", { localPort });
  }

  async function handleUnpair() {
    if (!IS_TAURI) return;
    const snap = await invoke<AppSnapshot>("unpair_device");
    setSnapshot(snap);
  }

  if (!snapshot) {
    return (
      <div className="app-loading">
        <div className="spinner" />
      </div>
    );
  }

  // Full-window remote desktop stage when streaming a desktop session.
  if (snapshot.session && !snapshot.session.headless) {
    const sess = snapshot.session;
    return (
      <StreamStage
        session={sess}
        codec={preset.codec}
        savedRules={snapshot.saved_forwards[sess.peer_id] ?? []}
        registerFrameHandler={registerFrameHandler}
        onDisconnect={handleDisconnect}
        onSaveRules={handleSaveRules}
        onStartForward={handleStartForward}
        onStopForward={handleStopForward}
      />
    );
  }

  const poolOnline = snapshot.pool_status === "online";
  const poolConnecting = snapshot.pool_status === "connecting";

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className={`sidebar-drag ${IS_MACOS ? "is-macos" : ""}`} data-tauri-drag-region>
          <div className="brand">
            <span className="brand-mark" />
            <span className="brand-name">Waystone</span>
          </div>
          {snapshot.paired && (
            <button
              type="button"
              className="icon-btn"
              title="Reconnect pool"
              onClick={() => IS_TAURI && invoke("reconnect_pool")}
            >
              <RefreshCw size={13} />
            </button>
          )}
        </div>

        <div className="sidebar-section-label">
          <span>Devices</span>
          <span
            className={`pool-pill ${poolOnline ? "is-online" : poolConnecting ? "is-busy" : ""}`}
          >
            <span
              className={`status-dot ${poolOnline ? "online" : poolConnecting ? "busy" : "idle"}`}
            />
            {poolOnline
              ? "Online"
              : poolConnecting
                ? "Connecting"
                : snapshot.paired
                  ? "Offline"
                  : "Unpaired"}
          </span>
        </div>

        <div className="device-list">
          {!snapshot.paired ? (
            <div className="sidebar-empty">
              Pair with your Waystone relay to see online Mac &amp; Windows
              hosts.
            </div>
          ) : hosts.length === 0 ? (
            <div className="sidebar-empty">
              No hosts paired in this pool yet.
            </div>
          ) : (
            hosts.map((peer) => {
              const isSelected = peer.device.id === selectedId;
              const isInSession =
                snapshot.session?.peer_id === peer.device.id;
              return (
                <button
                  key={peer.device.id}
                  type="button"
                  className={`device-item ${isSelected ? "is-selected" : ""} ${!peer.online ? "is-offline" : ""}`}
                  onClick={() => setSelectedId(peer.device.id)}
                >
                  <div className="device-item-icon">
                    {platformIcon(peer.device.platform)}
                  </div>
                  <div className="device-item-body">
                    <div className="device-item-name">{peer.device.name}</div>
                    <div className="device-item-meta">
                      <span>{platformLabel(peer.device.platform)}</span>
                      {peer.online && peer.rtt_ms !== null && (
                        <span className="mono">{peer.rtt_ms} ms</span>
                      )}
                      {isInSession && (
                        <span className="tag-tunnel">Tunnel</span>
                      )}
                      {!isInSession && peer.busy && (
                        <span className="tag-busy">In use</span>
                      )}
                    </div>
                  </div>
                  <span
                    className={`status-dot ${
                      isInSession
                        ? "online"
                        : !peer.online
                          ? "idle"
                          : peer.busy
                            ? "busy"
                            : "online"
                    }`}
                  />
                </button>
              );
            })
          )}
        </div>

        <div className="sidebar-footer">
          <div className="local-identity">
            <div className="local-name">{snapshot.device_name}</div>
            <div className="local-sub mono">
              {snapshot.platform}
              {snapshot.device_id ? ` · ${snapshot.device_id.slice(0, 8)}` : ""}
            </div>
          </div>
          {snapshot.paired && (
            <button
              type="button"
              className="icon-btn"
              title="Unpair this desktop"
              onClick={handleUnpair}
            >
              <LogOut size={13} />
            </button>
          )}
        </div>
      </aside>

      <main className="workspace">
        <div className="workspace-drag" data-tauri-drag-region />

        {snapshot.last_error && (
          <div className="banner-error">{snapshot.last_error}</div>
        )}

        {!snapshot.paired ? (
          <div className="center-stage">
            <form className="pair-card" onSubmit={handlePair}>
              <div className="pair-badge">
                <ShieldCheck size={16} />
                <span>End-to-End Encrypted Pool</span>
              </div>
              <h1>Connect to Waystone</h1>
              <p>
                Paste a <code>waystone://pair?...</code> link from your{" "}
                <code>waystoned</code> server to control Mac &amp; Windows hosts
                or forward local ports.
              </p>
              <label className="field-label">
                Pairing Link
                <input
                  type="text"
                  className="input-field mono"
                  placeholder="waystone://pair?ep=...&turn=...&fp=...&tk=..."
                  value={pairUri}
                  onChange={(e) => setPairUri(e.target.value)}
                  required
                />
              </label>
              <label className="field-label">
                This Device Name (optional)
                <input
                  type="text"
                  className="input-field"
                  placeholder={snapshot.device_name}
                  value={pairName}
                  onChange={(e) => setPairName(e.target.value)}
                />
              </label>
              {pairError && <div className="inline-error">{pairError}</div>}
              <button
                type="submit"
                className="btn-primary full"
                disabled={pairing}
              >
                <Link2 size={15} />
                <span>{pairing ? "Pairing…" : "Join Pool"}</span>
              </button>
            </form>
          </div>
        ) : snapshot.session && snapshot.session.headless ? (
          <div className="detail-stage">
            <div className="headless-hero">
              <div className="headless-meta">
                <span className="headless-badge">
                  <Terminal size={13} />
                  Headless Tunnel · 0 GPU
                </span>
                <h1>{snapshot.session.peer_name}</h1>
                <div className="hero-sub">
                  <span
                    className={`status-dot ${snapshot.session.status === "connected" ? "online" : "busy"}`}
                  />
                  <span>
                    {snapshot.session.status === "connected"
                      ? snapshot.session.relayed
                        ? "Connected via Relay"
                        : "Direct P2P Tunnel"
                      : "Establishing encrypted tunnel…"}
                  </span>
                  {snapshot.session.rtt_ms !== null && (
                    <span className="mono">
                      · {snapshot.session.rtt_ms} ms
                    </span>
                  )}
                </div>
              </div>
              <div className="hero-actions">
                {selectedPeer && (
                  <button
                    type="button"
                    className="btn-secondary"
                    onClick={() => handleConnect(selectedPeer, false)}
                  >
                    <Play size={14} />
                    <span>Open Desktop</span>
                  </button>
                )}
                <button
                  type="button"
                  className="btn-danger"
                  onClick={() => handleDisconnect(false)}
                >
                  <PhoneOff size={14} />
                  <span>Disconnect</span>
                </button>
              </div>
            </div>

            <PortForwardPanel
              peerId={snapshot.session.peer_id}
              savedRules={
                snapshot.saved_forwards[snapshot.session.peer_id] ?? []
              }
              activeForwards={snapshot.session.forwards}
              tunnelReady={snapshot.session.tunnel_ready}
              onSaveRules={handleSaveRules}
              onStartForward={handleStartForward}
              onStopForward={handleStopForward}
            />
          </div>
        ) : selectedPeer ? (
          <div className="detail-stage">
            <div className="device-hero">
              <div className="device-hero-left">
                <div className="device-hero-icon">
                  {platformIcon(selectedPeer.device.platform)}
                </div>
                <div>
                  <h1>{selectedPeer.device.name}</h1>
                  <div className="hero-sub">
                    <span
                      className={`status-dot ${
                        !selectedPeer.online
                          ? "idle"
                          : selectedPeer.busy
                            ? "busy"
                            : "online"
                      }`}
                    />
                    <span>
                      {selectedPeer.online
                        ? selectedPeer.busy
                          ? "Busy in another session"
                          : "Ready to connect"
                        : "Offline"}
                    </span>
                    <span>· {platformLabel(selectedPeer.device.platform)}</span>
                    {selectedPeer.rtt_ms !== null && (
                      <span className="mono">
                        · <Wifi size={12} className="inline-ico" />{" "}
                        {selectedPeer.rtt_ms} ms
                      </span>
                    )}
                  </div>
                </div>
              </div>

              <div className="hero-actions">
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={!selectedPeer.online || selectedPeer.busy}
                  onClick={() => handleConnect(selectedPeer, true)}
                >
                  <Network size={14} />
                  <span>Headless Forward</span>
                </button>
                <button
                  type="button"
                  className="btn-primary"
                  disabled={!selectedPeer.online || selectedPeer.busy}
                  onClick={() => handleConnect(selectedPeer, false)}
                >
                  <Play size={14} />
                  <span>Remote Desktop</span>
                </button>
              </div>
            </div>

            <div className="preset-bar">
              <div className="preset-group">
                <Cpu size={13} className="muted-ico" />
                <span className="preset-label">Stream</span>
                <div className="segmented">
                  {(["h264", "h265"] as const).map((c) => (
                    <button
                      key={c}
                      type="button"
                      className={preset.codec === c ? "is-active" : ""}
                      onClick={() => setPreset((p) => ({ ...p, codec: c }))}
                    >
                      {c.toUpperCase()}
                    </button>
                  ))}
                </div>
                <div className="segmented">
                  {[
                    { label: "1080p", w: 1920, h: 1080 },
                    { label: "1440p", w: 2560, h: 1440 },
                    { label: "4K", w: 3840, h: 2160 },
                  ].map((r) => (
                    <button
                      key={r.label}
                      type="button"
                      className={preset.width === r.w ? "is-active" : ""}
                      onClick={() =>
                        setPreset((p) => ({ ...p, width: r.w, height: r.h }))
                      }
                    >
                      {r.label}
                    </button>
                  ))}
                </div>
                <div className="segmented mono">
                  {([30, 45, 60] as const).map((f) => (
                    <button
                      key={f}
                      type="button"
                      className={preset.fps === f ? "is-active" : ""}
                      onClick={() => setPreset((p) => ({ ...p, fps: f }))}
                    >
                      {f}fps
                    </button>
                  ))}
                </div>
              </div>

              <label className="audio-toggle">
                <input
                  type="checkbox"
                  checked={preset.audio}
                  onChange={(e) =>
                    setPreset((p) => ({ ...p, audio: e.target.checked }))
                  }
                />
                <span>Audio</span>
              </label>
            </div>

            <PortForwardPanel
              peerId={selectedPeer.device.id}
              savedRules={snapshot.saved_forwards[selectedPeer.device.id] ?? []}
              activeForwards={[]}
              tunnelReady={false}
              onSaveRules={handleSaveRules}
              onStartForward={handleStartForward}
              onStopForward={handleStopForward}
            />
          </div>
        ) : (
          <div className="center-stage">
            <div className="empty-state">
              <Monitor size={28} />
              <h2>Select a host device</h2>
              <p>
                Choose any online Mac or Windows machine from the left to start
                a remote desktop session or headless port forward.
              </p>
            </div>
          </div>
        )}
      </main>
    </div>
  );
}
