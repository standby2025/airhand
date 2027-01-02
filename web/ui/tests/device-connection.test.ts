import assert from "node:assert/strict";
import { test } from "node:test";
import { loadModule } from "./helpers/sandbox.ts";
import { presets, storeHarness } from "./helpers/store.ts";
import { bestCodec } from "../src/lib/codec.ts";
import { extensionResolution, followsScreen, lanTarget, requestsPairing, validPairing } from "../src/lib/connection-form.ts";
import * as devices from "../src/lib/devices.ts";

const a = {
  server: "a:4433", code: "123456", alias: "Studio", name: "PC", os: "Windows 11", lastUsed: 1,
  resume: [1, 2], hostKey: "aa", autoPrivacy: true, autoHostMute: true, mouse: "game",
  quality: { fps: 55, bitrateKbps: 12345, maxShort: 1080, adaptive: false, codec: "h264" },
};
const b = { ...a, server: "b:4433", name: "Mac", alias: null, resume: [3, 4], hostKey: "bb", quality: null };
const extension = { width: 1440, height: 900, follow: true, position: "below" };
const manual = {
  code: "987654", pairing: "012345", mode: "extension", preset: "saver",
  resolution: { local: false, width: "20", height: "", position: "left" },
  resolutionError: true, error: { kind: "pairingFailed" },
};

// 与 session.test.ts 一样执行实际模块，只替换浏览器、网络和懒加载的会话。手动完成每次握手。
function harness() {
  const api = {};
  const calls: any[] = [];
  class RemoteSession {
    kind = "desktop";
    id = `s${calls.length}`;
    result = Promise.withResolvers<void>();
    sid = 1;
    state = "live";
    notifications: (string | number)[] = [];
    constructor(target: any, code: string, settings: object | null, saved: any, pairing: string | null, mode: string, extension: object) {
      Object.assign(this, target, { code, settings, saved, pairing, mode, initialMode: mode, extension,
        hostName: saved?.name ?? "New", hostOs: saved?.os ?? "", resumeToken: saved?.resume, hostKey: saved?.hostKey });
      calls.push(this);
    }
    open() { return this.result.promise; }
    setVisible() {}
    setForeground() {}
    serverConnected() { this.notifications.push("connected"); }
    hostOnline(code: number) { this.notifications.push(code); }
    dispose() { this.state = "closed"; }
  }
  class TerminalSession extends RemoteSession {
    kind = "terminal";
    constructor(target: any, code: string, saved: any, pairing: string | null) {
      super(target, code, null, saved, pairing, "terminal", undefined);
    }
  }
  const state = storeHarness(api);
  const actions = loadModule("actions", {
    ...state, ...presets, api, devices, bestCodec, RemoteSession, loadTerminal: async () => ({ TerminalSession }),
    toProblem: (e: unknown) => e, extensionResolution, followsScreen, lanTarget, requestsPairing, validPairing, localScreen: async () => extension,
  }, "openDevice", "connectManual", "cancelConnect", "retryDevice", "openRemoteApp", "setDeviceQuality", "forgetDevice", "restoreDevice");
  const { store } = state;
  store.setApp({ server: a.server });
  store.get().relay.status = { state: "connected" };
  store.setDecoders(["h264", "h265"]);
  store.setDevices([a, b]);
  store.patchDraft(manual);
  return { ...actions, store, api, calls, observeServer: state.observeServer };
}

test("forget disconnects only the matching target and fences late grant, retry and undo", async () => {
  const h = harness();
  for (const mode of ["terminal", "desktop"]) {
    const opening = h.openDevice(a, mode);
    await new Promise<void>((resolve) => setImmediate(resolve));
    h.calls.at(-1).result.resolve();
    await opening;
  }
  const pending = h.openDevice(a, "application");
  h.forgetDevice(a);
  h.calls.at(-1).result.resolve();
  await pending;
  assert.equal(h.store.get().sessions.length, 0);
  for (const s of h.calls) {
    assert.equal(s.state, "closed");
    s.onConnected?.(s);
  }
  assert.deepEqual([...h.store.get().devices], [b]);
  const replacement = { ...a, hostKey: "new" };
  h.store.setDevices([replacement, b]);
  h.restoreDevice(a);
  assert.equal(h.store.get().devices[0], replacement);
});

test("LAN-only consoles clear stale code and pairing inputs; replacement sockets revoke old targets", async () => {
  const h = harness();
  const address = "192.168.0.23:4434";
  let status!: (s: object) => void;
  Object.assign(h.api, {
    lanTargets: [address],
    serverStatus: async () => ({ state: "connected" }),
    onServerStatus(cb: typeof status) { status = cb; return () => {}; },
    onHostOnline() { return () => {}; },
  });
  const stop = h.observeServer();
  h.store.setApp({ server: devices.LAN_SERVER });
  await Promise.resolve();
  const draft = h.store.get().draft;
  assert.deepEqual([draft.lan, draft.code, draft.pairing, draft.error], [true, "", "", null]);
  assert.equal(devices.targetReady(devices.LAN_SERVER, h.store.get().relay), true);
  h.store.patchDraft({ code: "192.168.0", mode: "desktop" });
  status({ state: "connecting" });
  assert.equal(h.store.get().draft.code, "192.168.0", "relay retries must not discard partial input");
  h.store.patchDraft({ code: "192.168.0.23", pairing: "001122" });
  status({ state: "disconnected", reason: { kind: "consoleLost" } });
  assert.equal(devices.targetReady(devices.LAN_SERVER, h.store.get().relay), false);
  await h.connectManual();
  h.store.setDeviceConnection({ server: devices.LAN_SERVER, code: address, error: { kind: "pairingRequired" } });
  Object.assign(h.api, { lanTargets: ["192.168.0.24:4434"] });
  status({ state: "connected" });
  const next = h.store.get().draft;
  assert.deepEqual([next.lan, next.code, next.pairing, next.error.kind], [true, "", "", "lanDenied"]);
  assert.equal(h.store.get().deviceConnection.error.kind, "lanDenied");
  h.cancelConnect();
  await h.connectManual();
  assert.equal(h.calls.length, 0);
  stop();
});

test("manual LAN pairing and saved-device modes keep a separate host pin without relay availability", async () => {
  const h = harness();
  const relay = h.store.get().relay;
  const address = "[fd00::42]:4434";
  relay.status = { state: "disconnected", reason: { kind: "serverUnreachable" } };
  h.store.patchDraft({ lan: true, mode: "desktop", code: " FD00:0::42 ", pairing: "", error: null });
  await h.connectManual();
  assert.equal(h.calls.length, 0, "disabled by default");
  relay.lanTargets = [address];
  assert.equal(devices.targetReady(relay.server, relay), false);
  assert.equal(devices.targetReady(devices.LAN_SERVER, relay), true);
  const first = h.connectManual();
  assert.equal(h.calls[0].saved, undefined);
  h.calls[0].result.reject({ kind: "pairingRequired" });
  await first;
  assert.equal(h.store.get().draft.error.kind, "pairingRequired");
  assert.equal(h.store.get().draft.code, address);
  h.store.patchDraft({ pairing: "001122" });
  const pair = h.connectManual();
  const session = h.calls[1];
  assert.deepEqual([session.server, session.code, session.pairing], [devices.LAN_SERVER, address, "001122"]);
  assert.equal(session.link, h.api);
  session.hostKey = "cc";
  session.result.resolve();
  await pair;
  const saved = h.store.get().devices[0];
  assert.deepEqual([saved.server, saved.code, saved.hostKey, saved.resume], [devices.LAN_SERVER, address, "cc", null]);
  assert.equal(h.store.get().devices.find((d: any) => d.server === a.server).hostKey, "aa");
  assert.equal(devices.matchDevice(saved, "FD00::42"), true);
  assert.equal(h.store.get().draft.lan, true);
  assert.equal(h.store.get().draft.pairing, "");
  h.store.remove(session.id);
  for (const mode of ["desktop", "viewOnly", "application", "extension", "terminal"]) {
    const opening = h.openDevice(saved, mode, mode === "extension" ? extension : undefined);
    await new Promise<void>((resolve) => setImmediate(resolve));
    const s = h.calls.at(-1);
    assert.deepEqual([s.server, s.code, s.mode, s.saved.hostKey, s.saved.resume, s.pairing],
      [devices.LAN_SERVER, address, mode, "cc", null, null]);
    s.result.resolve();
    await opening;
    h.store.remove(s.id);
  }
  relay.lanTargets = [];
  await h.openDevice(saved, "desktop");
  assert.equal(h.calls.length, 7);
});

test("标签建立前也转发设备上线和中转重连；取消或失败后不转发，加入标签后只发一次", async () => {
  const h = harness();
  let status!: (value: object) => void, online!: (code: number) => void;
  Object.assign(h.api, {
    serverStatus: async () => ({ state: "connected" }),
    onServerStatus(cb: typeof status) { status = cb; return () => {}; },
    onHostOnline(cb: typeof online) { online = cb; return () => {}; },
  });
  const stop = h.observeServer();
  const notify = () => {
    online(123456);
    status({ state: "connecting" });
    status({ state: "connected" });
    status({ state: "connected" });
  };
  const first = h.openDevice(a, "desktop");
  const desktop = h.calls[0];
  notify();
  assert.equal(h.store.get().sessions.length, 0);
  assert.deepEqual(desktop.notifications, [123456, "connected"]);
  h.cancelConnect();
  notify();
  assert.equal(desktop.notifications.length, 2);

  const next = h.openDevice(a, "terminal");
  await new Promise<void>((resolve) => setImmediate(resolve));
  const terminal = h.calls[1];
  desktop.result.resolve();
  await first;
  notify();
  assert.deepEqual(terminal.notifications, [123456, "connected"], "迟到的旧连接不取消新连接的通知");
  terminal.result.resolve();
  await next;
  notify();
  assert.deepEqual(terminal.notifications, [123456, "connected", 123456, "connected"]);
  h.store.remove(terminal.id);

  const failed = h.openDevice(a, "viewOnly");
  h.calls[2].result.reject({ kind: "hostBusy", recovery: { action: "stop" } });
  await failed;
  notify();
  assert.deepEqual(h.calls[2].notifications, []);
  assert.equal(terminal.notifications.length, 4);
  stop();
});

test("五种设备连接直接使用对应服务器、凭证与偏好；发起、成功、回主页都不改手动草稿", async () => {
  for (const mode of ["desktop", "viewOnly", "terminal", "extension", "application"]) {
    const h = harness();
    const draft = h.store.get().draft;
    h.store.subscribe(() => assert.equal(h.store.get().draft, draft, mode));
    const size = mode === "extension" ? extension : undefined;
    const opened = h.openDevice(a, mode, size);
    await new Promise<void>((resolve) => setImmediate(resolve));
    const request = h.store.get().deviceConnection;
    assert.deepEqual([request.server, request.code, request.mode], [a.server, a.code, mode]);
    const s = h.calls[0];
    assert.equal(s.link, h.api);
    assert.equal(s.saved, a);
    assert.equal(s.settings, mode === "terminal" ? null : a.quality);
    assert.equal(s.pairing, null);
    assert.equal(s.mode, mode);
    assert.equal(s.extension, size);
    assert.equal(h.store.get().relay.server, a.server);
    s.result.resolve();
    await opened;
    assert.equal(h.store.get().view, s.id);
    assert.equal(h.store.get().deviceConnection, null);
    assert.equal(h.store.get().devices[0].quality, a.quality);
    h.store.goHome();
    h.store.remove(s.id);
    assert.equal(h.store.get().draft, draft);
  }
});

test("只认当前中转的记录；只开过终端的设备用默认画质", async () => {
  const h = harness();
  await h.openDevice(b, "desktop");
  assert.equal(h.calls.length, 0);
  const terminal = { ...b, code: "888888", server: a.server };
  h.store.setDevices([a, b, terminal]);
  const draft = h.store.get().draft;
  const opened = h.openDevice(terminal, "viewOnly");
  const s = h.calls[0];
  assert.equal(s.link, h.api);
  assert.equal(s.saved, terminal);
  assert.deepEqual([s.settings.fps, s.settings.bitrateKbps, s.settings.codec], [30, 4000, "h265"]);
  s.result.resolve();
  await opened;
  assert.equal(h.store.get().sessions.length, 1);
  assert.equal(h.store.get().draft, draft);
});

test("配对错误、重试与取消只属于原设备，新的尝试不受迟到回包影响", async () => {
  const h = harness();
  const draft = h.store.get().draft;
  const first = h.openDevice(a, "extension", extension);
  h.calls[0].result.reject({ kind: "hostKeyChanged" });
  await first;
  const prompt = h.store.get().deviceConnection;
  assert.equal(prompt.error.kind, "hostKeyChanged");
  assert.equal(h.store.get().draft, draft);
  await h.retryDevice(prompt, "123");
  assert.equal(h.calls.length, 1);
  const retry = h.retryDevice(prompt, "001122");
  assert.equal(h.calls[1].pairing, "001122");
  assert.equal(h.calls[1].extension, extension);
  assert.equal(h.calls[1].saved, a);
  h.calls[1].result.reject({ kind: "pairingFailed" });
  await retry;
  assert.equal(h.store.get().deviceConnection.error.kind, "pairingFailed");
  assert.ok(!JSON.stringify(h.store.get().deviceConnection).includes("001122"));
  await h.retryDevice(prompt, "123456");
  assert.equal(h.calls.length, 2, "旧配对框不能向新请求提交配对码");
  h.cancelConnect();
  const aborted = h.openDevice(a, "terminal");
  h.cancelConnect();
  await aborted;
  assert.equal(h.calls.length, 2, "取消加载中的终端不创建会话");
  const late = h.openDevice(a, "desktop");
  h.cancelConnect();
  const next = h.openDevice(a, "viewOnly");
  h.calls[2].result.reject({ kind: "hostBusy" });
  await late;
  assert.equal(h.store.get().deviceConnection.mode, "viewOnly");
  assert.equal(h.store.get().deviceConnection.error, null);
  h.calls[3].result.resolve();
  await next;
  assert.equal(h.store.get().draft, draft);
});

test("同设备切回已有桌面，不以控制代替观看，另开应用仍是独立标签", async () => {
  const h = harness();
  const draft = h.store.get().draft;
  h.setDeviceQuality(a, { ...a.quality, fps: 24 });
  const first = h.openDevice(a, "desktop");
  assert.equal(h.calls[0].settings.fps, 24);
  h.calls[0].result.resolve();
  await first;
  h.store.goHome();
  await h.openDevice(a, "desktop");
  assert.equal(h.calls.length, 1);
  assert.equal(h.store.get().view, h.calls[0].id);
  for (const mode of ["viewOnly", "application", "application"]) {
    const opening = mode === "application" ? h.openRemoteApp(h.calls[0]) : h.openDevice(a, mode);
    assert.equal(h.calls.at(-1).mode, mode);
    h.calls.at(-1).result.resolve();
    await opening;
  }
  assert.equal(h.store.get().sessions.length, 4);
  assert.equal(h.store.get().draft, draft);
});

test("没有视频解码器仍能打开终端；等设备上线后更新凭证，不覆盖画质或手动输入", async () => {
  const h = harness();
  const draft = h.store.get().draft;
  h.store.setDecoders([]);
  await h.openDevice(a, "desktop");
  assert.equal(h.calls.length, 0);
  const first = h.openDevice(a, "terminal");
  await new Promise<void>((resolve) => setImmediate(resolve));
  const s = h.calls[0];
  s.sid = null;
  s.state = "waiting";
  s.result.resolve();
  await first;
  assert.equal(h.store.get().view, s.id);
  assert.equal(h.store.get().devices[0], a);
  s.sid = 12;
  s.resumeToken = [9, 8];
  s.onConnected(s);
  assert.equal(h.store.get().devices[0].resume, s.resumeToken);
  assert.equal(h.store.get().devices[0].quality, a.quality);
  assert.equal(h.store.get().devices[1], b);
  assert.equal(h.store.get().draft, draft);
});

test("手动连接仍校验自己的分辨率、使用输入的配对码和画质，失败、取消和成功只更新手动表单", async () => {
  const h = harness();
  h.store.patchDraft({ resolutionError: false });
  await h.connectManual();
  assert.equal(h.calls.length, 0);
  assert.equal(h.store.get().draft.resolutionError, true);
  h.store.patchDraft({ resolution: { local: false, width: "1200", height: "800", position: "left" }, resolutionError: false });
  const first = h.connectManual();
  assert.equal(h.store.get().draft.busy, true);
  assert.equal(h.store.get().deviceConnection, null);
  assert.equal(h.calls[0].code, manual.code);
  assert.equal(h.calls[0].pairing, manual.pairing);
  assert.equal(h.calls[0].extension.position, "left");
  assert.equal(h.calls[0].settings.bitrateKbps, 1200);
  h.calls[0].result.reject({ kind: "pairingRequired" });
  await first;
  assert.equal(h.store.get().draft.error.kind, "pairingRequired");
  assert.equal(h.store.get().draft.pairing, "");
  const cancelled = h.connectManual();
  h.cancelConnect();
  h.calls[1].result.resolve();
  await cancelled;
  assert.equal(h.store.get().draft.busy, false);
  assert.equal(h.store.get().draft.code, manual.code);
  h.store.patchDraft({ mode: "viewOnly", pairing: "111222" });
  const last = h.connectManual();
  h.calls[2].result.resolve();
  await last;
  const { code, pairing, mode, preset, busy } = h.store.get().draft;
  assert.deepEqual({ code, pairing, mode, preset, busy }, { code: "", pairing: "", mode: "viewOnly", preset: "saver", busy: false });
});
