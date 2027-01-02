import assert from "node:assert/strict";
import { test } from "node:test";
import { storeHarness } from "./helpers/store.ts";

function loadStore(prefs: Map<string, string>, extra: object = {}) {
  return storeHarness({}, {
    localStorage: { getItem: (k: string) => prefs.get(k), setItem: (k: string, v: string) => prefs.set(k, v) },
    ...extra,
  }).store;
}

test("视频格式只使用浏览器实际探测到的能力", () => {
  const store = loadStore(new Map());
  assert.equal(store.get().decoders.length, 0);
  store.setDecoders(["h265", "h264"]);
  assert.deepEqual(store.get().decoders, ["h265", "h264"]);
  store.setDecoders(["h264"]);
  assert.deepEqual(store.get().decoders, ["h264"]);
});

test("选路偏好保存在控制端，未知值回退到自动", () => {
  const prefs = new Map<string, string>();
  const load = () => loadStore(prefs);
  assert.equal(load().get().route, "auto");
  for (const policy of ["preferDirect", "relayOnly", "auto"]) {
    load().setRoute(policy);
    assert.equal(load().get().route, policy);
  }
  prefs.set("airhand.route", "invalid");
  assert.equal(load().get().route, "auto");
});

test("悬浮条默认在顶部自动隐藏，固定和位置一同保存", () => {
  const prefs = new Map<string, string>();
  const store = loadStore(prefs);
  assert.deepEqual(structuredClone(store.get().toolbar), { edge: "top", pinned: false });
  store.setToolbar({ edge: "bottom" });
  store.setToolbar({ pinned: true });
  assert.deepEqual(structuredClone(loadStore(prefs).get().toolbar), { edge: "bottom", pinned: true });
  prefs.set("airhand.toolbarEdge", "invalid");
  assert.equal(loadStore(prefs).get().toolbar.edge, "top");
});

test("无法保存时本次仍可固定，之后写入成功清除提示", () => {
  const prefs = new Map<string, string>();
  let writable = false;
  const store = loadStore(prefs, { localStorage: { setItem() { if (!writable) throw Error("read-only"); } } });
  store.setToolbar({ pinned: true });
  assert.equal(store.get().toolbar.pinned, true);
  assert.equal(store.get().toolbarSaveFailed, true);
  writable = true;
  store.setToolbar({ pinned: false });
  assert.equal(store.get().toolbarSaveFailed, false);
});

test("连接时播放远程声音默认开启，存储在浏览器中", () => {
  const prefs = new Map<string, string>();
  const store = loadStore(prefs);
  assert.equal(store.get().playRemoteSound, true);
  store.setPlayRemoteSound(false);
  assert.equal(loadStore(prefs).get().playRemoteSound, false);
  store.setPlayRemoteSound(true);
  assert.equal(loadStore(prefs).get().playRemoteSound, true);
});

test("声音偏好保存失败时提示用户，本次仍能静音，下次保存成功清除提示", () => {
  const store = loadStore(new Map(), { localStorage: { setItem(_k: string, v: string) { if (v === "0") throw Error("read-only"); } } });
  store.setPlayRemoteSound(false);
  assert.equal(store.get().soundSaveFailed, true);
  assert.equal(store.get().playRemoteSound, false);
  store.setPlayRemoteSound(true);
  assert.equal(store.get().soundSaveFailed, false);
});

test("软件光标默认关闭，尊重浏览器中的偏好", () => {
  const prefs = new Map<string, string>();
  assert.equal(loadStore(prefs).get().softwareCursor, false);
  prefs.set("airhand.softwareCursor", "1");
  assert.equal(loadStore(prefs).get().softwareCursor, true);
});

test("切换窗口全屏时同步刷新当前会话，不等下一帧或远端光标", () => {
  const store = loadStore(new Map());
  const refreshed: unknown[] = [];
  for (const id of ["a", "b"]) {
    store.add({ id, kind: "desktop", setVisible() {}, setForeground() {}, refreshCursor() { refreshed.push([id, store.get().immersive]); } });
  }
  store.setImmersive(true);
  store.setImmersive(false);
  assert.deepEqual(refreshed, [["b", true], ["b", false]]);
});
