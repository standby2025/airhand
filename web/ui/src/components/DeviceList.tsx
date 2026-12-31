import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { forgetDevice, openDevice, restoreDevice } from "../lib/actions";
import type { DevicePresence, SavedDevice } from "../lib/api";
import { bestCodec } from "../lib/codec";
import {
  currentDevice, devicePlatform, deviceTitle, fmtCode, LAN_SERVER, matchDevice, relativeTime, sameDevice, targetReady, type DeviceId,
} from "../lib/devices";
import { getLang, useT } from "../lib/i18n";
import { sessionStateText } from "../lib/messages";
import { matchPreset, presetName } from "../lib/presets";
import type { RemoteSession } from "../lib/session";
import { isDesktop, store, useSession, useStore } from "../lib/store";
import { DeviceDetails, DEVICE_ICONS } from "./DeviceDetails";
import devicesIllustration from "./devices.svg";
import {
  IconHistory, IconLayers, IconMonitor, IconPlus, IconSearch, IconSettings, IconShield, IconTerminal, IconVolumeOff,
} from "./Icons";

/** 网页版的列表只在本次访问中有效；不为显示历史额外存储设备数据。 */
export function DeviceList() {
  const t = useT();
  const relay = useStore((s) => s.relay);
  const allDevices = useStore((s) => s.devices);
  const devicesSaved = useStore((s) => s.devicesSaved);
  const devices = allDevices.filter((d) => currentDevice(d, relay));
  const [presence, setPresence] = useState<DevicePresence>(() => new Map());
  useLayoutEffect(() => {
    if (!relay.server || relay.server === LAN_SERVER) {
      setPresence(new Map());
      return;
    }
    return relay.link.watchDevices(relay.server, allDevices, setPresence);
  }, [relay.link, relay.server, allDevices]);
  const sessions = useStore((s) => s.sessions);
  const busy = useStore((s) => s.draft.busy);
  const disabled = (d: DeviceId) => busy || !targetReady(d.server, relay);
  const online = (d: DeviceId) => d.server === LAN_SERVER ? undefined : presence.get(d.code);
  const videoReady = !!bestCodec(useStore((s) => s.decoders));
  const [query, setQuery] = useState("");
  const [removed, setRemoved] = useState<SavedDevice | null>(null);
  const [selected, setSelected] = useState<DeviceId | null>(null);
  const search = useRef<HTMLInputElement>(null);
  const searchLabel = t(relay.lanTargets.length ? "lan.search" : "devices.search");
  const undo = useRef<HTMLButtonElement>(null);
  const desktops = sessions.filter(isDesktop).filter((s) => s.mode === "desktop");
  const desktop = (d: DeviceId) => desktops.find((s) => sameDevice(s, d));
  const shown = devices.filter((d) => matchDevice(d, query));
  // 只保存标识，不保存可能过时的偏好。重命名后即使不再匹配搜索条件也不关闭详情。
  const detail = selected && devices.find((d) => sameDevice(d, selected));

  useEffect(() => {
    if (!removed) return;
    undo.current?.focus();
    const timer = window.setTimeout(() => setRemoved(null), 6000);
    return () => clearTimeout(timer);
  }, [removed]);

  return (
    <section className="card devices" aria-labelledby="devices-title">
      <header className="card-head">
        <h2 id="devices-title" className="card-title">
          <IconLayers size={22} />{t("devices.recent")}
          {devices.length > 0 && <span className="count">{devices.length}</span>}
        </h2>
        <button type="button" className="icon-btn" title={t("grid.add")} aria-label={t("grid.add")} disabled={busy}
          onClick={store.goHome}><IconPlus size={24} /></button>
      </header>
      {(devices.length > 0 || query) && (
        <search className="device-search">
          <IconSearch size={19} />
          <input type="search" name="devices" ref={search} value={query} autoComplete="off" spellCheck={false}
            placeholder={searchLabel} aria-label={searchLabel}
            onChange={(e) => setQuery(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape" && !e.nativeEvent.isComposing) setQuery("");
            }} />
        </search>
      )}
      {removed && currentDevice(removed, relay) && (
        <div className="undo-bar" role="status">
          <span className="ellipsis">{t("devices.removed", { name: deviceTitle(removed) })}</span>
          <button type="button" ref={undo} className="text-btn" onClick={() => {
            restoreDevice(removed);
            setRemoved(null);
          }}>{t("devices.undo")}</button>
        </div>
      )}
      {shown.length > 0 ? (
        <ul className="device-grid" role="list">
          {shown.map((d) => (
            <DeviceItem key={`${d.server}/${d.code}`} device={d} online={online(d)}
              session={desktop(d)} disabled={disabled(d)} videoReady={videoReady}
              onDetails={() => setSelected({ server: d.server, code: d.code })} />
          ))}
        </ul>
      ) : query ? (
        <div className="devices-empty">
          <p>{t("devices.noMatch")}</p>
          <button type="button" className="text-btn" onClick={() => {
            setQuery("");
            search.current?.focus();
          }}>{t("devices.clearSearch")}</button>
        </div>
      ) : (
        <div className="devices-empty">
          <img src={devicesIllustration} width="252" height="158" alt="" />
          <div>
            <h3>{t("devices.none")}</h3>
          </div>
        </div>
      )}
      {devicesSaved ? (
        <p className="card-foot"><IconShield size={16} />{t("devices.hintWebSaved")}</p>
      ) : (
        <p className="card-foot"><IconHistory size={16} />{t("devices.hintWeb")}</p>
      )}
      {detail && (
        <DeviceDetails key={`${detail.server}/${detail.code}`} device={detail} online={online(detail)}
          session={desktop(detail)} disabled={disabled(detail)}
          onClose={() => {
            setSelected(null);
            if (!shown.includes(detail)) search.current?.focus();
          }}
          onForget={() => {
            setSelected(null);
            forgetDevice(detail);
            setRemoved(detail);
          }} />
      )}
    </section>
  );
}

function DeviceItem({ device, online, session, disabled, videoReady, onDetails }: {
  device: SavedDevice;
  online?: boolean;
  session?: RemoteSession;
  disabled: boolean;
  videoReady: boolean;
  onDetails: () => void;
}) {
  const t = useT();
  useSession(session);
  const title = deviceTitle(device);
  const code = fmtCode(device.code);
  const lan = device.server === LAN_SERVER;
  const platform = session?.hostPlatform ?? devicePlatform(device.os);
  const windowsOrMac = platform === "windows" || platform === "mac";
  const isComputer = platform !== "android" && platform !== "ios";
  const Icon = DEVICE_ICONS[platform];
  const preset = device.quality && matchPreset(device.quality);
  const status = session
    ? session.state === "live" ? t("devices.open") : sessionStateText(session)
    : relativeTime(device.lastUsed, Date.now(), getLang() === "zh" ? "zh-CN" : "en");
  const quality = !session && device.quality && (preset ? presetName(preset) : t("connect.customQuality"));
  const subtitle = [status, quality].filter(Boolean).join(" · ");
  const presenceLabel = !session && online !== undefined ? t(online ? "devices.online" : "devices.offline") : undefined;
  return (
    <li className={`device-item ${session ? "open" : ""}`}>
      <button type="button" className="device-main" aria-haspopup="dialog" onClick={onDetails}
        title={[title, lan && t("lan.title"), code, device.name !== title && device.name, device.os, presenceLabel, subtitle].filter(Boolean).join(" · ")}>
        <span className="avatar"><Icon size={19} /></span>
        <span className="device-meta">
          <span className="device-name ellipsis">{title}</span>
          <span className="device-sub">
            {session ? (
              <span className={`dot ${session.state}`} aria-hidden="true" />
            ) : presenceLabel && (
              <span className={`dot ${online ? "online" : "offline"}`} role="img" aria-label={presenceLabel} title={presenceLabel} />
            )}
            {lan ? <span className="ellipsis">{t("lan.short")} · {code}</span> : <span>{code}</span>}
            {subtitle && <span className="ellipsis">· {subtitle}</span>}
          </span>
        </span>
        {!session && windowsOrMac && device.autoPrivacy && (
          <span className="device-pref-icon" title={t("devices.autoPrivacy")}>
            <IconShield size={14} /><span className="visually-hidden">{t("devices.autoPrivacy")}</span>
          </span>
        )}
        {!session && isComputer && device.autoHostMute && (
          <span className="device-pref-icon" title={t("devices.autoHostMute")}>
            <IconVolumeOff size={14} /><span className="visually-hidden">{t("devices.autoHostMute")}</span>
          </span>
        )}
        <span className="device-settings"><IconSettings size={17} />{t("settings.title")}</span>
      </button>
      <div className="device-quick">
        <button type="button" disabled={(disabled || !videoReady) && (!session || session.state === "closed")}
          aria-label={`${t("connect.desktop")} · ${title}`} onClick={() => void openDevice(device, "desktop")}>
          <IconMonitor size={16} />{t("connect.desktop")}
        </button>
        {isComputer && (
          <button type="button" disabled={disabled} title={t("devices.terminal")}
            aria-label={`${t("connect.terminal")} · ${title}`} onClick={() => void openDevice(device, "terminal")}>
            <IconTerminal size={16} />{t("connect.terminal")}
          </button>
        )}
      </div>
    </li>
  );
}
