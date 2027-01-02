// 远程终端的输入切成几条发时不拆开代理对（见 src/lib/term-text.ts）
import assert from "node:assert/strict";
import { test } from "node:test";
import { ConnectionAttempt } from "../src/lib/connection-attempt.ts";
import { chunks, cut } from "../src/lib/term-text.ts";
import { loadModule } from "./helpers/sandbox.ts";

test("切开的位置不在代理对中间", () => {
  const s = "ab🙂cd";
  // "🙂" 是两个 UTF-16 单元（第 2、3 个）
  assert.equal(cut(s, 3), 2);
  assert.equal(cut(s, 2), 2);
  assert.equal(cut(s, 4), 4);
  assert.equal(cut(s, 99), s.length);
  assert.equal(cut(s, 0), 0);
});

test("长的输入切成几条，拼起来和原来一样，每条都是完整的字符", () => {
  const s = "命令🙂".repeat(1000) + "\r";
  for (const max of [1, 2, 3, 7, 64, 4096]) {
    const parts = chunks(s, max);
    assert.equal(parts.join(""), s, `max ${max}`);
    for (const p of parts) {
      assert.ok(p.length <= Math.max(max, 2), `max ${max}: ${p.length}`);
      // 没有孤立的代理
      assert.doesNotThrow(() => encodeURIComponent(p), `max ${max}`);
    }
  }
  assert.deepEqual(chunks("", 10), []);
});

// 用真实的 TerminalSession，手动交付连接回复、事件和定时器，不打开 shell。
function terminalHarness(pairing: string | null = null, lan = false) {
  const calls: any[] = [], commands: any[] = [];
  const timers = new Map<number, { run: () => void; delay: number }>();
  let id = 0;
  const { TerminalSession } = loadModule("terminal", {
    ConnectionAttempt, chunks, cut, toProblem: (e: unknown) => e, store: { get: () => ({ route: "relayOnly" }) },
    document: { createElement: () => new EventTarget() },
    Terminal: class {
      unicode = {};
      cols = 80;
      rows = 25;
      writes: (() => void)[] = [];
      write(_data: string, done: () => void) { this.writes.push(done); }
      reset() {}
      focus() {}
      loadAddon() {}
      onData() {}
      onResize() {}
      attachCustomKeyEventHandler() {}
      dispose() {}
    },
    FitAddon: class {}, Unicode11Addon: class {},
    window: { setTimeout(run: () => void, delay: number) { timers.set(++id, { run, delay }); return id; } },
    clearTimeout: (timer: number) => timers.delete(timer),
  }, "TerminalSession");
  const link = {
    connect(code: string, opts: object, view: unknown, event: (ev: object) => void, clipboard: boolean, server: string) {
      const reply = Promise.withResolvers<object>();
      calls.push({ ...reply, server, code, opts: structuredClone(opts), view, event, clipboard });
      return reply.promise;
    },
    async command(cmd: object) { commands.push(structuredClone(cmd)); },
  };
  const session = lan
    ? new TerminalSession({ server: "lan", link }, "10.1.2.3:4434", undefined, pairing)
    : new TerminalSession({ server: "relay", link }, "123456", { resume: [1], hostKey: "key" }, pairing);
  return { session, calls, commands, timers };
}

const settled = () => new Promise<void>((resolve) => setImmediate(resolve));

test("LAN terminal reconnect keeps the pinned host, not the pairing code or a relay token", async () => {
  const { session, calls, timers } = terminalHarness("001122", true);
  const pending = session.open();
  assert.equal(calls[0].opts.pairing, "001122");
  calls[0].resolve({ sid: 7, resume: null, hostKey: "pin", hostName: "PC", hostOs: "Windows" });
  await pending;
  calls[0].event({ type: "closed", reason: { kind: "sessionEnded" }, recovery: { action: "after", delayMs: 1000, failures: 0 } });
  const [retry] = timers.values();
  retry.run();
  const { server, code, opts } = calls[1];
  assert.deepEqual([server, code, opts.mode.kind, opts.automatic, opts.hostKey, opts.resume, opts.pairing],
    ["lan", "10.1.2.3:4434", "terminal", true, "pin", null, null]);
  calls[1].reject({ kind: "hostKeyChanged", recovery: { action: "stop" } });
  await settled();
  assert.equal(session.state, "closed");
  session.dispose();
});

test("Open 超时后不重复创建，迟到的成功只消费一次，历史回复和 ACK 以处理进度为准", async () => {
  const { session, calls, commands, timers } = terminalHarness();
  const pending = session.open();
  const { event, resolve } = calls[0];
  event({ type: "terminalAvailable", terminals: [] });
  resolve({ sid: 7 });
  await pending;
  const [timer] = timers.values();
  timer.run();
  assert.equal(session.termState, "opening");
  assert.ok(session.termError);
  session.restart();
  session.choose();
  event({ type: "terminalAvailable", terminals: [] });
  assert.equal(commands.filter((c) => c.cmd === "terminalOpen").length, 1);
  const opened = { type: "terminalOpened", term: 1, number: 8, token: "a", offset: 0, replay: 5 };
  event(opened);
  assert.equal(session.termState, "open");
  assert.equal(session.termError, null);
  event({ type: "terminalOutput", term: 1, bytes: 5, data: "old" });
  event({ type: "terminalOutput", term: 1, bytes: 6, data: "live" });
  event({ ...opened, number: 9 });
  event({ type: "terminalFailed", term: 1, error: "unavailable" });
  assert.equal(session.termState, "open");
  assert.equal(session.number, 8);
  assert.equal(session.received, 11);
  session.input("historical reply");
  session.term.writes.shift()();
  session.input("live reply");
  assert.deepEqual(commands.filter((c) => c.cmd === "terminalInput").map((c) => c.data), ["live reply"]);
  session.sendAck();
  assert.equal(commands.at(-1).offset, 5);
  session.dispose();
});

test("Open 已发出但断线前没拿到 token，重连必须先让用户确认", async () => {
  const { session, calls, commands, timers } = terminalHarness();
  const pending = session.open();
  calls[0].resolve({ sid: 7 });
  await pending;
  calls[0].event({ type: "terminalAvailable", terminals: [] });
  calls[0].event({ type: "closed", reason: { kind: "consoleLost" }, recovery: { action: "after", delayMs: 1, failures: 1 } });
  const [timer] = timers.values();
  timer.run();
  calls[1].resolve({ sid: 8 });
  await settled();
  calls[1].event({ type: "terminalAvailable", terminals: [] });
  assert.equal(session.termState, "choosing");
  assert.equal(commands.length, 1);
  session.choose();
  assert.equal(commands.at(-1).term, 2);
  session.dispose();
});

test("终端只发送统一模式，等上线不轮询，重试沿用 Rust 的失败次数和关闭决定", async () => {
  const { session, calls, commands, timers } = terminalHarness();
  const offline = { kind: "hostOffline", recovery: { action: "whenOnline" } };
  const opening = session.open();
  assert.deepEqual(calls[0].opts, {
    mode: { kind: "terminal" }, automatic: false, failures: 0, resume: [1], hostKey: "key", pairing: null,
    settings: { fps: 30, bitrateKbps: 4000, maxShort: 1080, adaptive: true, codec: "h264" },
    audio: false, route: "relayOnly",
  });
  assert.equal(calls[0].view, null);
  assert.equal(calls[0].clipboard, false);
  session.hostOnline(123456);
  calls[0].reject(offline);
  await opening;
  assert.equal(calls.length, 2);
  calls[1].reject(offline);
  await settled();
  assert.equal(timers.size, 0);
  assert.equal(session.state, "waiting");
  session.hostOnline(999999);
  assert.equal(calls.length, 2);
  session.serverConnected();
  calls[2].reject({ kind: "serverLost", recovery: { action: "after", delayMs: 2_000, failures: 7 } });
  await settled();
  const [retry] = timers.values();
  assert.equal(retry.delay, 2_000);
  retry.run();
  assert.equal(calls[3].opts.failures, 7);
  const opened = { sid: 17, resume: [2], hostKey: "key", safety: "safe", hostName: "PC", hostOs: "linux" };
  calls[3].resolve(opened);
  await settled();
  assert.equal(session.state, "live");
  calls[3].event({ type: "closed", reason: { kind: "sessionEnded" }, recovery: { action: "after", delayMs: 1_000, failures: 0 } });
  assert.equal(timers.size, 1, "关掉等待终端列表的定时器，只剩重试");
  const [reconnect] = timers.values();
  assert.equal(reconnect.delay, 1_000);
  reconnect.run();
  assert.deepEqual([calls[4].opts.automatic, calls[4].opts.failures, calls[4].opts.resume], [true, 0, [2]]);
  calls[4].event({ type: "closed", reason: { kind: "kicked" }, recovery: { action: "stop" } });
  calls[4].resolve({ ...opened, sid: 18 });
  await settled();
  assert.deepEqual(commands, [{ cmd: "disconnect", sid: 18 }]);
  assert.equal(session.state, "closed");
  assert.equal(timers.size, 0);
  session.dispose();
});

test("终端配对时原样传入凭证，由 Rust 决定如何使用；本地断线不重放配对码", async () => {
  const { session, calls, timers } = terminalHarness("001122");
  const opening = session.open();
  assert.deepEqual([calls[0].opts.resume, calls[0].opts.pairing], [[1], "001122"]);
  calls[0].reject({ kind: "consoleLost" });
  await assert.rejects(opening, { kind: "consoleLost" });
  session.serverConnected();
  assert.equal(calls.length, 1);
  assert.equal(timers.size, 0);
  session.dispose();
});

test("关掉终端标签会取消重试，之后中转重连也不再握手", async () => {
  const { session, calls, timers } = terminalHarness();
  const opening = session.open();
  calls[0].reject({ kind: "consoleLost" });
  await opening;
  assert.equal(timers.size, 1);
  session.dispose();
  assert.equal(timers.size, 0);
  session.serverConnected();
  assert.equal(calls.length, 1);
});
