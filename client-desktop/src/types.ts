export interface DeviceInfo {
  id: string;
  name: string;
  platform: "windows" | "macos" | "linux" | "ios" | "ipados" | "android" | "other";
  role: "host" | "controller";
  public_key: string;
}

export interface PeerState {
  device: DeviceInfo;
  online: boolean;
  rtt_ms: number | null;
  busy: boolean;
}

export interface ForwardStatus {
  local_port: number;
  remote_port: number;
  active_connections: number;
}

export interface SavedForwardRule {
  id: string;
  label: string;
  local_port: number;
  remote_port: number;
  auto_start: boolean;
}

export type PoolStatus =
  | "unpaired"
  | "connecting"
  | "online"
  | { offline: { reason: string } };

export interface SessionSnapshot {
  session_id: string;
  peer_id: string;
  peer_name: string;
  peer_platform: string;
  headless: boolean;
  codec: string;
  status: "connecting" | "connected" | "reconnecting";
  relayed: boolean;
  rtt_ms: number | null;
  tunnel_ready: boolean;
  forwards: ForwardStatus[];
}

export interface AppSnapshot {
  paired: boolean;
  device_id: string | null;
  device_name: string;
  platform: string;
  endpoint: string | null;
  pool_status: PoolStatus;
  peers: PeerState[];
  session: SessionSnapshot | null;
  saved_forwards: Record<string, SavedForwardRule[]>;
  last_error: string | null;
}

export interface StreamPreset {
  codec: "h264" | "h265";
  width: number;
  height: number;
  fps: 30 | 45 | 60;
  audio: boolean;
}
