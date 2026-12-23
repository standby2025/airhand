// 飞牛 fnOS「设置 → 服务器」中继管理组件：
// 支持 官方中继 / 飞牛本机中继 / 用户自定义 三种模式切换，
// 展示完整证书指纹并提供 HTTP 兼容一键复制，同时枚举飞牛主机所有可用 IP 地址。
import { useCallback, useEffect, useState } from "react";
import { copyText } from "../lib/clipboard";
import {
  fetchFnnasRelayStatus,
  OFFICIAL_RELAY_ADDRESS,
  OFFICIAL_RELAY_FINGERPRINT,
  OFFICIAL_RELAY_PORT,
  updateFnnasRelayConfig,
  type FnnasHostAddress,
  type FnnasRelayMode,
  type FnnasRelayStatus,
} from "../lib/fnnas";
import { useT } from "../lib/i18n";
import { IconCheck, IconCopy, IconRefresh, IconServer, IconWarn } from "./Icons";

function CopyValueButton({ text, label }: { text: string; label?: string }) {
  const t = useT();
  const [copied, setCopied] = useState(false);

  const onCopy = async () => {
    const ok = await copyText(text);
    if (!ok) return;
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };

  return (
    <button
      type="button"
      className={`ghost-btn small fnnas-copy-btn ${copied ? "copied" : ""}`}
      onClick={() => void onCopy()}
      title={t("common.copy")}
      disabled={!text}
    >
      {copied ? <IconCheck size={14} /> : <IconCopy size={14} />}
      <span>{copied ? t("fnnas.relay.copied") : (label ?? t("common.copy"))}</span>
    </button>
  );
}

const DEFAULT_FALLBACK_STATUS: FnnasRelayStatus = {
  available: false,
  config: {
    mode: "official",
    port: OFFICIAL_RELAY_PORT,
    externalHost: "",
    customAddress: "",
    customFingerprint: "",
    maxSessions: 4,
    maxFileSize: "50MiB",
  },
  running: false,
  activeAddress: OFFICIAL_RELAY_ADDRESS,
  activeFingerprint: OFFICIAL_RELAY_FINGERPRINT,
  officialAddress: OFFICIAL_RELAY_ADDRESS,
  officialFingerprint: OFFICIAL_RELAY_FINGERPRINT,
  localFingerprint: null,
  hostAddresses: [],
  error: null,
};

export function FnnasRelayGroup() {
  const t = useT();
  const [status, setStatus] = useState<FnnasRelayStatus>(DEFAULT_FALLBACK_STATUS);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<{ tone: "good" | "bad"; text: string } | null>(null);

  const [mode, setMode] = useState<FnnasRelayMode>("official");
  const [port, setPort] = useState(String(OFFICIAL_RELAY_PORT));
  const [externalHost, setExternalHost] = useState("");
  const [customAddress, setCustomAddress] = useState("");
  const [customFingerprint, setCustomFingerprint] = useState("");

  const syncFromStatus = useCallback((next: FnnasRelayStatus) => {
    setStatus(next);
    setMode(next.config.mode);
    setPort(String(next.config.port || OFFICIAL_RELAY_PORT));
    setExternalHost(next.config.externalHost || "");
    setCustomAddress(next.config.customAddress || "");
    setCustomFingerprint(next.config.customFingerprint || "");
  }, []);

  const refresh = useCallback(async () => {
    setLoading(true);
    setNotice(null);
    const data = await fetchFnnasRelayStatus();
    if (data) {
      syncFromStatus(data);
    } else {
      setStatus(DEFAULT_FALLBACK_STATUS);
    }
    setLoading(false);
  }, [syncFromStatus]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const parsedPort = Math.max(1, Math.min(65535, Number.parseInt(port, 10) || OFFICIAL_RELAY_PORT));

  const displayAddress =
    mode === "official"
      ? status.officialAddress || OFFICIAL_RELAY_ADDRESS
      : mode === "local"
        ? externalHost.trim()
          ? `${externalHost.trim()}:${parsedPort}`
          : `127.0.0.1:${parsedPort}`
        : customAddress.trim();

  const displayFingerprint =
    mode === "official"
      ? status.officialFingerprint || OFFICIAL_RELAY_FINGERPRINT
      : mode === "local"
        ? status.localFingerprint || ""
        : customFingerprint.trim();

  const hostAddresses: FnnasHostAddress[] = status.hostAddresses;

  const handleSave = async () => {
    setSaving(true);
    setNotice(null);
    try {
      const next = await updateFnnasRelayConfig({
        mode,
        port: parsedPort,
        externalHost: externalHost.trim(),
        customAddress: customAddress.trim(),
        customFingerprint: customFingerprint.trim(),
      });
      syncFromStatus(next);
      setNotice({ tone: "good", text: t("fnnas.relay.saved") });
    } catch (err) {
      setNotice({
        tone: "bad",
        text: err instanceof Error ? err.message : t("fnnas.relay.saveFailed"),
      });
    } finally {
      setSaving(false);
    }
  };

  const modes: { id: FnnasRelayMode; label: string; desc: string }[] = [
    {
      id: "official",
      label: t("fnnas.relay.mode.official"),
      desc: t("fnnas.relay.mode.officialDesc"),
    },
    {
      id: "local",
      label: t("fnnas.relay.mode.local"),
      desc: t("fnnas.relay.mode.localDesc"),
    },
    {
      id: "custom",
      label: t("fnnas.relay.mode.custom"),
      desc: t("fnnas.relay.mode.customDesc"),
    },
  ];

  return (
    <section className="group fnnas-relay-group" aria-labelledby="fnnas-relay-title">
      <div className="fnnas-relay-head">
        <h2 className="group-title" id="fnnas-relay-title">
          <IconServer size={15} />
          <span>{t("fnnas.relay.title")}</span>
        </h2>
        <div className="fnnas-relay-head-actions">
          <span className={`status-pill ${status.running ? "good" : mode === "local" ? "warn" : "muted"}`}>
            <span className="dot" />
            {status.running
              ? t("fnnas.relay.state.running")
              : mode === "local"
                ? t("fnnas.relay.state.stopped")
                : mode === "official"
                  ? t("fnnas.relay.mode.official")
                  : t("fnnas.relay.mode.custom")}
          </span>
          <button
            type="button"
            className="ghost-btn small"
            onClick={() => void refresh()}
            disabled={loading || saving}
            title={t("fnnas.relay.refresh")}
          >
            <IconRefresh size={14} />
          </button>
        </div>
      </div>

      <div className="rows">
        <div className="row stack">
          <div className="row-title">{t("fnnas.relay.modeTitle")}</div>
          <div className="choices fnnas-mode-choices" role="radiogroup" aria-label={t("fnnas.relay.modeTitle")}>
            {modes.map((item) => (
              <label key={item.id} className={mode === item.id ? "active" : ""}>
                <input
                  type="radio"
                  name="fnnas-relay-mode"
                  value={item.id}
                  checked={mode === item.id}
                  onChange={() => {
                    setMode(item.id);
                    setNotice(null);
                  }}
                />
                <span>{item.label}</span>
              </label>
            ))}
          </div>
          <p className="row-desc">{modes.find((m) => m.id === mode)?.desc}</p>
        </div>

        {mode !== "custom" && (
          <>
            <div className="row stack">
              <div className="row-title">{t("fnnas.relay.activeAddress")}</div>
              <div className="fnnas-copy-row">
                <code className="mono fnnas-code-box">
                  {displayAddress || t("fnnas.relay.notConfigured")}
                </code>
                <CopyValueButton text={displayAddress} />
              </div>
            </div>

            <div className="row stack">
              <div className="row-title">{t("fnnas.relay.fingerprint")}</div>
              <div className="fnnas-copy-row">
                <code className="mono fnnas-code-box fnnas-fp-box">
                  {displayFingerprint || t("fnnas.relay.fingerprintMissing")}
                </code>
                <CopyValueButton text={displayFingerprint} />
              </div>
              <p className="row-desc">{t("fnnas.relay.fingerprintHint")}</p>
            </div>
          </>
        )}

        {mode === "local" && (
          <>
            <div className="row stack">
              <label className="row-title" htmlFor="fnnas-relay-port">
                {t("fnnas.relay.port")}
              </label>
              <input
                id="fnnas-relay-port"
                type="number"
                min={1}
                max={65535}
                className="text-input mono"
                value={port}
                onChange={(e) => setPort(e.target.value)}
              />
            </div>
            <div className="row stack">
              <label className="row-title" htmlFor="fnnas-relay-ext-host">
                {t("fnnas.relay.externalHost")}
              </label>
              <input
                id="fnnas-relay-ext-host"
                type="text"
                className="text-input mono"
                placeholder="nas.example.com"
                value={externalHost}
                onChange={(e) => setExternalHost(e.target.value)}
                autoComplete="off"
                spellCheck={false}
              />
              <p className="row-desc">{t("fnnas.relay.externalHostHint")}</p>
            </div>
          </>
        )}

        {mode === "custom" && (
          <>
            <div className="row stack">
              <label className="row-title" htmlFor="fnnas-relay-custom-addr">
                {t("fnnas.relay.customAddress")}
              </label>
              <div className="fnnas-copy-row">
                <input
                  id="fnnas-relay-custom-addr"
                  type="text"
                  className="text-input mono"
                  placeholder="relay.example.com:4433"
                  value={customAddress}
                  onChange={(e) => setCustomAddress(e.target.value)}
                  autoComplete="off"
                  spellCheck={false}
                />
                <CopyValueButton text={customAddress.trim()} />
              </div>
            </div>
            <div className="row stack">
              <label className="row-title" htmlFor="fnnas-relay-custom-fp">
                {t("fnnas.relay.customFingerprint")}
              </label>
              <div className="fnnas-copy-row">
                <input
                  id="fnnas-relay-custom-fp"
                  type="text"
                  className="text-input mono"
                  placeholder="SHA-256 hex (64 chars)"
                  value={customFingerprint}
                  onChange={(e) => setCustomFingerprint(e.target.value)}
                  autoComplete="off"
                  spellCheck={false}
                />
                <CopyValueButton text={customFingerprint.trim()} />
              </div>
            </div>
          </>
        )}

        {mode === "local" && (
          <div className="row stack">
            <div className="row-title">{t("fnnas.relay.hostIpsTitle")}</div>
            {hostAddresses.length > 0 ? (
              <div className="fnnas-ip-list">
                {hostAddresses.map((entry) => {
                  const combined = `${entry.family === "ipv6" ? `[${entry.ip}]` : entry.ip}:${parsedPort}`;
                  return (
                    <div className="fnnas-ip-item" key={`${entry.interfaceName}-${entry.ip}`}>
                      <div className="fnnas-ip-meta">
                        <span className="badge">{entry.interfaceName}</span>
                        <code className="mono">{combined}</code>
                      </div>
                      <div className="fnnas-ip-actions">
                        <button
                          type="button"
                          className="text-btn"
                          onClick={() => setExternalHost(entry.ip)}
                        >
                          {t("fnnas.relay.useHost")}
                        </button>
                        <CopyValueButton text={combined} />
                      </div>
                    </div>
                  );
                })}
              </div>
            ) : (
              <p className="row-desc">{t("fnnas.relay.hostIpsEmpty")}</p>
            )}
          </div>
        )}

        {(status.error || notice) && (
          <div className={`row fnnas-relay-notice ${notice?.tone === "good" ? "good" : "bad"}`} role="status">
            {notice?.tone === "good" ? <IconCheck size={15} /> : <IconWarn size={15} />}
            <span>{notice?.text || status.error}</span>
          </div>
        )}

        <div className="row fnnas-relay-footer">
          <span className="row-desc">
            {status.available ? t("fnnas.relay.sidecarReady") : t("fnnas.relay.sidecarMissing")}
          </span>
          <button
            type="button"
            className="primary-btn small"
            onClick={() => void handleSave()}
            disabled={saving || loading || !status.available}
          >
            {saving ? t("fnnas.relay.saving") : t("fnnas.relay.apply")}
          </button>
        </div>
      </div>
    </section>
  );
}
