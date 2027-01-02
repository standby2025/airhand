import assert from "node:assert/strict";
import { test } from "node:test";
import { loadModule } from "./helpers/sandbox.ts";

const desktop = { mode: { kind: "desktop" } };

/** 浏览器控制台：用假的 ConsoleLink 记录调用，不连接网络或访问系统剪贴板。 */
function harness(writeText: (text: string) => Promise<void>) {
  const commands: any[] = [];
  const revoked: number[] = [];
  const link: { events?: (ev: any) => void } = {};
  const listeners = new Set<() => void>();
  const timers = new Set<() => void>();
  const sandbox: any = {
    URL, location: { href: "https://example.com/" },
    window: {
      addEventListener(_event: string, fn: () => void) { listeners.add(fn); },
      removeEventListener(_event: string, fn: () => void) { listeners.delete(fn); },
    },
    setInterval(fn: () => void) { timers.add(fn); return fn; },
    clearInterval(fn: () => void) { timers.delete(fn); },
    document: { hasFocus: () => true },
    navigator: { clipboard: { writeText } },
    ConsoleLink: class {
      url: () => string;
      constructor(url: () => string) { this.url = url; }
      dispose() {}
      revokeFiles(sid: number) { revoked.push(sid); }
      command(c: any) { commands.push(c); return Promise.resolve(); }
      connect(_code: string, _opts: unknown, _view: unknown, events: (ev: any) => void) {
        link.events = events;
        return Promise.resolve({ sid: 7 });
      }
    },
  };
  const { api } = loadModule("browser", sandbox, "api");
  return { api, commands, revoked, link, listeners, timers, consoleUrl: (href: string) => {
    sandbox.location.href = href;
    return api.url();
  } };
}

test("控制台只连接页面所在目录的 WebSocket，不转发页面的查询参数或片段", () => {
  const { consoleUrl } = harness(async () => {});
  assert.equal(consoleUrl("https://example.com/airhand/?lang=en#tab"), "wss://example.com/airhand/ws");
  assert.equal(consoleUrl("http://localhost:8080/index.html"), "ws://localhost:8080/ws");
});

test("disconnect, remote close and disposal all cancel deferred clipboard writes", async () => {
  for (const reason of ["disconnect", "closed", "dispose"]) {
    const writes: string[] = [];
    const { api, link, listeners, timers } = harness(async (text) => {
      writes.push(text);
      throw Error("unfocused");
    });
    await api.connect("123456", desktop, {}, () => {}, true);
    link.events!({ type: "clipboard", text: "before close" });
    await api.clipWriteTask;
    if (reason === "disconnect") await api.command({ cmd: "disconnect", sid: 7 });
    else if (reason === "closed") link.events!({
      type: "closed", reason: { kind: "consoleLost" }, recovery: { action: "after", delayMs: 5000, failures: 0 },
    });
    else api.dispose();
    link.events!({ type: "clipboard", text: "after close" });
    await api.syncClipboard();
    assert.deepEqual(writes, ["before close"]);
    assert.equal(api.clips.size, 0);
    assert.equal(api.clipToWrite, null);
    api.dispose();
    assert.equal(listeners.size, 0);
    assert.equal(timers.size, 0);
  }
});

test("new clipboard content replaces a failed retry", async () => {
  let clipboard = "";
  let first = true;
  const { api } = harness(async (text) => {
    if (first) { first = false; throw new Error("not focused"); }
    clipboard = text;
  });
  await api.writeClipboard("old A");
  await api.writeClipboard("new B");
  await api.syncClipboard();
  assert.equal(clipboard, "new B");
  assert.equal(api.clipToWrite, null);
});

test("clipboard writes are serial and keep only the latest pending content", async () => {
  for (const fails of [false, true]) {
    const first = Promise.withResolvers<void>();
    const writes: string[] = [];
    const { api } = harness(async (text) => {
      writes.push(text);
      if (text === "A") await first.promise;
    });
    const a = api.writeClipboard("A");
    const b = api.writeClipboard("B");
    const c = api.writeClipboard("C");
    assert.deepEqual(writes, ["A"]);
    if (fails) first.reject(new Error("old write failed")); else first.resolve();
    await Promise.all([a, b, c]);
    assert.deepEqual(writes, ["A", "C"]);
    assert.equal(api.clipToWrite, null);
  }
});

test("a failed latest write is retried when clipboard polling resumes", async () => {
  const writes: string[] = [];
  const { api } = harness(async (text) => {
    writes.push(text);
    if (writes.length === 1) throw new Error("not focused");
  });
  await api.writeClipboard("A");
  assert.equal(api.clipToWrite.text, "A");
  await api.syncClipboard();
  assert.deepEqual(writes, ["A", "A"]);
  assert.equal(api.clipToWrite, null);
});

test("view only cancels pending writes and never sends text copied while watching", async () => {
  const writes: string[] = [];
  const { api, commands, revoked, link } = harness(async (text) => {
    writes.push(text);
    throw new Error("not focused");
  });
  await api.connect("123456", desktop, {}, () => {}, true);
  link.events!({ type: "clipboard", text: "old" });
  await api.clipWriteTask;
  link.events!({ type: "viewOnly", on: true, locked: true });
  assert.deepEqual(revoked, [7]);
  link.events!({ type: "clipboard", text: "late" });
  api.readClipboard = async () => "private";
  await api.syncClipboard();
  assert.deepEqual(writes, ["old"]);
  await api.command({ cmd: "clipboardSync", sid: 7, enabled: true });
  await api.syncClipboard();
  assert.deepEqual(structuredClone(commands), [{ cmd: "clipboardSync", sid: 7, enabled: true }]);
});

test("a local read started before a remote update cannot echo stale content", async () => {
  const read = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  const { api, commands } = harness(async () => {});
  api.clips.add({ sid: 7, enabled: true, synced: "initial" });
  api.readClipboard = async () => { started.resolve(); await read.promise; return "old local text"; };
  const polling = api.syncClipboard();
  await started.promise;
  await api.writeClipboard("new remote text");
  read.resolve();
  await polling;
  assert.deepEqual(commands, [], "stale local read must not be sent");
});

test("a replacement session never inherits clipboard state, even when sid is reused during a read", async () => {
  const { api, commands, link } = harness(async () => {});
  await api.connect("123456", desktop, {}, () => {}, true);
  api.readClipboard = async () => "initial";
  await api.syncClipboard();
  const read = Promise.withResolvers<string>();
  const started = Promise.withResolvers<void>();
  api.readClipboard = () => { started.resolve(); return read.promise; };
  const poll = api.syncClipboard();
  await started.promise;
  link.events!({ type: "closed" });
  await api.connect("234567", desktop, {}, () => {}, true);
  read.resolve("old session");
  await poll;
  api.readClipboard = async () => "private while disconnected";
  await api.syncClipboard();
  assert.deepEqual(commands, []);
  api.readClipboard = async () => "new copy";
  await api.syncClipboard();
  assert.deepEqual(structuredClone(commands), [{ cmd: "clipboard", sid: 7, text: "new copy" }]);
  api.dispose();
});

test("an old permission prompt may not replace the baseline of a later grant", async () => {
  const { api, commands } = harness(async () => {});
  await api.connect("123456", desktop, {}, () => {}, false);
  const old = Promise.withResolvers<string>();
  api.readClipboard = () => old.promise;
  const enable = api.command({ cmd: "clipboardSync", sid: 7, enabled: true });
  await api.command({ cmd: "clipboardSync", sid: 7, enabled: false });
  api.readClipboard = async () => "private while paused";
  await api.command({ cmd: "clipboardSync", sid: 7, enabled: true });
  old.resolve("earlier permission");
  await enable;
  await api.syncClipboard();
  assert.equal(commands.some((c) => c.cmd === "clipboard"), false);
  api.dispose();
});

test("the remote clipboard goes to the browser, local changes go to sessions that sync", async () => {
  const writes: string[] = [];
  const { api, commands, revoked, link } = harness(async (text) => { writes.push(text); });
  const events: any[] = [];
  const info = await api.connect("123456", desktop, {}, (ev: any) => events.push(ev), true);
  assert.equal(info.sid, 7);
  // 被控端复制的文本：写进浏览器的剪贴板，不交给会话
  link.events!({ type: "clipboard", text: "from host" });
  await api.clipWriteTask;
  assert.deepEqual(writes, ["from host"]);
  assert.deepEqual(events, []);

  // 本机复制了别的：发给这个会话
  api.readClipboard = async () => "from browser";
  await api.syncClipboard();
  assert.deepEqual(structuredClone(commands), [{ cmd: "clipboard", sid: 7, text: "from browser" }]);

  // 关掉同步：之后的变化不发
  await api.command({ cmd: "clipboardSync", sid: 7, enabled: false });
  assert.deepEqual(revoked, [7]);
  api.readClipboard = async () => "again";
  await api.syncClipboard();
  assert.deepEqual(structuredClone(commands.slice(1)), [{ cmd: "clipboardSync", sid: 7, enabled: false }]);

  // 会话结束：不再管它
  link.events!({ type: "closed", reason: { kind: "hostEnded" }, recovery: { action: "stop" } });
  assert.equal(events.at(-1).type, "closed");
  assert.equal(api.clips.size, 0);
});
