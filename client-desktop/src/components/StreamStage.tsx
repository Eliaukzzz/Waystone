import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Lock,
  Maximize2,
  Minimize2,
  Network,
  PhoneOff,
  RefreshCw,
  Volume2,
  VolumeX,
  Wifi,
} from "lucide-react";
import {
  AnnexBDecoder,
  mapClientPointToNormalized,
  type RenderMetrics,
} from "../decoder";
import type { SavedForwardRule, SessionSnapshot } from "../types";
import { PortForwardPanel } from "./PortForwardPanel";

interface Props {
  session: SessionSnapshot;
  codec: "h264" | "h265";
  savedRules: SavedForwardRule[];
  registerFrameHandler: (cb: ((packet: ArrayBuffer) => void) | null) => void;
  onDisconnect: (lockScreen: boolean) => void;
  onSaveRules: (peerId: string, rules: SavedForwardRule[]) => Promise<void>;
  onStartForward: (localPort: number, remotePort: number) => Promise<void>;
  onStopForward: (localPort: number) => Promise<void>;
}

function modifierMask(e: KeyboardEvent): number {
  let m = 0;
  if (e.shiftKey) m |= 1 << 0;
  if (e.ctrlKey) m |= 1 << 1;
  if (e.altKey) m |= 1 << 2;
  if (e.metaKey) m |= 1 << 3;
  return m;
}

function mapMouseButton(button: number): number | null {
  switch (button) {
    case 0:
      return 0; // Left
    case 2:
      return 1; // Right
    case 1:
      return 2; // Middle
    case 3:
      return 3; // Back
    case 4:
      return 4; // Forward
    default:
      return null;
  }
}

export const StreamStage: React.FC<Props> = ({
  session,
  codec,
  savedRules,
  registerFrameHandler,
  onDisconnect,
  onSaveRules,
  onStartForward,
  onStopForward,
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [metrics, setMetrics] = useState<RenderMetrics>({
    videoWidth: 0,
    videoHeight: 0,
    fps: 0,
  });
  const [decoderError, setDecoderError] = useState<string | null>(null);
  const [hudVisible, setHudVisible] = useState(true);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [audioOn, setAudioOn] = useState(true);
  const [fpsCap, setFpsCap] = useState<number>(60);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const hudTimer = useRef<number | null>(null);
  const lastMoveAt = useRef<number>(0);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const decoder = new AnnexBDecoder(
      canvas,
      codec,
      (m) => setMetrics(m),
      (err) => setDecoderError(err),
    );
    registerFrameHandler((pkt) => decoder.pushPacket(pkt));
    return () => {
      registerFrameHandler(null);
      decoder.close();
    };
  }, [codec, registerFrameHandler]);

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if (drawerOpen) return;
      if (
        (e.target as HTMLElement)?.tagName === "INPUT" ||
        (e.target as HTMLElement)?.tagName === "TEXTAREA"
      ) {
        return;
      }
      e.preventDefault();
      invoke("send_key", {
        code: e.code,
        down: true,
        modifiers: modifierMask(e),
      }).catch(() => {});
    }

    function onKeyUp(e: KeyboardEvent) {
      if (drawerOpen) return;
      if (
        (e.target as HTMLElement)?.tagName === "INPUT" ||
        (e.target as HTMLElement)?.tagName === "TEXTAREA"
      ) {
        return;
      }
      e.preventDefault();
      invoke("send_key", {
        code: e.code,
        down: false,
        modifiers: modifierMask(e),
      }).catch(() => {});
    }

    function onBlur() {
      invoke("release_all_input").catch(() => {});
    }

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
    };
  }, [drawerOpen]);

  function revealHud() {
    setHudVisible(true);
    if (hudTimer.current) window.clearTimeout(hudTimer.current);
    hudTimer.current = window.setTimeout(() => {
      if (!drawerOpen) setHudVisible(false);
    }, 2800);
  }

  function handleMouseMove(e: React.MouseEvent<HTMLCanvasElement>) {
    if (e.clientY < 54) revealHud();
    const now = performance.now();
    if (now - lastMoveAt.current < 8) return;
    lastMoveAt.current = now;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const pt = mapClientPointToNormalized(canvas, e.clientX, e.clientY);
    if (!pt) return;
    invoke("send_mouse_move", pt).catch(() => {});
  }

  function handleMouseButton(
    e: React.MouseEvent<HTMLCanvasElement>,
    down: boolean,
  ) {
    e.preventDefault();
    const btn = mapMouseButton(e.button);
    const canvas = canvasRef.current;
    if (btn === null || !canvas) return;
    const pt = mapClientPointToNormalized(canvas, e.clientX, e.clientY);
    if (!pt) return;
    invoke("send_mouse_button", { button: btn, down, x: pt.x, y: pt.y }).catch(
      () => {},
    );
  }

  function handleWheel(e: React.WheelEvent<HTMLCanvasElement>) {
    e.preventDefault();
    const dx = Math.max(-120, Math.min(120, Math.round(-e.deltaX / 3)));
    const dy = Math.max(-120, Math.min(120, Math.round(-e.deltaY / 3)));
    invoke("send_mouse_wheel", { dx, dy }).catch(() => {});
  }

  async function toggleFullscreen() {
    try {
      const win = getCurrentWindow();
      const next = !(await win.isFullscreen());
      await win.setFullscreen(next);
      setIsFullscreen(next);
    } catch {
      // ignore in browser preview
    }
  }

  function cycleFps() {
    const next = fpsCap === 60 ? 45 : fpsCap === 45 ? 30 : 60;
    setFpsCap(next);
    invoke("set_frame_rate", { fps: next }).catch(() => {});
  }

  function toggleAudio() {
    const next = !audioOn;
    setAudioOn(next);
    invoke("set_audio_enabled", { enabled: next }).catch(() => {});
  }

  return (
    <div className="stream-stage" onMouseMove={(e) => e.clientY < 54 && revealHud()}>
      <canvas
        ref={canvasRef}
        className="stream-canvas"
        onMouseMove={handleMouseMove}
        onMouseDown={(e) => handleMouseButton(e, true)}
        onMouseUp={(e) => handleMouseButton(e, false)}
        onWheel={handleWheel}
        onContextMenu={(e) => e.preventDefault()}
      />

      {metrics.videoWidth === 0 && (
        <div className="stream-overlay-msg">
          <div className="spinner" />
          <div className="stream-overlay-title">
            {session.status === "connected"
              ? `Waiting for first frame from ${session.peer_name}…`
              : `Connecting to ${session.peer_name}…`}
          </div>
          {decoderError && (
            <div className="stream-overlay-err">{decoderError}</div>
          )}
        </div>
      )}

      <div
        className={`stream-hud ${hudVisible || drawerOpen ? "is-visible" : ""}`}
        onMouseEnter={() => {
          if (hudTimer.current) window.clearTimeout(hudTimer.current);
          setHudVisible(true);
        }}
        onMouseLeave={revealHud}
      >
        <div className="hud-segment">
          <span
            className={`status-dot ${session.status === "connected" ? "online" : "busy"}`}
          />
          <span className="hud-peer">{session.peer_name}</span>
          <span className={`hud-pill ${session.relayed ? "is-relay" : "is-direct"}`}>
            <Wifi size={11} />
            {session.relayed ? "Relay" : "P2P"}
            {session.rtt_ms !== null ? ` · ${session.rtt_ms}ms` : ""}
          </span>
          {metrics.fps > 0 && (
            <span className="hud-stat mono">
              {metrics.videoWidth}×{metrics.videoHeight} · {metrics.fps}fps
            </span>
          )}
        </div>

        <div className="hud-divider" />

        <div className="hud-actions">
          <button
            type="button"
            className="hud-btn mono"
            title="Cycle frame rate cap"
            onClick={cycleFps}
          >
            {fpsCap}fps
          </button>
          <button
            type="button"
            className="hud-btn"
            title="Request keyframe"
            onClick={() => invoke("request_keyframe").catch(() => {})}
          >
            <RefreshCw size={13} />
          </button>
          <button
            type="button"
            className="hud-btn"
            title={audioOn ? "Mute remote audio" : "Unmute remote audio"}
            onClick={toggleAudio}
          >
            {audioOn ? <Volume2 size={13} /> : <VolumeX size={13} />}
          </button>
          <button
            type="button"
            className={`hud-btn ${drawerOpen ? "is-active" : ""}`}
            title="Port forwarding"
            onClick={() => setDrawerOpen((v) => !v)}
          >
            <Network size={13} />
            {session.forwards.length > 0 && (
              <span className="hud-count mono">{session.forwards.length}</span>
            )}
          </button>
          <button
            type="button"
            className="hud-btn"
            title={isFullscreen ? "Exit fullscreen" : "Fullscreen"}
            onClick={toggleFullscreen}
          >
            {isFullscreen ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
          </button>
          <button
            type="button"
            className="hud-btn"
            title="Lock remote screen & disconnect"
            onClick={() => onDisconnect(true)}
          >
            <Lock size={13} />
          </button>
          <button
            type="button"
            className="hud-btn danger"
            title="Disconnect"
            onClick={() => onDisconnect(false)}
          >
            <PhoneOff size={13} />
          </button>
        </div>
      </div>

      {drawerOpen && (
        <aside className="stream-drawer">
          <PortForwardPanel
            peerId={session.peer_id}
            savedRules={savedRules}
            activeForwards={session.forwards}
            tunnelReady={session.tunnel_ready}
            compact
            onSaveRules={onSaveRules}
            onStartForward={onStartForward}
            onStopForward={onStopForward}
          />
        </aside>
      )}
    </div>
  );
};
