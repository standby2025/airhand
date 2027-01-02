// 跨组件的操作：连接、最近的设备、标签和全屏。
import { toProblem, type QualitySettings, type SavedDevice } from "./api";
import { api } from "./browser";
import { bestCodec } from "./codec";
import { extensionResolution, followsScreen, lanTarget, requestsPairing, validPairing, type ExtensionChoice } from "./connection-form";
import * as devices from "./devices";
import { pageFullscreen } from "./keyboard-lock";
import { localScreen } from "./local-screen";
import { DEFAULT_PRESET, presetSettings } from "./presets";
import { RemoteSession } from "./session";
import {
  emptyDraft, isDesktop, store, type ConnectionMode, type DeviceConnection, type Session, type SessionRequest,
} from "./store";
import type { TerminalSession } from "./terminal";

export { fmtCode } from "./devices";

/** 仅从连接表单发起：目标、模式、画质、扩展屏和配对码都来自用户当前的输入。 */
export async function connectManual() {
  const st = store.get();
  const { lan, mode, preset, pairing, resolution } = st.draft;
  const { relay } = st;
  const server = lan ? devices.LAN_SERVER : relay.server;
  if (st.deviceConnection || st.draft.busy || !devices.targetReady(server, relay)
    || (!lan && server === devices.LAN_SERVER)) return;
  const code = lan ? lanTarget(st.draft.code, relay.lanTargets) : st.draft.code;
  if (!code) return;
  const codec = bestCodec(st.decoders);
  let extension: ExtensionChoice | undefined;
  if (mode === "extension") {
    const follow = followsScreen(resolution);
    const screen = resolution.local || follow ? await localScreen() : undefined;
    if (store.get().draft !== st.draft || store.get().view !== st.view || store.get().deviceConnection) return;
    const size = extensionResolution(resolution, screen);
    if (!size) {
      store.patchDraft({ error: null, resolutionError: true });
      return;
    }
    extension = { ...size, follow, position: resolution.position ?? "right" };
  }
  const settings = mode !== "terminal" && codec ? presetSettings(preset, codec) : null;
  return connect({ server, code, name: "", mode, settings, extension }, "manual", pairing || null);
}

/** 只认当前中转或允许的局域网地址下的最新记录。没有桌面画质（例如只开过终端）时用默认预设。 */
export function openDevice(id: devices.DeviceId, mode: ConnectionMode, extension?: ExtensionChoice) {
  const st = store.get();
  const saved = st.devices.find((d) => devices.sameDevice(d, id));
  if (!saved || !devices.currentDevice(saved, st.relay)) return;
  const codec = bestCodec(st.decoders);
  const settings = mode !== "terminal" && codec ? saved.quality ?? presetSettings(DEFAULT_PRESET, codec) : null;
  return connect({ server: saved.server, code: saved.code, name: devices.deviceTitle(saved), mode, settings, extension }, "device");
}

export function openRemoteApp(s: RemoteSession) {
  return connect({ server: s.server, code: s.code, name: s.hostName, mode: "application", settings: s.settings }, "device");
}

/** 重新配对只提交给发出请求的设备；配对码只交给这一次会话。 */
export function retryDevice(connection: DeviceConnection, pairing: string | null) {
  if (store.get().deviceConnection !== connection || !connection.error) return;
  if (requestsPairing(connection.error.kind) ? !validPairing(pairing ?? "") : pairing !== null) return;
  return connect(connection, "device", pairing);
}

/** 两个入口共用建连和取消机制，不共用进度、错误或输入。 */
async function connect(request: SessionRequest, source: "manual" | "device", pairing: string | null = null) {
  const st = store.get();
  const { server, code, settings, mode, extension } = request;
  if (!devices.currentDevice(request, st.relay) || (st.deviceConnection && st.deviceConnection !== request)) return;
  // 仅观看绝不能复用能操作的标签。同一台电脑的不同应用仍可同时打开。
  const dup = mode !== "application" && st.sessions.filter(isDesktop).find((s) => s.mode === mode && devices.sameDevice(s, request));
  if (dup && dup.state !== "closed") {
    if (st.deviceConnection) store.setDeviceConnection(null);
    store.setView(dup.id);
    return;
  }
  if (store.opening || st.draft.busy || (mode !== "terminal" && !settings) || (mode === "extension" && !extension)) return;
  // 从主页发起新连接，不沿用旧标签里临时切换的播放、被控端静音或防窥。标签内重连仍保留本次选择。
  const saved = st.devices.find((d) => devices.sameDevice(d, request));
  const attempt: { target: SessionRequest; session?: Session } = { target: request };
  store.opening = attempt;
  let s: Session;
  try {
    if (source === "manual") store.patchDraft({ code, busy: true, error: null });
    else store.setDeviceConnection({ ...request, error: null });
    if (dup) store.remove(dup.id);
    if (store.opening !== attempt) return;
    const target = { server, link: st.relay.link };
    if (mode === "terminal") {
      // 终端（xterm.js）按需加载，加载期间仍可取消。
      const { TerminalSession } = await import("./terminal");
      if (store.opening !== attempt) return;
      s = new TerminalSession(target, code, saved, pairing);
    } else {
      s = new RemoteSession(target, code, settings!, saved, pairing, mode, extension);
    }
    attempt.session = s;
    await s.open();
  } catch (e) {
    if (store.opening !== attempt) return;
    store.opening = null;
    attempt.session?.dispose();
    const error = toProblem(e);
    if (source === "manual") store.patchDraft({ busy: false, error, pairing: "" });
    else store.setDeviceConnection({ ...request, error });
    return;
  }
  if (store.opening !== attempt) return;
  store.opening = null;
  store.add(s, source);
  // 等对方上线的会话在连上时再记。
  if (isDesktop(s)) {
    if (s.sid !== null) rememberSession(s);
    s.onConnected = rememberSession;
    s.onSettingsChange = rememberQuality;
    s.onInputSettingsChange = rememberInputSettings;
    s.onDisplaySettingsChange = (patch) => setDevices(devices.patchDevice(store.get().devices, s, patch));
  } else {
    if (s.sid !== null) rememberTerminal(s);
    s.onConnected = rememberTerminal;
  }
}

/** 放弃正在进行的连接，或关闭设备连接错误。 */
export function cancelConnect() {
  const attempt = store.opening;
  store.opening = null;
  attempt?.session?.dispose();
  if (store.get().deviceConnection) store.setDeviceConnection(null);
  else if (attempt) store.patchDraft({ busy: false, error: null, pairing: "" });
}

/** 关闭标签：会话标签 = 断开连接（主页、多屏总览不能关） */
export function closeTab(view: string) {
  if (view === "settings") store.closeSettings();
  else if (view !== "home" && view !== "grid") store.remove(view);
}

// 已连接的设备在未设访问密码时仅保留内存；开启 AIRHAND_WEB_PASSWORD 后持久化脱敏记录。
function setDevices(list: SavedDevice[]) {
  if (list === store.get().devices) return;
  store.setDevices(list);
  void api.saveDevices?.(list)?.catch(() => {});
}

/** 连上了：记下这台电脑（名字、系统、重连凭证、画质、鼠标模式、时间） */
function rememberSession(s: RemoteSession) {
  if (!store.get().sessions.includes(s)) return;
  const seen = {
    server: s.server,
    code: s.code,
    name: s.hostName,
    os: s.hostOs,
    resume: s.resumeToken,
    quality: s.settings,
    hostKey: s.hostKey,
    mouse: s.mode === "desktop" ? s.mouseMode : undefined,
    swapCtrlCommand: s.swapCtrlCommand,
  };
  setDevices(devices.remember(store.get().devices, seen, Date.now()));
}

/** 终端连上了：同样记下这台电脑（画质、鼠标模式这些桌面的偏好不动） */
function rememberTerminal(s: TerminalSession) {
  if (!store.get().sessions.includes(s)) return;
  const seen = {
    server: s.server,
    code: s.code,
    name: s.hostName,
    os: s.hostOs,
    resume: s.resumeToken,
    quality: null,
    hostKey: s.hostKey,
  };
  setDevices(devices.remember(store.get().devices, seen, Date.now()));
}

/** 画质改了：下次用同样的画质连（只更新已经记下的） */
function rememberQuality(s: RemoteSession) {
  setDevices(devices.patchDevice(store.get().devices, s, { quality: s.settings }));
}

/** 输入偏好按设备记住（只更新已经记下的） */
function rememberInputSettings(s: RemoteSession) {
  setDevices(devices.patchDevice(store.get().devices, s, { mouse: s.mouseMode, swapCtrlCommand: s.swapCtrlCommand }));
}

export const renameDevice = (id: devices.DeviceId, name: string) =>
  setDevices(devices.renameDevice(store.get().devices, id, name));
export const setDeviceQuality = (id: devices.DeviceId, quality: QualitySettings) =>
  setDevices(devices.patchDevice(store.get().devices, id, { quality }));
export const setAutoPrivacy = (id: devices.DeviceId, autoPrivacy: boolean) =>
  setDevices(devices.patchDevice(store.get().devices, id, { autoPrivacy }));
export const setAutoHostMute = (id: devices.DeviceId, autoHostMute: boolean) =>
  setDevices(devices.patchDevice(store.get().devices, id, { autoHostMute }));
export function forgetDevice(id: devices.DeviceId) {
  const { deviceConnection, sessions } = store.get();
  if ((store.opening && devices.sameDevice(store.opening.target, id))
    || (deviceConnection && devices.sameDevice(deviceConnection, id))) cancelConnect();
  for (const s of sessions) {
    if (devices.sameDevice(s, id)) store.remove(s.id);
  }
  setDevices(devices.forgetDevice(store.get().devices, id));
}

export function restoreDevice(d: SavedDevice) {
  const list = store.get().devices;
  if (!list.some((current) => devices.sameDevice(current, d))) setDevices(devices.restoreDevice(list, d));
}

/** 清空输入，保留连接方式和画质。 */
export function resetDraft() {
  const { lan, preset, mode, resolution } = store.get().draft;
  store.patchDraft({ ...emptyDraft(), lan, preset, mode, resolution });
}

/** 进入 / 退出网页全屏（包括键盘锁定）。可以重复调用 */
export function applyFullscreen(on: boolean) {
  return pageFullscreen(document).setImmersive(on);
}

export async function toggleFullscreen() {
  const next = !store.get().immersive;
  store.setImmersive(next);
  await applyFullscreen(next);
}
