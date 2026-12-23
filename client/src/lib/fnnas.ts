// 飞牛 fnOS 统一网关中间层前端适配接口。
// 所有请求均使用相对路径，自动兼容直接访问 `/` 与统一网关子路径 `/app/airhand/`。
import type { SavedDevice } from "./api";

export const OFFICIAL_RELAY_HOST = "39.105.40.56";
export const OFFICIAL_RELAY_PORT = 4433;
export const OFFICIAL_RELAY_ADDRESS = `${OFFICIAL_RELAY_HOST}:${OFFICIAL_RELAY_PORT}`;
export const OFFICIAL_RELAY_FINGERPRINT =
  "5c1e5ad85089bfa938b8b7f5008076c42ad6dfe3aee5e623300ef93d0efa8fbe";

export type FnnasRelayMode = "official" | "local" | "custom";

export interface FnnasIdentity {
  authenticated: boolean;
  userId: string;
  username: string;
  isAdmin: boolean;
}

export interface FnnasRelayConfig {
  mode: FnnasRelayMode;
  port: number;
  externalHost: string;
  customAddress: string;
  customFingerprint: string;
  maxSessions: number;
  maxFileSize: string;
}

export interface FnnasHostAddress {
  ip: string;
  interfaceName: string;
  family: "ipv4" | "ipv6";
  address: string;
}

export interface FnnasRelayStatus {
  available: boolean;
  config: FnnasRelayConfig;
  running: boolean;
  activeAddress: string;
  activeFingerprint: string;
  officialAddress: string;
  officialFingerprint: string;
  localFingerprint: string | null;
  hostAddresses: FnnasHostAddress[];
  error: string | null;
}

export const TRUST_FNOS_DEVICES_KEY = "airhand.fnnas.trustDevices";

export function loadTrustFnosDevices(): boolean {
  try {
    const v = globalThis.localStorage?.getItem(TRUST_FNOS_DEVICES_KEY);
    if (v === "0" || v === "false") return false;
    return true; // 默认开启
  } catch {
    return true;
  }
}

export function saveTrustFnosDevices(enabled: boolean): void {
  try {
    globalThis.localStorage?.setItem(TRUST_FNOS_DEVICES_KEY, enabled ? "1" : "0");
  } catch {
    /* ignore */
  }
}

function apiUrl(path: string): string {
  return new URL(path.replace(/^\/+/, ""), location.href).href;
}

export async function fetchFnnasIdentity(): Promise<FnnasIdentity | null> {
  try {
    const r = await fetch(apiUrl("api/fnnas/identity"), { credentials: "same-origin" });
    if (!r.ok) return null;
    return (await r.json()) as FnnasIdentity;
  } catch {
    return null;
  }
}

export async function fetchFnnasDevices(): Promise<{
  supported: boolean;
  devices: SavedDevice[];
}> {
  try {
    const r = await fetch(apiUrl("api/fnnas/devices"), { credentials: "same-origin" });
    if (!r.ok) return { supported: false, devices: [] };
    const data = (await r.json()) as { devices?: SavedDevice[] };
    return { supported: true, devices: Array.isArray(data.devices) ? data.devices : [] };
  } catch {
    return { supported: false, devices: [] };
  }
}

export async function saveFnnasDevices(devices: SavedDevice[]): Promise<boolean> {
  try {
    const r = await fetch(apiUrl("api/fnnas/devices"), {
      method: "PUT",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ devices }),
    });
    return r.ok;
  } catch {
    return false;
  }
}

export async function fetchFnnasRelayStatus(): Promise<FnnasRelayStatus | null> {
  try {
    const r = await fetch(apiUrl("api/fnnas/relay"), { credentials: "same-origin" });
    if (!r.ok) return null;
    return (await r.json()) as FnnasRelayStatus;
  } catch {
    return null;
  }
}

export async function updateFnnasRelayConfig(
  cfg: Partial<FnnasRelayConfig>,
): Promise<FnnasRelayStatus> {
  const r = await fetch(apiUrl("api/fnnas/relay"), {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(cfg),
  });
  if (!r.ok) {
    const text = await r.text().catch(() => "");
    throw new Error(text || `HTTP ${r.status}`);
  }
  return (await r.json()) as FnnasRelayStatus;
}
