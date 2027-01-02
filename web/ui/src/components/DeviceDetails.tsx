import { useId, useLayoutEffect, useRef, useState } from "react";
import { openDevice, renameDevice, setAutoHostMute, setAutoPrivacy, setDeviceQuality } from "../lib/actions";
import type { SavedDevice } from "../lib/api";
import { bestCodec } from "../lib/codec";
import { extensionResolution, followsScreen, type ResolutionDraft } from "../lib/connection-form";
import { devicePlatform, deviceTitle, fmtCode, LAN_SERVER, relativeTime } from "../lib/devices";
import { getLang, useT } from "../lib/i18n";
import { sessionStateText } from "../lib/messages";
import { CODEC_LABEL, DEFAULT_PRESET, matchPreset, PRESETS, presetName, presetSettings } from "../lib/presets";
import type { RemoteSession } from "../lib/session";
import { useSession, useStore } from "../lib/store";
import { ExtensionPositionPicker } from "./ExtensionPositionPicker";
import {
  IconAndroid, IconApple, IconAppWindow, IconCheck, IconClose, IconExtension, IconEye, IconLinux, IconMonitor,
  IconServer, IconTerminal, IconTrash, IconWindows,
} from "./Icons";
import { GlassSelect } from "./LiquidGlass";
import { ResolutionFields, useLocalScreen } from "./ResolutionFields";
import { ToggleRow } from "./SettingsView";

export const DEVICE_ICONS = {
  mac: IconApple, ios: IconApple, windows: IconWindows, linux: IconLinux, android: IconAndroid, unknown: IconMonitor,
};

export function DeviceDetails({ device, online, session, disabled, onClose, onForget }: {
  device: SavedDevice;
  online?: boolean;
  session?: RemoteSession;
  disabled: boolean;
  onClose: () => void;
  onForget: () => void;
}) {
  const t = useT();
  const id = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  useSession(session);
  const codec = bestCodec(useStore((s) => s.decoders));
  const manualBusy = useStore((s) => s.draft.busy);
  const active = useStore((s) => s.sessions.some((item) => item.server === device.server && item.code === device.code));
  const platform = session?.hostPlatform ?? devicePlatform(device.os);
  const Icon = DEVICE_ICONS[platform];
  const windowsOrMac = platform === "windows" || platform === "mac";
  // 发行版名无法识别的 Linux 也允许打开终端和请求静音。
  const computer = platform !== "android" && platform !== "ios";
  const title = deviceTitle(device);
  const status = session ? session.state === "live" ? t("devices.open") : sessionStateText(session)
    : online !== undefined ? t(online ? "devices.online" : "devices.offline") : null;
  const lastUsed = relativeTime(device.lastUsed, Date.now(), getLang() === "zh" ? "zh-CN" : "en");
  const [name, setName] = useState(title);
  const preset = device.quality ? matchPreset(device.quality) : DEFAULT_PRESET;
  const quality = device.quality ?? (codec && presetSettings(DEFAULT_PRESET, codec));
  // 独立扩展屏按这次使用的本地屏幕初始化，不套用普通桌面的虚拟屏或手动连接的设置。
  const screen = useLocalScreen(windowsOrMac);
  const [resolution, setResolution] = useState<ResolutionDraft>({ local: true, width: "", height: "" });
  const [resolutionError, setResolutionError] = useState(false);
  const extend = () => {
    const size = extensionResolution(resolution, screen);
    if (!size) return setResolutionError(true);
    void openDevice(device, "extension", { ...size, follow: followsScreen(resolution), position: resolution.position ?? "right" });
  };

  useLayoutEffect(() => {
    const d = dialog.current!;
    d.showModal();
    return () => d.close();
  }, []);

  return (
    <dialog ref={dialog} className="dialog device-details" aria-labelledby={`${id}-title`}
      {...{ closedby: "any" }} onClose={(e) => { if (!e.currentTarget.open) onClose(); }}>
      <header className="device-heading">
        <span className="avatar"><Icon size={28} /></span>
        <div>
          <h1 id={`${id}-title`}>{title}</h1>
          <p className="device-address">
            {status && <span className="device-sub">
              <span className={`dot ${session?.state ?? (online ? "online" : "offline")}`} />{status}
            </span>}
            {[fmtCode(device.code), device.name !== title && device.name, device.os].filter(Boolean).join(" · ")}
          </p>
        </div>
        <button type="button" className="icon-btn" aria-label={t("session.close")} onClick={() => dialog.current?.close()}>
          <IconClose size={20} />
        </button>
      </header>
      <div className="device-content">
        <section aria-labelledby={`${id}-connect`}>
          <h2 id={`${id}-connect`}>{t("connect.go")}</h2>
          <div className="device-modes">
            <button type="button" disabled={(disabled || !codec) && (!session || session.state === "closed")}
              onClick={() => void openDevice(device, "desktop")}>
              <IconMonitor size={24} />{t("connect.desktop")}
            </button>
            <button type="button" disabled={disabled || !codec} onClick={() => void openDevice(device, "viewOnly")}>
              <IconEye size={24} />{t("connect.viewOnly")}
            </button>
            {computer && (
              <button type="button" disabled={disabled} onClick={() => void openDevice(device, "terminal")}>
                <IconTerminal size={24} />{t("connect.terminal")}
              </button>
            )}
            {windowsOrMac && (
              <button type="button" disabled={disabled || !codec} onClick={extend}>
                <IconExtension size={24} />{t("connect.extension")}
              </button>
            )}
            {platform === "windows" && (
              <button type="button" disabled={disabled || !codec} onClick={() => void openDevice(device, "application")}>
                <IconAppWindow size={24} />{t("connect.application")}
              </button>
            )}
          </div>
          {disabled && !manualBusy && <p className="field-hint" role="status">{t("connect.waitServer")}</p>}
        </section>
        <section>
          <h2>{t("devices.preferences")}</h2>
          <div className="device-preferences">
            <div className="row device-quality">
              <div className="row-text">
                <label className="row-title" htmlFor={`${id}-quality`}>{t("connect.quality")}</label>
                {quality && <p className="row-desc" id={`${id}-quality-desc`}>
                  {CODEC_LABEL[quality.codec]} · {quality.fps} fps · {quality.bitrateKbps / 1000} Mbps
                </p>}
              </div>
              <GlassSelect id={`${id}-quality`} name="device-quality" value={preset ?? "custom"} disabled={!quality}
                aria-describedby={quality ? `${id}-quality-desc` : undefined}
                onChange={(e) => {
                  const p = PRESETS.find((p) => p.id === e.currentTarget.value);
                  if (p && quality) setDeviceQuality(device, presetSettings(p.id, quality.codec));
                }}>
                {!preset && <option value="custom" disabled>{t("connect.customQuality")}</option>}
                {PRESETS.map(({ id }) => <option key={id} value={id}>{presetName(id)}</option>)}
              </GlassSelect>
            </div>
            {windowsOrMac && (
              <ToggleRow title={t("devices.autoPrivacy")} desc={t("devices.autoPrivacyHint")}
                checked={device.autoPrivacy === true} onChange={(on) => setAutoPrivacy(device, on)} />
            )}
            {computer && (
              <ToggleRow title={t("devices.autoHostMute")} desc={t("devices.autoHostMuteHint")}
                checked={device.autoHostMute === true} onChange={(on) => setAutoHostMute(device, on)} />
            )}
          </div>
          {windowsOrMac && (
            <ResolutionFields title={t("devices.extension")} resolution={resolution} resolutionError={resolutionError} busy={false} screen={screen}
              onChange={(next) => { setResolution(next); setResolutionError(false); }}>
              <ExtensionPositionPicker value={resolution.position} disabled={false}
                onChange={(position) => setResolution({ ...resolution, position })} />
            </ResolutionFields>
          )}
        </section>
        <section>
          <h2>{t("devices.manage")}</h2>
          <form className="device-rename" method="post" aria-labelledby={`${id}-rename`} onSubmit={(e) => {
            e.preventDefault();
            renameDevice(device, name);
            setName(name.trim() || device.name || fmtCode(device.code));
          }}>
            <label id={`${id}-rename`} htmlFor={`${id}-name`}>{t("devices.rename")}</label>
            <input id={`${id}-name`} className="text-input" name="device-name" value={name} maxLength={60}
              autoComplete="off" spellCheck={false} enterKeyHint="done" placeholder={device.name || fmtCode(device.code)}
              onChange={(e) => setName(e.currentTarget.value)} />
            <button type="submit" className="ghost-btn" disabled={name === title}>
              <IconCheck size={16} />{t("devices.save")}
            </button>
          </form>
          <div className="device-footer">
            <p className="device-address">
              <IconServer size={16} /><span>{device.server === LAN_SERVER ? t("lan.title") : device.server}
                {lastUsed && ` · ${t("devices.lastUsed", { time: lastUsed })}`}</span>
            </p>
            <button type="button" className="danger-ghost" onClick={onForget}><IconTrash size={16} />{t(active ? "devices.disconnectAndForget" : "devices.forget")}</button>
          </div>
        </section>
      </div>
    </dialog>
  );
}
