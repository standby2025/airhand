// 控制台和控制端服务之间的连接（console.ts）和它的 Worker（console-worker.ts）：用假的 Worker / WebSocket 跑真的代码。
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadModule } from "./helpers/sandbox.ts";
import { ACK_INTERVAL_MS, AckCoalescer, ackMessage } from "../src/lib/ack.ts";
import { AvSync } from "../src/lib/avsync.ts";
import { PlaybackMeter } from "../src/lib/video.ts";
import { validControlCode } from "../src/lib/connection-form.ts";
import { LAN_SERVER } from "../src/lib/devices.ts";
import { FILE_ERRORS } from "../src/lib/files.ts";
import * as media from "../src/lib/media.ts";

/** 沙箱里建的对象原型不同，按 JSON 比较 */
const plain = (v: unknown) => JSON.parse(JSON.stringify(v));
const tick = () => new Promise((r) => setTimeout(r, 0));

function linkHarness() {
  const posted: any[] = [];
  let worker: any;
  const sandbox: any = {
    console, JSON, performance, setTimeout, clearTimeout, validControlCode, LAN_SERVER, FILE_ERRORS,
    rivBackend: Promise.resolve(null),
    setInterval: () => 0, clearInterval,
    ConsoleWorker: class {
      onmessage: ((e: { data: unknown }) => void) | null = null;
      constructor() { worker = this; }
      postMessage(m: any) { posted.push(m); }
      terminate() { posted.push({ t: "terminated" }); }
    },
  };
  const { ConsoleLink, LOST } = loadModule("console", sandbox, "ConsoleLink", "LOST");
  const link = new ConsoleLink(() => "ws://example.test/ws");
  const fromWorker = (m: unknown) => worker.onmessage({ data: m });
  const text = (m: unknown) => fromWorker({ t: "text", text: JSON.stringify(m) });
  const sent = () => posted.filter((m) => m.t === "send").map((m) => JSON.parse(m.text));
  return { link, posted, fromWorker, text, sent, LOST };
}

const settings = { fps: 30, bitrateKbps: 4000, maxShort: 1080, adaptive: true, codec: "h264" };
const opts = { mode: { kind: "desktop" }, resume: null, hostKey: "ab".repeat(32), pairing: "482913", settings, audio: true };

test("LAN uses the same socket and session channel while the relay is down, never a relay token or presence", async () => {
  const h = linkHarness();
  const address = "[fd00::20]:4434";
  const allowed = [address, "192.168.1.20:5000"];
  h.fromWorker({ t: "open" });
  h.text({ type: "server", server: "a:4433", state: { state: "connecting" }, lanTargets: allowed });
  h.text({ type: "server", server: "a:4433", state: { state: "disconnected", reason: { kind: "notConnected" } } });
  assert.deepEqual(plain(h.link.lanTargets), allowed);
  const events: object[] = [];
  const opening = h.link.connect(address, { ...opts, resume: Array(16).fill(9), route: "relayOnly" }, { id: 8 },
    (e: object) => events.push(e), true, LAN_SERVER);
  const request = h.sent()[0];
  assert.deepEqual(request, { ...opts, id: 1, ch: 1, cmd: "connectLan", address });
  assert.equal(h.posted.filter((m) => m.t === "open").length, 1);
  assert.deepEqual(plain(h.posted.find((m) => m.t === "bind")), { t: "bind", ch: 1, id: 8 });
  h.text({ type: "event", ch: 1, event: { type: "stats", direct: true } });
  h.text({ type: "reply", id: 1, ok: { sid: 9, code: address, hostKey: opts.hostKey, resume: null } });
  const info = await opening;
  assert.deepEqual([info.sid, info.code, info.hostKey, info.resume], [9, address, opts.hostKey, null]);
  assert.deepEqual(plain(events), [{ type: "stats", direct: true }]);
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  h.link.watchDevices("a:4433", [{ server: LAN_SERVER, code: "123456", resume: Array(16).fill(7) }], () => {});
  assert.deepEqual(h.sent().map((m) => m.cmd), ["connectLan"]);
  h.link.dispose();
});

test("LAN reconnect checks this socket's exact allowed endpoints before binding or sending secrets", async () => {
  const h = linkHarness();
  const address = "10.0.0.8:4434";
  const connect = (code: string) => h.link.connect(code, opts, { id: 1 }, () => {}, false, LAN_SERVER);
  h.fromWorker({ t: "open" });
  h.text({ type: "server", server: LAN_SERVER, state: { state: "connected" }, lanTargets: [address] });
  for (const denied of ["10.0.0.8:4435", "10.0.0.9:4434", "123456"]) {
    await assert.rejects(connect(denied), { kind: "lanDenied" });
  }
  h.link.watchDevices(LAN_SERVER, [{ server: LAN_SERVER, code: "123456", resume: Array(16).fill(7) }], () => {});
  h.fromWorker({ t: "closed" });
  h.fromWorker({ t: "open" });
  await assert.rejects(connect(address), { kind: "consoleLost" });
  h.text({ type: "server", server: LAN_SERVER, state: { state: "connected" }, lanTargets: ["10.0.0.9:4434"] });
  await assert.rejects(connect(address), { kind: "lanDenied" });
  assert.equal(h.sent().length, 0);
  assert.equal(h.posted.some((m) => m.t === "bind"), false);
  h.link.dispose();
});

test("新 WebSocket 在确认目标前或改用另一台中转后，不绑定画面、不重发任何会话凭证", async () => {
  const h = linkHarness();
  h.fromWorker({ t: "open" });
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  const info = h.link.appInfo();
  await tick();
  h.text({ type: "reply", id: h.sent().at(-1).id, ok: { server: "a:4433" } });
  await info;
  h.fromWorker({ t: "closed" });
  h.fromWorker({ t: "open" });
  const connect = (kind: string) => h.link.connect("123456", {
    ...opts, mode: { kind }, automatic: true, resume: Array(16).fill(7),
  }, kind === "terminal" ? null : { id: 9 }, () => {}, false, "a:4433");
  await assert.rejects(connect("desktop"), { kind: "consoleLost" });
  h.text({ type: "server", server: "b:4433", state: { state: "connected" } });
  assert.deepEqual(plain(await h.link.serverStatus()), { state: "disconnected", reason: { kind: "relayChanged" } });
  for (const kind of ["desktop", "terminal", "viewOnly"]) {
    await assert.rejects(connect(kind), { kind: "relayChanged" });
  }
  assert.deepEqual(h.sent().map((m) => m.cmd), ["appInfo"]);
  assert.equal(h.posted.some((m) => m.t === "bind"), false);
  h.link.dispose();
});

test("已收到的成功回复不能在 WebSocket 被替换后恢复旧 sid 的授权", async () => {
  const h = linkHarness();
  h.fromWorker({ t: "open" });
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  const pending = h.link.connect("123456", opts, null, () => {}, true, "a:4433");
  h.text({ type: "reply", id: h.sent()[0].id, ok: { sid: 7 } });
  h.fromWorker({ t: "closed" });
  h.fromWorker({ t: "open" });
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  await assert.rejects(pending, { kind: "consoleLost" });
  await assert.rejects(h.link.offerFiles(7, selection(42)), { kind: "noSession" });
  assert.equal(h.posted.some((m) => m.t === "sid"), false);
  h.link.dispose();
});

test("创建时打开同源连接，释放 Worker 后忽略迟到的消息，不再重连", async () => {
  const h = linkHarness();
  assert.deepEqual(plain(h.posted), [{ t: "open", url: "ws://example.test/ws" }]);
  h.link.dispose();
  h.link.dispose();
  h.fromWorker({ t: "open" });
  h.fromWorker({ t: "closed" });
  await tick();
  assert.deepEqual(h.posted.map((m) => m.t), ["open", "terminated"]);
});

test("销毁控制台时结束所有等待首次连接或回复的 appInfo 请求", async () => {
  for (const connected of [false, true]) {
    const h = linkHarness();
    if (connected) h.fromWorker({ t: "open" });
    const pending = h.link.appInfo();
    await tick();
    h.link.dispose();
    await assert.rejects(pending, (e: unknown) => e === h.LOST);
    await assert.rejects(h.link.appInfo(), (e: unknown) => e === h.LOST);
  }
});

test("设备列表：只订阅本服务器的有效凭证，快照替换且不唤醒等重连的会话", async () => {
  const h = linkHarness();
  await tick();
  h.fromWorker({ t: "open" });
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  h.link.onHostOnline(() => assert.fail("列表变化不能触发重连"));
  const server = "a:4433";
  const resume = Array(16).fill(7);
  const device = { server, code: "123456", resume };
  const saved = [
    { ...device, server: "b:4433", resume: Array(16).fill(8) },
    device, { ...device, code: "234567" }, device,
    { ...device, code: "012345" },
    { ...device, code: "345678", resume: [1] },
    { ...device, code: "456789", resume: Array(16).fill(256) },
    { ...device, code: "567890", resume: null },
  ];
  let current: any[] = [];
  const update = (p: Map<string, boolean>) => { current = plain([...p]); };
  const watch = async () => {
    const stop = h.link.watchDevices(server, saved, update);
    const request = h.sent().at(-1);
    assert.equal(request.cmd, "watchDevices");
    assert.deepEqual(request.devices, [{ code: 123456, resume }, { code: 234567, resume }]);
    return { generation: request.generation, stop };
  };
  const push = (generation: number, online: number[], offline: number[]) =>
    h.text({ type: "devicePresence", generation, online, offline });
  const first = await watch();
  push(first.generation, [123456, 999999], [234567]);
  assert.deepEqual(current, [["123456", true], ["234567", false]]);
  push(first.generation, [], [123456]);
  assert.deepEqual(current, [["123456", false]]);
  push(first.generation, [], []);
  assert.deepEqual(current, []);
  first.stop();
  assert.deepEqual(h.sent().at(-1).devices, []);
  const second = await watch();
  assert.notEqual(first.generation, second.generation);
  push(first.generation, [123456], []);
  assert.deepEqual(current, []);
  push(second.generation, [123456], []);
  assert.deepEqual(current, [["123456", true]]);
  // 本地 WebSocket 还在，但中转掉线了。
  h.text({ type: "server", server, state: { state: "disconnected", reason: { kind: "serverLost" } } });
  assert.deepEqual(h.sent().at(-1).devices, []);
  push(second.generation, [123456], []);
  assert.deepEqual(current, []);
  h.text({ type: "server", server, state: { state: "connected" } });
  await tick();
  const resumed = h.sent().at(-1);
  assert.notEqual(resumed.generation, second.generation);
  push(resumed.generation, [], [123456]);
  assert.deepEqual(current, [["123456", false]]);
  second.stop();
  h.link.dispose();
});

test("主服务器更换：核对当前 WebSocket 的地址，断线清空，重连不接受旧快照", async () => {
  const h = linkHarness();
  await tick();
  const connected = (server: string) => {
    h.fromWorker({ t: "open" });
    h.text({ type: "server", server, state: { state: "connected" } });
  };
  const a = { server: "a:4433", code: "123456", resume: Array(16).fill(1) };
  const b = { server: "b:4433", code: "123456", resume: Array(16).fill(2) };
  let current: any[] = [];
  const update = (p: Map<string, boolean>) => { current = plain([...p]); };
  connected(a.server);
  const stopA = h.link.watchDevices(a.server, [a, b], update);
  assert.deepEqual(h.sent().at(-1).devices, [{ code: 123456, resume: a.resume }]);
  stopA();
  const before = h.sent().length;
  const stopB = h.link.watchDevices(b.server, [a, b], update);
  await tick();
  assert.equal(h.sent().length, before);
  const reconnect = async () => {
    h.fromWorker({ t: "closed" });
    assert.deepEqual(current, []);
    connected(b.server);
    await tick();
    const watch = h.sent().at(-1);
    assert.deepEqual(watch.devices, [{ code: 123456, resume: b.resume }]);
    return watch.generation;
  };
  const generation = await reconnect();
  const event = { type: "devicePresence", generation, online: [123456], offline: [] };
  h.text(event);
  assert.deepEqual(current, [["123456", true]]);
  assert.notEqual(await reconnect(), generation);
  h.text(event);
  assert.deepEqual(current, []);
  stopB();
  h.link.dispose();
});

test("连接：先把 ch 绑到画面上再发 connect，回复之后告诉 Worker sid；事件按 ch 交给会话，结束时解绑", async () => {
  const h = linkHarness();
  await tick();
  assert.deepEqual(plain(h.posted), [{ t: "open", url: "ws://example.test/ws" }]);
  h.fromWorker({ t: "open" });

  const out: any[] = [];
  const canvas = { transferControlToOffscreen: () => ({ offscreen: true }) };
  let layers: string[] = [];
  const view = h.link.view(canvas, {
    size: (stream: number, w: number, hh: number) => out.push(["size", stream, w, hh]),
    rivDecoders: (codecs: string[]) => { layers = codecs; },
    cursor: () => {}, undecodable: () => {}, recovered: () => {}, stats: () => {},
  });
  assert.deepEqual(plain(h.posted.at(-1)), { t: "view", id: view.id, canvas: { offscreen: true } });
  h.fromWorker({ t: "rivDecoders", id: view.id, codecs: ["h265", "h264"] });
  await view.rivReady;
  assert.deepEqual(layers, ["h265", "h264"]);
  h.fromWorker({ t: "size", id: view.id, stream: 0, w: 1920, h: 1080 });
  assert.deepEqual(out, [["size", 0, 1920, 1080]]);
  view.setLayout(0, { w: 1600, h: 900 }, "low");
  assert.deepEqual(plain(h.posted.at(-1)), { t: "layout", id: view.id, stream: 0, area: { w: 1600, h: 900 }, enhance: "low" });
  // 多屏：另一路画面的 canvas 也交给 Worker
  view.addCanvas(1, { transferControlToOffscreen: () => ({ second: true }) });
  assert.deepEqual(plain(h.posted.at(-1)), { t: "canvas", id: view.id, stream: 1, canvas: { second: true } });
  view.setLayout(1, null, "off");
  assert.deepEqual(plain(h.posted.at(-1)), { t: "layout", id: view.id, stream: 1, area: null, enhance: "off" });

  const events: any[] = [];
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  const connected = h.link.connect("123456", opts, view, (ev: any) => events.push(ev), true, "a:4433");
  const bind = h.posted.findIndex((m) => m.t === "bind");
  const send = h.posted.findIndex((m) => m.t === "send");
  assert.ok(bind >= 0 && bind < send, "先绑定，会话的第一批数据可能比回复先到");
  const call = h.sent()[0];
  // 只发送控制码、ch 和 ConnectOptions；剪贴板授权只留在浏览器内。
  assert.deepEqual(call, { id: call.id, cmd: "connect", ...opts, code: "123456", ch: h.posted[bind].ch });
  const ch = call.ch;

  // 回复之前就到的事件
  h.text({ type: "event", ch, event: { type: "clipboard", text: "hi" } });
  h.text({ type: "reply", id: call.id, ok: { sid: 5 } });
  assert.equal((await connected).sid, 5);
  assert.deepEqual(plain(h.posted.at(-1)), { t: "sid", ch, sid: 5 });
  // 别的 ch 的事件不给它
  h.text({ type: "event", ch: ch + 1, event: { type: "clipboard", text: "hi" } });
  assert.deepEqual(events.map((e) => e.type), ["clipboard"]);

  // 高频的不带 id；其它的等回复
  void h.link.command({ cmd: "input", sid: 5, events: [{ type: "releaseAll" }] });
  assert.deepEqual(h.sent().at(-1), { cmd: "input", sid: 5, events: [{ type: "releaseAll" }] });
  const keyframe = h.link.command({ cmd: "keyframe", sid: 5 });
  const k = h.sent().at(-1);
  assert.equal(k.cmd, "keyframe");
  h.text({ type: "reply", id: k.id, err: { kind: "noSession" } });
  await assert.rejects(keyframe, (e: any) => e.kind === "noSession");

  const closed = { type: "closed", reason: { kind: "hostEnded" }, recovery: { action: "stop" } };
  h.text({ type: "event", ch, event: closed });
  assert.deepEqual(events.at(-1), closed);
  assert.deepEqual(plain(h.posted.at(-1)), { t: "unbind", ch });
  // 结束之后的事件不再给它
  h.text({ type: "event", ch, event: { type: "clipboard", text: "hi" } });
  assert.equal(events.length, 2);
});

test("断开会话时解绑；与控制端服务的连接断了：等着的命令失败，会话收到可以重试的 closed，然后重连", async () => {
  const h = linkHarness();
  await tick();
  h.fromWorker({ t: "open" });
  const statuses: any[] = [];
  h.link.onServerStatus((s: any) => statuses.push(s));
  h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
  const view = h.link.view({ transferControlToOffscreen: () => ({}) }, {});

  const a: any[] = [];
  const first = h.link.connect("111111", opts, view, (ev: any) => a.push(ev), false, "a:4433");
  h.text({ type: "reply", id: h.sent()[0].id, ok: { sid: 1 } });
  await first;
  void h.link.command({ cmd: "disconnect", sid: 1 });
  assert.deepEqual(plain(h.posted.at(-2)), { t: "unbind", ch: h.sent()[0].ch });

  const b: any[] = [];
  const live = h.link.connect("222222", opts, view, (ev: any) => b.push(ev), false, "a:4433");
  h.text({ type: "reply", id: h.sent().at(-1).id, ok: { sid: 2 } });
  await live;
  const pending = h.link.connect("333333", opts, view, () => assert.fail("还没连上的会话由 connect 失败告诉它"), false, "a:4433");

  const opened = h.posted.filter((m) => m.t === "open").length;
  h.fromWorker({ t: "closed" });
  await assert.rejects(pending, (e: any) => e === h.LOST);
  assert.deepEqual(plain(b), [{
    type: "closed", reason: { kind: "consoleLost" }, recovery: { action: "after", delayMs: 5000, failures: 0 },
  }]);
  assert.deepEqual(plain(statuses.at(-1)), { state: "disconnected", reason: { kind: "consoleLost" } });
  // 没连上时命令直接失败
  await assert.rejects(h.link.command({ cmd: "input", sid: 2, events: [] }), (e: any) => e === h.LOST);
  await new Promise((r) => setTimeout(r, 600));
  assert.equal(h.posted.filter((m) => m.t === "open").length, opened + 1, "过一会儿重连");
  h.link.dispose();
});

// 每次都选同名的目录和文件；修改时间和内容标明是哪一次选中的。
const child = (value: number) => ({ path: ["x"], kind: "file", size: 1, mtime: value });
function selection(value: number, wait?: Promise<void>) {
  return {
    items: () => [{ path: ["d"], kind: "dir", size: 0, mtime: null }],
    list: async () => { await wait; return [child(value)]; },
    read: async () => { await wait; return Uint8Array.of(value); },
  };
}

function uploadHarness() {
  const h = linkHarness();
  h.fromWorker({ t: "open" });
  const connect = async (sid: number) => {
    h.text({ type: "server", server: "a:4433", state: { state: "connected" } });
    const pending = h.link.connect("123456", opts, null, () => {}, true, "a:4433");
    const { id, ch } = h.sent().at(-1);
    h.text({ type: "reply", id, ok: { sid } });
    await pending;
    return ch;
  };
  const offer = async (sid: number, value: number, wait?: Promise<void>) => {
    const files = selection(value, wait);
    const pending = h.link.offerFiles(sid, files);
    const call = h.sent().at(-1);
    assert.ok(Number.isInteger(call.offer));
    assert.deepEqual(call, { id: call.id, cmd: "offerFiles", sid, offer: call.offer, items: files.items() });
    h.text({ type: "reply", id: call.id, ok: null });
    await pending;
    return call.offer;
  };
  const ask = (sid: number, offer: number) => {
    h.text({ type: "fileList", sid, offer, req: 1, path: ["d"] });
    h.text({ type: "fileRead", sid, offer, req: 2, path: ["d", "x"], offset: 0, len: 1 });
  };
  const check = async (sid: number, offer: number, value: number | null) => {
    const start = h.posted.length;
    ask(sid, offer);
    await tick();
    const replies = h.posted.slice(start);
    assert.equal(replies.length, 2);
    const list = JSON.parse(replies.find((m) => m.t === "send").text);
    assert.deepEqual(list, { cmd: "fileListed", req: 1, ...(value === null ? { error: "expired" } : { entries: [child(value)] }) });
    const data = new Uint8Array(replies.find((m) => m.t === "binary").data);
    const payload = value === null ? [FILE_ERRORS.indexOf("expired"), 0, 0, 0] : [255, 255, 255, 255, value];
    assert.deepEqual([...data], [3, 2, 0, 0, 0, ...payload]);
  };
  return { ...h, connect, offer, ask, check };
}

test("同名文件和目录只从指定会话的指定公告取，每个会话独立保留最近两份", async () => {
  const h = uploadHarness();
  await h.connect(7);
  await h.connect(8);
  const a = await h.offer(7, 11);
  const b = await h.offer(8, 22);
  const c = await h.offer(7, 33);
  const d = await h.offer(8, 44);
  assert.equal(new Set([a, b, c, d]).size, 4);
  await h.check(7, a, 11);
  await h.check(8, b, 22);
  await h.check(7, b, null);
  await h.check(8, a, null);
  await h.offer(7, 55);
  await h.check(7, a, null);
  await h.check(7, c, 33);
  await h.check(8, b, 22);
  h.link.dispose();
});

test("公告失败、主动断开和会话结束都撤销文件授权", async () => {
  const h = uploadHarness();
  const ch = await h.connect(7);
  await h.connect(8);
  const a = await h.offer(7, 11);
  const b = await h.offer(8, 22);
  const failed = h.link.offerFiles(7, selection(33));
  const call = h.sent().at(-1);
  h.text({ type: "reply", id: call.id, err: { kind: "noSession" } });
  await assert.rejects(failed, { kind: "noSession" });
  await h.check(7, call.offer, null);
  await h.check(7, a, 11);
  await h.link.command({ cmd: "disconnect", sid: 8 });
  await h.check(8, b, null);
  h.text({ type: "event", ch, event: { type: "closed", reason: { kind: "hostEnded" }, recovery: { action: "stop" } } });
  await h.check(7, a, null);
  await assert.rejects(h.link.offerFiles(7, selection(44)), { kind: "noSession" });
  h.link.dispose();
});

test("读取期间撤销授权只答 expired，换了 WebSocket 连错误也不能发到新连接", async () => {
  for (const reconnect of [false, true]) {
    const h = uploadHarness();
    await h.connect(7);
    const gate = Promise.withResolvers<void>();
    const old = await h.offer(7, 11, gate.promise);
    if (reconnect) {
      h.ask(7, old);
      h.fromWorker({ t: "closed" });
      h.fromWorker({ t: "open" });
      await h.connect(7);
      const current = await h.offer(7, 22);
      const start = h.posted.length;
      gate.resolve();
      await tick();
      assert.equal(h.posted.length, start);
      await h.check(7, old, null);
      await h.check(7, current, 22);
    } else {
      const pending = h.check(7, old, null);
      h.link.revokeFiles(7);
      gate.resolve();
      await pending;
    }
    h.link.dispose();
  }
});

function workerHarness() {
  const posted: { m: any; transfer: unknown[] }[] = [];
  const sockets: any[] = [];
  const players: any[] = [];
  const mics: any[] = [];
  let reportStats: () => void;
  const self: any = { postMessage: (m: any, o: { transfer: unknown[] }) => posted.push({ m, transfer: o.transfer }) };
  class FakeSocket {
    static OPEN = 1;
    readyState = 0;
    bufferedAmount = 0;
    sent: unknown[] = [];
    closed: unknown[] | null = null;
    binaryType = "";
    url: string;
    onopen: () => void = () => {};
    onmessage: (e: { data: unknown }) => void = () => {};
    onclose: () => void = () => {};
    constructor(url: string) { this.url = url; sockets.push(this); }
    send(d: unknown) { this.sent.push(d); }
    close(code?: number, reason = "") {
      if (code !== undefined && code !== 1000 && (code < 3000 || code > 4999)) {
        throw new DOMException("Invalid close code", "InvalidAccessError");
      }
      if (new TextEncoder().encode(reason).length > 123) throw new DOMException("Reason too long", "SyntaxError");
      if (this.readyState >= 2) return;
      this.readyState = 2;
      this.closed = [code, reason];
    }
  }
  const sandbox: any = {
    self, console, JSON, performance, setTimeout, clearTimeout,
    setInterval: (callback: () => void) => { reportStats = callback; return 0; },
    WebSocket: FakeSocket,
    AckCoalescer, ackMessage, AvSync, media, PlaybackMeter,
    supportedWebDecoders: async () => ["h264", "av1"],
    AudioStream: class { push() {} reset() {} setPort() {} setExtraDelay() {} },
    // 麦克风的编码器：测试直接拿它的输出回调，当作编好了一包
    MicEncoder: class {
      out: (pkt: Uint8Array) => void;
      ports: unknown[] = [];
      constructor(out: (pkt: Uint8Array) => void) { this.out = out; mics.push(this); }
      setPort(p: unknown) { this.ports.push(p); }
    },
    VideoPlayer: class {
      decodeAvg = 0;
      pushed: number[] = [];
      resets = 0;
      options: any;
      constructor(options: any) { this.options = options; players.push(this); }
      layouts: unknown[] = [];
      disposed = 0;
      push(h: { seq: number }) { this.pushed.push(h.seq); }
      reset() { this.resets++; }
      dispose() { this.disposed++; }
      setLayout(area: unknown, level: unknown) { this.layouts.push([area, level]); }
      flush() {}
    },
  };
  loadModule("console-worker", sandbox);
  const toWorker = (m: unknown) => self.onmessage({ data: m });
  return { posted, sockets, players, mics, toWorker, tickStats: () => reportStats() };
}

test("Worker：按周期汇报主画面的播放统计和最慢一路的解码耗时，重连时清空统计", async () => {
  const h = linkHarness();
  await tick();
  const w = workerHarness();
  const canvas = { getContext: () => ({}) };
  const received: any[] = [];
  const view = h.link.view({ transferControlToOffscreen: () => canvas }, {
    stats: (...args: any[]) => received.push(args),
  });
  w.toWorker(h.posted.at(-1));
  w.toWorker({ t: "canvas", id: view.id, stream: 1, canvas });
  w.toWorker({ t: "bind", ch: 3, id: view.id });
  const meter = w.players[0].options.playback;
  meter.presented({ receivedAt: 5, decodeStartedAt: 6 }, 10, 12);
  assert.equal(w.players[1].options.playback, undefined);
  w.players[1].decodeAvg = 8;
  assert.equal(w.posted.length, 0);
  w.tickStats();
  const stats = w.posted[0].m;
  assert.equal(stats.t, "stats");
  assert.equal(stats.playback.decodeMs, 4);
  assert.equal(stats.playback.renderMs, 2);
  assert.equal(stats.playback.localMs, 7);
  h.fromWorker(stats);
  meter.presented({ receivedAt: 13, decodeStartedAt: 14 }, 16, 18);
  w.toWorker({ t: "bind", ch: 4, id: view.id });
  w.tickStats();
  assert.equal(w.posted.at(-1)!.m.playback.renderMs, null);
  view.dispose();
  h.fromWorker(stats);
  assert.deepEqual(received, [[8, stats.sync, stats.playback]]);
  h.link.dispose();
});

/** `ch | 媒体包`（头 24 字节 + 负载） */
function packet(ch: number, kind: number, seq: number, payload = [7]) {
  const b = new Uint8Array(4 + media.HEADER_LEN + payload.length);
  const dv = new DataView(b.buffer);
  dv.setUint32(0, ch, true);
  b[4] = kind;
  b[5] = 1; // 关键帧 / 可见
  b[7] = media.HEADER_LEN;
  dv.setUint32(8, seq, true);
  b.set(payload, 4 + media.HEADER_LEN);
  return b.buffer;
}

const acks = (ws: any) => ws.sent.filter((d: unknown) => d instanceof ArrayBuffer).map((d: ArrayBuffer) => [...new Uint8Array(d)]);

test("Worker：按视图上报 RIV 解码能力和失败的视频层格式", async () => {
  const w = workerHarness();
  w.toWorker({ t: "view", id: 7, canvas: { getContext: () => ({}) } });
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(plain(w.posted.at(-1)!.m), { t: "rivDecoders", id: 7, codecs: ["h264", "av1"] });
  w.players[0].options.unsupported("riv", "av1");
  assert.deepEqual(plain(w.posted.at(-1)!.m), { t: "undecodable", id: 7, codec: "riv", rivVideo: "av1" });
});

test("Worker：媒体包按 ch 交给画面，画面一到就确认（sid 还不知道时等知道了再补），光标交给主线程", async () => {
  const w = workerHarness();
  w.toWorker({ t: "open", url: "ws://example.test/ws" });
  const ws = w.sockets[0];
  assert.equal(ws.binaryType, "arraybuffer");
  ws.readyState = 1;
  ws.onopen();
  assert.deepEqual(plain(w.posted.map((p) => p.m)), [{ t: "open" }]);

  const canvas = { width: 16, height: 9, getContext: () => ({}) };
  w.toWorker({ t: "view", id: 1, canvas });
  w.toWorker({ t: "bind", ch: 3, id: 1 });
  const player = w.players[0];
  assert.equal(player.resets, 1, "新的连接从头开始");

  ws.onmessage({ data: packet(3, media.VIDEO, 9) });
  assert.deepEqual(player.pushed, [9]);
  assert.deepEqual(acks(ws), [], "还不知道 sid");
  w.toWorker({ t: "sid", ch: 3, sid: 5 });
  assert.deepEqual(acks(ws), [[...new Uint8Array(ackMessage(5, 9))]]);

  // 紧跟着到的几帧：合并，确认最新的那一帧
  ws.onmessage({ data: packet(3, media.VIDEO, 10) });
  ws.onmessage({ data: packet(3, media.VIDEO, 11) });
  await new Promise((r) => setTimeout(r, ACK_INTERVAL_MS + 20));
  assert.deepEqual(acks(ws).at(-1), [...new Uint8Array(ackMessage(5, 11))]);
  assert.ok(acks(ws).length <= 3);

  // 不认识的编码格式：照样确认，但不解码
  const odd = packet(3, media.VIDEO, 12);
  new Uint8Array(odd)[6] = 9;
  ws.onmessage({ data: odd });
  await new Promise((r) => setTimeout(r, ACK_INTERVAL_MS + 20));
  assert.deepEqual(acks(ws).at(-1), [...new Uint8Array(ackMessage(5, 12))]);
  assert.deepEqual(player.pushed, [9, 10, 11]);

  // 光标：整个缓冲区转给主线程
  const cursor = packet(3, media.CURSOR, 0);
  ws.onmessage({ data: cursor });
  const c = w.posted.at(-1)!;
  assert.equal(c.m.t, "cursor");
  assert.equal(c.m.id, 1);
  assert.equal(c.m.pkt.byteOffset, 4);
  assert.equal(c.transfer.length, 1);
  assert.equal(c.transfer[0], cursor);

  // 文本原样交给主线程；别的 ch 的包不要
  ws.onmessage({ data: '{"type":"server"}' });
  assert.deepEqual(plain(w.posted.at(-1)!.m), { t: "text", text: '{"type":"server"}' });
  ws.onmessage({ data: packet(4, media.VIDEO, 1) });
  assert.deepEqual(player.pushed, [9, 10, 11]);

  // 换了新的连接（重连）：旧 ch 作废
  w.toWorker({ t: "bind", ch: 6, id: 1 });
  ws.onmessage({ data: packet(3, media.VIDEO, 13) });
  ws.onmessage({ data: packet(6, media.VIDEO, 1) });
  assert.deepEqual(player.pushed, [9, 10, 11, 1]);

  // 主线程的命令原样发出去
  w.toWorker({ t: "send", text: '{"cmd":"input"}' });
  assert.equal(ws.sent.at(-1), '{"cmd":"input"}');

  // 断了：通道全部作废，告诉主线程
  ws.onclose();
  assert.deepEqual(plain(w.posted.at(-1)!.m), { t: "closed" });
  ws.onmessage({ data: packet(6, media.VIDEO, 2) });
  assert.deepEqual(player.pushed, [9, 10, 11, 1]);
});

test("Worker：静态副屏的唯一关键帧早于画布，无论 sid 先后都只补要一次", () => {
  for (const earlySid of [false, true]) {
    const w = workerHarness();
    w.toWorker({ t: "open", url: "ws://x" });
    const ws = w.sockets[0];
    ws.readyState = 1;
    const canvas = { getContext: () => ({}) };
    w.toWorker({ t: "view", id: 1, canvas });
    w.toWorker({ t: "bind", ch: 3, id: 1 });
    const sid = { t: "sid", ch: 3, sid: 7 };
    if (earlySid) w.toWorker(sid);
    const p = packet(3, media.VIDEO, 5);
    new Uint8Array(p)[4 + 12] = 1;
    ws.onmessage({ data: p });
    w.toWorker({ t: "canvas", id: 1, stream: 1, canvas });
    if (!earlySid) w.toWorker(sid);
    assert.deepEqual(ws.sent.filter((d: unknown) => typeof d === "string"), ['{"cmd":"keyframe","sid":7,"stream":1}']);
    assert.deepEqual(w.players[0].pushed, []);
    assert.deepEqual(w.players[1].pushed, []);
  }
});

test("Worker：换应用后不显示旧窗口的在途帧，跨序号回绕也适用", () => {
  const w = workerHarness();
  w.toWorker({ t: "open", url: "ws://x" });
  const ws = w.sockets[0];
  ws.readyState = 1;
  const canvas = { getContext: () => ({}) };
  w.toWorker({ t: "view", id: 1, canvas });
  w.toWorker({ t: "bind", ch: 3, id: 1 });
  w.toWorker({ t: "sid", ch: 3, sid: 5 });
  w.toWorker({ t: "canvas", id: 1, stream: 0, canvas, firstSeq: 2 });
  for (const n of [0xffff_ffff, 0, 1, 2, 3, 1]) ws.onmessage({ data: packet(3, media.VIDEO, n) });
  assert.deepEqual(w.players.at(-1).pushed, [2, 3]);
  assert.equal(w.players[0].disposed, 1);
  assert.ok(ws.sent.includes('{"cmd":"keyframe","sid":5}'));
});
test("Worker：关键帧不管是解码出错要的还是主线程要的，都在这里一起限流；还不知道 sid 时不要", async () => {
  const w = workerHarness();
  w.toWorker({ t: "open", url: "ws://x" });
  const ws = w.sockets[0];
  ws.readyState = 1;
  w.toWorker({ t: "view", id: 1, canvas: { width: 16, height: 9, getContext: () => ({}) } });
  w.toWorker({ t: "bind", ch: 3, id: 1 });
  const decoder = () => w.players[0].options.requestKeyframe();
  const sent = () => ws.sent.filter((d: unknown) => typeof d === "string").map((d: string) => JSON.parse(d));

  decoder();
  w.toWorker({ t: "keyframe", id: 1 });
  assert.deepEqual(sent(), [], "还没连上");
  w.toWorker({ t: "sid", ch: 3, sid: 5 });
  w.toWorker({ t: "keyframe", id: 1 });
  assert.deepEqual(sent(), [{ cmd: "keyframe", sid: 5 }]);
  // 紧跟着的：不管谁要的都不再发
  decoder();
  w.toWorker({ t: "keyframe", id: 1 });
  assert.equal(sent().length, 1);
  await new Promise((r) => setTimeout(r, 520));
  decoder();
  assert.equal(sent().length, 2);
});

test("Worker：显示方式交给画面；报给主线程的是画面的大小；画面不要了连最后一帧也放掉", () => {
  const w = workerHarness();
  w.toWorker({ t: "view", id: 1, canvas: { width: 16, height: 9, getContext: () => ({}) } });
  const player = w.players[0];
  w.toWorker({ t: "layout", id: 1, stream: 0, area: { w: 1920, h: 1080 }, enhance: "medium" });
  assert.deepEqual(plain(player.layouts), [[{ w: 1920, h: 1080 }, "medium"]]);
  player.options.resized(1280, 720);
  assert.deepEqual(plain(w.posted.at(-1)!.m), { t: "size", id: 1, stream: 0, w: 1280, h: 720 });
  // 还没有 canvas 的那一路：不管
  w.toWorker({ t: "layout", id: 1, stream: 2, area: null, enhance: "off" });
  w.toWorker({ t: "drop", id: 1 });
  assert.equal(player.disposed, 1);
  w.toWorker({ t: "layout", id: 1, stream: 0, area: null, enhance: "off" });
  assert.equal(player.layouts.length, 1, "画面已经不在了");
});

test("Worker：多屏时每一路画面一个解码器，按包头里的第几路交给它，各路分别确认、分别要关键帧", async () => {
  const w = workerHarness();
  w.toWorker({ t: "open", url: "ws://x" });
  const ws = w.sockets[0];
  ws.readyState = 1;
  const canvas = () => ({ width: 16, height: 9, getContext: () => ({}) });
  w.toWorker({ t: "view", id: 1, canvas: canvas() });
  w.toWorker({ t: "bind", ch: 3, id: 1 });
  w.toWorker({ t: "canvas", id: 1, stream: 1, canvas: canvas() });
  const [first, second] = w.players;
  const on = (stream: number, seq: number) => {
    const p = packet(3, media.VIDEO, seq);
    new Uint8Array(p)[4 + 12] = stream;
    return p;
  };
  ws.onmessage({ data: on(1, 7) });
  ws.onmessage({ data: on(0, 3) });
  // 还没有 canvas 的一路（不应该发生）：照样确认，画面丢掉
  ws.onmessage({ data: on(2, 5) });
  assert.deepEqual(first.pushed, [3]);
  assert.deepEqual(second.pushed, [7]);
  w.toWorker({ t: "sid", ch: 3, sid: 5 });
  const sorted = acks(ws).map((a: number[]) => a.join(",")).sort();
  assert.deepEqual(sorted, [ackMessage(5, 3, 0), ackMessage(5, 7, 1), ackMessage(5, 5, 2)].map((b) => [...new Uint8Array(b)].join(",")).sort());
  // 各路的大小分别报
  second.options.resized(1280, 1024);
  assert.deepEqual(plain(w.posted.at(-1)!.m), { t: "size", id: 1, stream: 1, w: 1280, h: 1024 });
  // 关键帧：各路分别限流；主线程要的是每一路（收到过画面的）
  const sent = () => ws.sent.filter((d: unknown) => typeof d === "string").map((d: string) => JSON.parse(d));
  second.options.requestKeyframe();
  first.options.requestKeyframe();
  assert.deepEqual(sent(), [{ cmd: "keyframe", sid: 5, stream: 1 }, { cmd: "keyframe", sid: 5 }]);
  second.options.requestKeyframe();
  assert.equal(sent().length, 2);
  await new Promise((r) => setTimeout(r, 520));
  w.toWorker({ t: "keyframe", id: 1 });
  assert.deepEqual(sent().slice(2), [{ cmd: "keyframe", sid: 5 }, { cmd: "keyframe", sid: 5, stream: 1 }]);
  // 新的连接：每一路都从头开始
  w.toWorker({ t: "bind", ch: 4, id: 1 });
  assert.ok(first.resets >= 2 && second.resets >= 1);
  // 画面不要了：每一路都放掉
  w.toWorker({ t: "drop", id: 1 });
  assert.equal(first.disposed + second.disposed, 2);
});

test("Worker：本机麦克风编好的声音包按会话的 sid 发给控制端服务（还不知道 sid 时丢掉），端口交给编码器", () => {
  const w = workerHarness();
  w.toWorker({ t: "open", url: "ws://x" });
  const ws = w.sockets[0];
  ws.readyState = 1;
  w.toWorker({ t: "view", id: 1, canvas: { width: 16, height: 9, getContext: () => ({}) } });
  const mic = w.mics[0];
  const port = { close() {} };
  w.toWorker({ t: "mic", id: 1, port });
  assert.deepEqual(mic.ports, [port]);
  const pkt = Uint8Array.of(3, 1, 0, 24);
  mic.out(pkt);
  assert.deepEqual(acks(ws), [], "还没连上");
  w.toWorker({ t: "bind", ch: 3, id: 1 });
  mic.out(pkt);
  assert.deepEqual(acks(ws), [], "还不知道 sid");
  w.toWorker({ t: "sid", ch: 3, sid: 5 });
  mic.out(pkt);
  assert.deepEqual(acks(ws), [[...new Uint8Array(media.micMessage(5, pkt))]]);
  // 画面不要了：编码器也停下
  w.toWorker({ t: "drop", id: 1 });
  assert.deepEqual(mic.ports, [port, null]);
  // 没有这个画面了：交过来的端口关掉
  let closed = false;
  w.toWorker({ t: "mic", id: 1, port: { close() { closed = true; } } });
  assert.ok(closed);
});

test("Worker：积压过多和主线程超时都用浏览器允许的状态码断开，通知主线程重连", () => {
  for (const overflow of [true, false]) {
    const w = workerHarness();
    w.toWorker({ t: "open", url: "ws://x" });
    const ws = w.sockets[0];
    ws.readyState = 1;
    assert.throws(() => ws.close(1013), { name: "InvalidAccessError" });
    if (overflow) {
      ws.bufferedAmount = 3 * 1024 * 1024;
      w.toWorker({ t: "send", text: "{}" });
    } else {
      w.toWorker({ t: "close", reason: "command timeout" });
    }
    assert.deepEqual(ws.sent, []);
    assert.equal(ws.readyState, 2);
    assert.deepEqual(ws.closed, [4000, overflow ? "outgoing queue overflow" : "command timeout"]);
    ws.onclose();
    assert.deepEqual(plain(w.posted.map((p) => p.m)), [{ t: "closed" }]);
  }
});

test("Worker：重连后不再发送原 WebSocket 积压的文件块，也不接收它迟到的消息", async () => {
  const w = workerHarness();
  w.toWorker({ t: "open", url: "ws://x" });
  const ws = w.sockets[0];
  ws.readyState = 1;
  ws.bufferedAmount = 1024 * 1024;
  w.toWorker({ t: "binary", data: Uint8Array.of(1).buffer });
  assert.deepEqual(ws.sent, []);
  ws.onclose();
  w.toWorker({ t: "open", url: "ws://x" });
  const next = w.sockets[1];
  next.readyState = 1;
  next.onopen();
  ws.onmessage({ data: '{"type":"fileRead"}' });
  ws.onclose();
  const fresh = Uint8Array.of(2).buffer;
  w.toWorker({ t: "binary", data: fresh });
  await new Promise((r) => setTimeout(r, 40));
  assert.deepEqual(next.sent, [fresh]);
  assert.deepEqual(plain(w.posted.map((p) => p.m)), [{ t: "closed" }, { t: "open" }]);
});
