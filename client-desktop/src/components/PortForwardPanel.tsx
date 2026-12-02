import React, { useState } from "react";
import {
  ArrowRight,
  Check,
  Copy,
  Network,
  Play,
  Plus,
  Square,
  Trash2,
} from "lucide-react";
import type { ForwardStatus, SavedForwardRule } from "../types";

interface Props {
  peerId: string;
  savedRules: SavedForwardRule[];
  activeForwards: ForwardStatus[];
  tunnelReady: boolean;
  compact?: boolean;
  onSaveRules: (peerId: string, rules: SavedForwardRule[]) => Promise<void>;
  onStartForward: (localPort: number, remotePort: number) => Promise<void>;
  onStopForward: (localPort: number) => Promise<void>;
}

const QUICK_PRESETS = [
  { label: "SSH", local: 10022, remote: 22 },
  { label: "Dev 3000", local: 3000, remote: 3000 },
  { label: "HTTP 8080", local: 8080, remote: 8080 },
  { label: "RDP", local: 13389, remote: 3389 },
];

export const PortForwardPanel: React.FC<Props> = ({
  peerId,
  savedRules,
  activeForwards,
  tunnelReady,
  compact = false,
  onSaveRules,
  onStartForward,
  onStopForward,
}) => {
  const [label, setLabel] = useState("");
  const [localPort, setLocalPort] = useState("");
  const [remotePort, setRemotePort] = useState("");
  const [busyPort, setBusyPort] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copiedPort, setCopiedPort] = useState<number | null>(null);

  const activeByLocal = new Map(activeForwards.map((f) => [f.local_port, f]));

  async function handleAdd(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    const lp = Number(localPort);
    const rp = Number(remotePort);
    if (!Number.isInteger(lp) || lp < 1 || lp > 65535) {
      setError("Local port must be 1–65535");
      return;
    }
    if (!Number.isInteger(rp) || rp < 1 || rp > 65535) {
      setError("Remote port must be 1–65535");
      return;
    }
    if (savedRules.some((r) => r.local_port === lp)) {
      setError(`Local port ${lp} already exists`);
      return;
    }
    const next: SavedForwardRule[] = [
      ...savedRules,
      {
        id: `${lp}-${rp}-${Date.now()}`,
        label: label.trim() || `Port ${rp}`,
        local_port: lp,
        remote_port: rp,
        auto_start: true,
      },
    ];
    try {
      await onSaveRules(peerId, next);
      if (tunnelReady) {
        await onStartForward(lp, rp);
      }
      setLabel("");
      setLocalPort("");
      setRemotePort("");
    } catch (err) {
      setError(String(err));
    }
  }

  async function applyPreset(preset: (typeof QUICK_PRESETS)[number]) {
    setError(null);
    if (savedRules.some((r) => r.local_port === preset.local)) {
      setLabel(preset.label);
      setLocalPort(String(preset.local));
      setRemotePort(String(preset.remote));
      return;
    }
    const next: SavedForwardRule[] = [
      ...savedRules,
      {
        id: `${preset.local}-${preset.remote}-${Date.now()}`,
        label: preset.label,
        local_port: preset.local,
        remote_port: preset.remote,
        auto_start: true,
      },
    ];
    try {
      await onSaveRules(peerId, next);
      if (tunnelReady) {
        await onStartForward(preset.local, preset.remote);
      }
    } catch (err) {
      setError(String(err));
    }
  }

  async function toggleRule(rule: SavedForwardRule) {
    if (!tunnelReady) return;
    setError(null);
    setBusyPort(rule.local_port);
    try {
      if (activeByLocal.has(rule.local_port)) {
        await onStopForward(rule.local_port);
      } else {
        await onStartForward(rule.local_port, rule.remote_port);
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setBusyPort(null);
    }
  }

  async function deleteRule(rule: SavedForwardRule) {
    setError(null);
    if (activeByLocal.has(rule.local_port)) {
      await onStopForward(rule.local_port);
    }
    await onSaveRules(
      peerId,
      savedRules.filter((r) => r.id !== rule.id),
    );
  }

  function copyAddress(port: number) {
    navigator.clipboard.writeText(`127.0.0.1:${port}`).catch(() => {});
    setCopiedPort(port);
    setTimeout(() => setCopiedPort(null), 1500);
  }

  return (
    <div className={`pf-panel ${compact ? "is-compact" : ""}`}>
      <div className="pf-header">
        <div className="pf-title-group">
          <Network size={15} className="pf-icon" />
          <h3>Port Forwarding</h3>
          <span className="pf-badge">
            {tunnelReady
              ? `${activeForwards.length} active`
              : `${savedRules.length} saved`}
          </span>
        </div>
        {!compact && (
          <div className="pf-presets">
            {QUICK_PRESETS.map((p) => (
              <button
                key={p.label}
                type="button"
                className="chip-btn"
                onClick={() => applyPreset(p)}
                title={`127.0.0.1:${p.local} → remote :${p.remote}`}
              >
                + {p.label}
              </button>
            ))}
          </div>
        )}
      </div>

      <form className="pf-form" onSubmit={handleAdd}>
        <input
          type="text"
          className="input-field pf-label-input"
          placeholder="Label (e.g. SSH)"
          value={label}
          onChange={(e) => setLabel(e.target.value)}
        />
        <input
          type="number"
          className="input-field pf-port-input mono"
          placeholder="Local"
          min={1}
          max={65535}
          value={localPort}
          onChange={(e) => setLocalPort(e.target.value)}
        />
        <ArrowRight size={14} className="pf-arrow" />
        <input
          type="number"
          className="input-field pf-port-input mono"
          placeholder="Remote"
          min={1}
          max={65535}
          value={remotePort}
          onChange={(e) => setRemotePort(e.target.value)}
        />
        <button type="submit" className="btn-secondary pf-add-btn">
          <Plus size={14} />
          <span>Add</span>
        </button>
      </form>

      {error && <div className="inline-error">{error}</div>}

      {savedRules.length === 0 ? (
        <div className="pf-empty">
          Map any remote localhost port (SSH, Dev Server, RDP) to your local
          machine over Waystone&apos;s encrypted P2P/TURN tunnel.
        </div>
      ) : (
        <div className="pf-list">
          {savedRules.map((rule) => {
            const live = activeByLocal.get(rule.local_port);
            const isRunning = Boolean(live);
            const isBusy = busyPort === rule.local_port;
            return (
              <div
                key={rule.id}
                className={`pf-row ${isRunning ? "is-running" : ""}`}
              >
                <div className="pf-row-main">
                  <span
                    className={`status-dot ${isRunning ? "online" : "idle"}`}
                  />
                  <span className="pf-row-label">{rule.label}</span>
                  <span className="pf-row-mapping mono">
                    127.0.0.1:{rule.local_port}
                    <ArrowRight size={11} />:{rule.remote_port}
                  </span>
                </div>
                <div className="pf-row-actions">
                  {isRunning && (
                    <span className="pf-conn-count mono">
                      {live!.active_connections} conn
                    </span>
                  )}
                  <button
                    type="button"
                    className="icon-btn"
                    title="Copy local address"
                    onClick={() => copyAddress(rule.local_port)}
                  >
                    {copiedPort === rule.local_port ? (
                      <Check size={13} />
                    ) : (
                      <Copy size={13} />
                    )}
                  </button>
                  {tunnelReady && (
                    <button
                      type="button"
                      className="icon-btn"
                      disabled={isBusy}
                      title={isRunning ? "Stop forward" : "Start forward"}
                      onClick={() => toggleRule(rule)}
                    >
                      {isRunning ? <Square size={12} /> : <Play size={12} />}
                    </button>
                  )}
                  <button
                    type="button"
                    className="icon-btn danger"
                    title="Remove rule"
                    onClick={() => deleteRule(rule)}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
};
