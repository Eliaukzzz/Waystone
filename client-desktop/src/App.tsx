import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Laptop,
  Link2,
  LogOut,
  Monitor,
  Network,
  PhoneOff,
  Play,
  RefreshCw,
  Terminal,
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
  device_name: "MacBook Pro",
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

/** Standing boundary stone mark matching `docs/brand/icon.svg` & iOS `WaystoneMark`. */
function WaystoneMark({ size = 16 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 1024 1024"
      fill="none"
      aria-hidden="true"
      className="waystone-mark"
    >
      <path
        fill="currentColor"
        fillRule="evenodd"
        clipRule="evenodd"
        d="M330 840L366 352C380 190 644 190 658 352L694 840H330ZM462 488V652L598 570L462 488Z"
      />
    </svg>
  );
}

function platformIcon(platform: string) {
  if (platform === "macos") return <Laptop size={13} strokeWidth={1.75} />;
  return <Monitor size={13} strokeWidth={1.75} />;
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

function latencyTone(rttMs: number | null): "good" | "warn" | "bad" | "idle" {
  if (rttMs === null) return "idle";
  if (rttMs < 35) return "good";
  if (rttMs < 90) return "warn";
  return "bad";
}

const IS_MACOS =
  typeof navigator !== "undefined" &&
  /mac/i.test(navigator.platform || navigator.userAgent);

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
              {
                local_port: localPort,
                remote_port: remotePort,
                active_connections: 0,
              },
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
  const onlineCount = hosts.filter((h) => h.online).length;

  return (
    <div className="shell">
      <aside className="sidebar">
        <div
          className={`sidebar-header ${IS_MACOS ? "is-macos" : ""}`}
          data-tauri-drag-region
        >
          <div className="brand">
            <WaystoneMark size={16} />
            <span className="brand-name mono">WAYSTONE</span>
          </div>
          {snapshot.paired && (
            <button
              type="button"
              className="icon-btn"
              title="Reconnect relay"
              onClick={() => IS_TAURI && invoke("reconnect_pool")}
            >
              <RefreshCw size={12} />
            </button>
          )}
        </div>

        <div className="rail-meta-bar">
          <span className="rail-kicker mono">
            HOSTS {hosts.length > 0 ? `${onlineCount}/${hosts.length}` : "0"}
          </span>
          <span
            className={`rail-status mono ${
              poolOnline ? "is-online" : poolConnecting ? "is-busy" : ""
            }`}
          >
            <span
              className={`led ${
                poolOnline ? "online" : poolConnecting ? "busy" : "idle"
              }`}
            />
            {poolOnline
              ? "ONLINE"
              : poolConnecting
                ? "SYNCING"
                : snapshot.paired
                  ? "OFFLINE"
                  : "UNPAIRED"}
          </span>
        </div>

        <div className="device-list">
          {!snapshot.paired ? (
            <div className="sidebar-empty">
              Pair with a Waystone relay to list online Mac &amp; Windows hosts.
            </div>
          ) : hosts.length === 0 ? (
            <div className="sidebar-empty">No hosts enrolled in this pool.</div>
          ) : (
            hosts.map((peer) => {
              const isSelected = peer.device.id === selectedId;
              const isInSession =
                snapshot.session?.peer_id === peer.device.id;
              const tone = latencyTone(peer.rtt_ms);
              return (
                <button
                  key={peer.device.id}
                  type="button"
                  className={`device-row ${isSelected ? "is-selected" : ""} ${
                    !peer.online ? "is-offline" : ""
                  }`}
                  onClick={() => setSelectedId(peer.device.id)}
                >
                  <div className="device-row-top">
                    <span className="device-row-title">
                      <span className="device-row-ico">
                        {platformIcon(peer.device.platform)}
                      </span>
                      <span className="device-row-name">
                        {peer.device.name}
                      </span>
                    </span>
                    <span className={`device-row-rtt mono tone-${tone}`}>
                      {isInSession
                        ? "TUNNEL"
                        : !peer.online
                          ? "OFF"
                          : peer.busy
                            ? "BUSY"
                            : peer.rtt_ms !== null
                              ? `${peer.rtt_ms}ms`
                              : "RDY"}
                    </span>
                  </div>
                  <div className="device-row-sub mono">
                    <span>{platformLabel(peer.device.platform)}</span>
                    <span className="sep">/</span>
                    <span>{peer.device.id.slice(0, 6)}</span>
                  </div>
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
              <LogOut size={12} />
            </button>
          )}
        </div>
      </aside>

      <main className="workspace">
        <div className="workspace-drag" data-tauri-drag-region />

        {snapshot.last_error && (
          <div className="banner-error mono">{snapshot.last_error}</div>
        )}

        <div className="workspace-body">
          {!snapshot.paired ? (
            <div className="center-stage">
              <form className="pair-ledger" onSubmit={handlePair}>
                <div className="pair-kicker mono">
                  <WaystoneMark size={14} />
                  <span>ENROLL DESKTOP CONTROLLER</span>
                </div>
                <h1>Connect to Waystone</h1>
                <p>
                  Paste a <code>waystone://pair?...</code> invite link from{" "}
                  <code>waystoned</code> to control Mac &amp; Windows hosts or
                  forward TCP ports over encrypted WebRTC.
                </p>
                <label className="field-label">
                  <span className="mono">PAIRING URI</span>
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
                  <span className="mono">DEVICE NAME (OPTIONAL)</span>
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
                  <Link2 size={14} />
                  <span>{pairing ? "Pairing…" : "Join Pool"}</span>
                </button>
              </form>
            </div>
          ) : snapshot.session && snapshot.session.headless ? (
            <div className="console-ledger">
              <header className="machine-band">
                <div className="machine-ident">
                  <div className="machine-eyebrow mono">
                    <span className="led online" />
                    <span>HEADLESS TUNNEL · 0 GPU</span>
                    <span className="sep">/</span>
                    <span>
                      {snapshot.session.status === "connected"
                        ? snapshot.session.relayed
                          ? "RELAYED"
                          : "DIRECT P2P"
                        : "CONNECTING"}
                    </span>
                    {snapshot.session.rtt_ms !== null && (
                      <>
                        <span className="sep">/</span>
                        <span
                          className={`tone-${latencyTone(snapshot.session.rtt_ms)}`}
                        >
                          {snapshot.session.rtt_ms} ms
                        </span>
                      </>
                    )}
                  </div>
                  <h1>{snapshot.session.peer_name}</h1>
                </div>

                <div className="machine-actions">
                  {selectedPeer && (
                    <button
                      type="button"
                      className="btn-secondary"
                      onClick={() => handleConnect(selectedPeer, false)}
                    >
                      <Play size={13} />
                      <span>Open Desktop</span>
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn-danger"
                    onClick={() => handleDisconnect(false)}
                  >
                    <PhoneOff size={13} />
                    <span>Disconnect</span>
                  </button>
                </div>
              </header>

              <section className="forwards-band">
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
              </section>
            </div>
          ) : selectedPeer ? (
            <div className="console-ledger">
              <header className="machine-band">
                <div className="machine-ident">
                  <div className="machine-eyebrow mono">
                    <span
                      className={`led ${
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
                          ? "IN SESSION"
                          : "READY"
                        : "OFFLINE"}
                    </span>
                    <span className="sep">/</span>
                    <span>
                      {platformLabel(selectedPeer.device.platform).toUpperCase()}
                    </span>
                    <span className="sep">/</span>
                    <span>{selectedPeer.device.id.slice(0, 8)}</span>
                    {selectedPeer.online && selectedPeer.rtt_ms !== null && (
                      <>
                        <span className="sep">/</span>
                        <span
                          className={`tone-${latencyTone(selectedPeer.rtt_ms)}`}
                        >
                          {selectedPeer.rtt_ms} ms
                        </span>
                      </>
                    )}
                  </div>
                  <h1>{selectedPeer.device.name}</h1>
                </div>

                <div className="machine-actions">
                  <button
                    type="button"
                    className="btn-secondary"
                    disabled={!selectedPeer.online || selectedPeer.busy}
                    onClick={() => handleConnect(selectedPeer, true)}
                  >
                    <Terminal size={13} />
                    <span>Headless Tunnel</span>
                  </button>
                  <button
                    type="button"
                    className="btn-primary"
                    disabled={!selectedPeer.online || selectedPeer.busy}
                    onClick={() => handleConnect(selectedPeer, false)}
                  >
                    <Play size={13} fill="currentColor" />
                    <span>Remote Desktop</span>
                  </button>
                </div>
              </header>

              <section className="spec-strip" aria-label="Stream settings">
                <div className="spec-cell">
                  <span className="spec-kicker mono">CODEC</span>
                  <div className="segmented mono">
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
                </div>

                <div className="spec-cell">
                  <span className="spec-kicker mono">RESOLUTION</span>
                  <div className="segmented mono">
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
                          setPreset((p) => ({
                            ...p,
                            width: r.w,
                            height: r.h,
                          }))
                        }
                      >
                        {r.label}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="spec-cell">
                  <span className="spec-kicker mono">FRAME RATE</span>
                  <div className="segmented mono">
                    {([30, 45, 60] as const).map((f) => (
                      <button
                        key={f}
                        type="button"
                        className={preset.fps === f ? "is-active" : ""}
                        onClick={() => setPreset((p) => ({ ...p, fps: f }))}
                      >
                        {f}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="spec-cell spec-cell-audio">
                  <span className="spec-kicker mono">AUDIO</span>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={preset.audio}
                    className={`hw-switch mono ${preset.audio ? "is-on" : ""}`}
                    onClick={() =>
                      setPreset((p) => ({ ...p, audio: !p.audio }))
                    }
                  >
                    <span className="hw-switch-track">
                      <span className="hw-switch-thumb" />
                    </span>
                    <span className="hw-switch-label">
                      {preset.audio ? "ON" : "OFF"}
                    </span>
                  </button>
                </div>
              </section>

              <section className="forwards-band">
                <PortForwardPanel
                  peerId={selectedPeer.device.id}
                  savedRules={
                    snapshot.saved_forwards[selectedPeer.device.id] ?? []
                  }
                  activeForwards={[]}
                  tunnelReady={false}
                  onSaveRules={handleSaveRules}
                  onStartForward={handleStartForward}
                  onStopForward={handleStopForward}
                />
              </section>
            </div>
          ) : (
            <div className="center-stage">
              <div className="empty-state">
                <WaystoneMark size={26} />
                <h2>Select a host</h2>
                <p>
                  Choose an online Mac or Windows machine from the left ledger
                  to open a desktop stream or headless TCP tunnel.
                </p>
              </div>
            </div>
          )}
        </div>

        <footer className="status-bar mono">
          <div className="status-bar-left">
            <Network size={11} />
            <span>DTLS / SRTP · P2P + TURN FALLBACK</span>
          </div>
          <div className="status-bar-right">
            {snapshot.endpoint && <span>{snapshot.endpoint}</span>}
          </div>
        </footer>
      </main>
    </div>
  );
}
