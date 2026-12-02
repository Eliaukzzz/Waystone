import React, { useState } from "react";
import {
  ArrowRight,
  Check,
  Copy,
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
    <div className={`pf-ledger ${compact ? "is-compact" : ""}`}>
      <div className="pf-header">
        <div className="pf-title-group">
          <h3 className="mono">PORT FORWARDING</h3>
          <span className="pf-count mono">
            {tunnelReady
              ? `${activeForwards.length} ACTIVE`
              : `${savedRules.length} SAVED`}
          </span>
        </div>
        {!compact && (
          <div className="pf-presets">
            {QUICK_PRESETS.map((p) => (
              <button
                key={p.label}
                type="button"
                className="preset-trigger mono"
                onClick={() => applyPreset(p)}
                title={`127.0.0.1:${p.local} → remote :${p.remote}`}
              >
                +{p.label}
              </button>
            ))}
          </div>
        )}
      </div>

      <form className="pf-form" onSubmit={handleAdd}>
        <input
          type="text"
          className="input-field pf-label-input"
          placeholder="Label (e.g. SSH, Postgres)"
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
        <ArrowRight size={13} className="pf-arrow" />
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
          <Plus size={13} />
          <span>Add</span>
        </button>
      </form>

      {error && <div className="inline-error">{error}</div>}

      {savedRules.length === 0 ? (
        <div className="pf-empty">
          Expose any remote localhost TCP port (SSH, Dev Server, RDP) on{" "}
          <code>127.0.0.1</code> over Waystone&apos;s encrypted tunnel.
        </div>
      ) : (
        <div className="pf-table">
          <div className="pf-table-head mono">
            <span>SERVICE</span>
            <span>LOCAL BIND</span>
            <span>REMOTE</span>
            <span className="align-right">ACTIONS</span>
          </div>
          {savedRules.map((rule) => {
            const live = activeByLocal.get(rule.local_port);
            const isRunning = Boolean(live);
            const isBusy = busyPort === rule.local_port;
            return (
              <div
                key={rule.id}
                className={`pf-row ${isRunning ? "is-running" : ""}`}
              >
                <div className="pf-cell-service">
                  <span className={`led ${isRunning ? "online" : "idle"}`} />
                  <span className="pf-row-label">{rule.label}</span>
                  {isRunning && (
                    <span className="pf-conn-count mono">
                      {live!.active_connections} conn
                    </span>
                  )}
                </div>

                <div className="pf-cell-bind mono">
                  127.0.0.1:{rule.local_port}
                </div>

                <div className="pf-cell-remote mono">
                  <ArrowRight size={11} className="pf-row-arrow" />
                  <span>:{rule.remote_port}</span>
                </div>

                <div className="pf-row-actions">
                  <button
                    type="button"
                    className="icon-btn"
                    title="Copy 127.0.0.1 address"
                    onClick={() => copyAddress(rule.local_port)}
                  >
                    {copiedPort === rule.local_port ? (
                      <Check size={12} />
                    ) : (
                      <Copy size={12} />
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
                      {isRunning ? <Square size={11} /> : <Play size={11} />}
                    </button>
                  )}
                  <button
                    type="button"
                    className="icon-btn danger"
                    title="Remove rule"
                    onClick={() => deleteRule(rule)}
                  >
                    <Trash2 size={12} />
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
