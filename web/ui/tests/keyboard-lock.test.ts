import assert from "node:assert/strict";
import { test } from "node:test";
import { RemoteInput } from "../src/lib/input.ts";
import { pageFullscreen } from "../src/lib/keyboard-lock.ts";

const settle = () => new Promise<void>((resolve) => setImmediate(resolve));

/** 一个窗口。网页全屏和键盘锁都可以延迟返回，模拟等待授权期间切换窗口或会话。 */
function fixture() {
  const calls: string[] = [];
  const keyboard = {
    lock: async () => { calls.push("lock"); },
    unlock: () => { calls.push("unlock"); },
  };
  const win = Object.assign(new EventTarget(), { navigator: { keyboard }, focused: true });
  const doc: any = Object.assign(new EventTarget(), {
    defaultView: win, hasFocus: () => win.focused, hidden: false,
    fullscreenElement: null, activeElement: null,
    documentElement: {
      requestFullscreen: async () => {
        calls.push("enter");
        doc.fullscreenElement = doc.documentElement;
        doc.dispatchEvent(new Event("fullscreenchange"));
      },
    },
    exitFullscreen: async () => {
      calls.push("exit");
      doc.fullscreenElement = null;
      doc.dispatchEvent(new Event("fullscreenchange"));
    },
  });
  const screen: any = Object.assign(new EventTarget(), {
    ownerDocument: doc,
    contains: (el: unknown) => el === screen,
    focus() {
      doc.activeElement = screen;
      screen.dispatchEvent(new Event("focusin"));
    },
    blur() {
      doc.activeElement = null;
      screen.dispatchEvent(new Event("blur"));
      screen.dispatchEvent(new Event("focusout"));
    },
    setPointerCapture() {},
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 100, height: 100 }),
  });
  const fire = (type: string, data: object) => screen.dispatchEvent(Object.assign(new Event(type), data));
  const click = () => {
    screen.focus();
    fire("pointerdown", { pointerType: "mouse", buttons: 1, clientX: 25, clientY: 10 });
    fire("pointerup", { pointerType: "mouse", buttons: 0, clientX: 25, clientY: 10 });
  };
  const page = pageFullscreen(doc);
  const bind = () => page.bind(screen);
  return { doc, win, screen, page, calls, keyboard, bind, click, fire };
}

test("默认只在全屏锁定；全屏切换到仅观看、未连接或不接管的会话时马上放开", async () => {
  const { page, screen, calls, bind, click } = fixture();
  const unbind = bind();
  click();
  assert.deepEqual(calls, []);
  await page.setImmersive(true);
  assert.deepEqual(calls, ["enter", "lock"]);
  unbind();
  click(); // 仅观看、等待连接的画面没有绑定
  assert.deepEqual(calls, ["enter", "lock", "unlock"]);
  const next = bind();
  screen.blur();
  screen.focus();
  await page.setImmersive(false);
  next();
  assert.deepEqual(calls.slice(3), ["lock", "unlock", "lock", "unlock", "exit"]);
});

test("全屏时焦点归菜单或其他窗口就解锁，再聚焦不重复进入全屏", async () => {
  const { page, doc, win, screen, calls, bind, click } = fixture();
  const off = bind();
  screen.focus();
  assert.deepEqual(calls, []);
  click();
  await page.setImmersive(true);
  screen.blur();
  screen.focus();
  win.focused = false;
  win.dispatchEvent(new Event("blur"));
  click(); // 后台窗口不能抢键
  win.focused = true;
  win.dispatchEvent(new Event("focus"));
  doc.hidden = true;
  doc.dispatchEvent(new Event("visibilitychange"));
  assert.deepEqual(calls, ["enter", "lock", "unlock", "lock", "unlock", "lock", "unlock"]);
  off();
});

test("独立窗口的锁互不干扰，解绑不退出全屏", async () => {
  const a = fixture(), b = fixture();
  const stopA = a.bind();
  a.click();
  await a.page.setImmersive(true);
  a.screen.blur();
  const stopB = b.bind();
  b.click();
  await b.page.setImmersive(true);
  stopA();
  assert.deepEqual(a.calls, ["enter", "lock", "unlock"]);
  await a.page.setImmersive(false);
  assert.deepEqual(b.calls, ["enter", "lock"]);
  stopB();
  assert.deepEqual(b.calls, ["enter", "lock", "unlock"]);
});

test("请求网页全屏时会话关闭，晚到的全屏不能锁住新标签", async () => {
  const { bind, doc, click, calls, page } = fixture();
  const entered = Promise.withResolvers<void>();
  const enter = doc.documentElement.requestFullscreen;
  doc.documentElement.requestFullscreen = () => entered.promise.then(enter);
  const off = bind();
  click();
  const pending = page.setImmersive(true);
  off();
  await page.setImmersive(false);
  bind();
  click();
  entered.resolve();
  await pending;
  assert.deepEqual(calls, ["enter", "exit"]);
});

test("全屏切换标签时，旧画面晚到的清理不能释放当前画面的锁", async () => {
  const { screen, page, calls, bind } = fixture();
  screen.focus();
  const old = bind();
  await page.setImmersive(true);
  const current = bind();
  old();
  assert.deepEqual(calls, ["enter", "lock", "unlock", "lock"]);
  current();
  assert.equal(calls.at(-1), "unlock");
});

test("系统退出全屏后点击画面不重新锁定，直到再次全屏", async () => {
  const { page, calls, doc, bind, click } = fixture();
  bind();
  click();
  await page.setImmersive(true);
  await doc.exitFullscreen();
  click();
  assert.deepEqual(calls, ["enter", "lock", "exit", "unlock"]);
  await page.setImmersive(true);
  assert.deepEqual(calls.slice(-2), ["enter", "lock"]);
});

test("锁定尚未完成时失焦，旧结果不能覆盖重新聚焦后的锁", async () => {
  const { bind, click, keyboard, screen, page, calls } = fixture();
  const pending = Promise.withResolvers<void>();
  const lock = keyboard.lock;
  keyboard.lock = () => { calls.push("pending"); return pending.promise; };
  bind();
  click();
  await page.setImmersive(true);
  screen.blur();
  keyboard.lock = lock;
  screen.focus();
  pending.reject(new Error("cancelled"));
  await settle();
  assert.deepEqual(calls, ["enter", "pending", "unlock", "lock"]);
  screen.focus();
  assert.equal(calls.at(-1), "lock");
  screen.blur();
  assert.equal(calls.at(-1), "unlock");
});

test("不支持全屏或拒绝锁定不占用键盘，失败后可以重试", async () => {
  const { bind, click, keyboard, doc, calls, page, screen } = fixture();
  bind();
  click();
  const enter = doc.documentElement.requestFullscreen;
  doc.documentElement.requestFullscreen = undefined;
  await page.setImmersive(true);
  doc.documentElement.requestFullscreen = async () => { throw new Error("denied"); };
  await page.setImmersive(true);
  assert.deepEqual(calls, []);
  doc.documentElement.requestFullscreen = enter;
  const lock = keyboard.lock;
  keyboard.lock = async () => { throw new Error("denied"); };
  await page.setImmersive(true);
  await settle();
  assert.deepEqual(calls, ["enter"]);
  keyboard.lock = lock;
  screen.focus();
  assert.deepEqual(calls, ["enter", "lock"]);
});

test("全屏组合键按顺序发送，窗口失焦释放", async () => {
  const { bind, click, page, screen, win, fire } = fixture();
  const sent: string[] = [];
  const input = new RemoteInput(screen, () => true, (events) => {
    for (const e of events) {
      if (e.type === "key") sent.push(e.code + (e.down ? "+" : "-"));
      if (e.type === "releaseAll") sent.push("release");
    }
  });
  input.interactive = true;
  bind();
  click();
  await page.setImmersive(true);
  for (const [type, code] of [["keydown", "MetaLeft"], ["keydown", "KeyR"], ["keyup", "KeyR"], ["keyup", "MetaLeft"],
    ["keydown", "AltLeft"], ["keydown", "Tab"], ["keyup", "Tab"]]) fire(type, { code });
  win.dispatchEvent(new Event("blur"));
  await settle();
  assert.deepEqual(sent.splice(0), ["MetaLeft+", "KeyR+", "KeyR-", "MetaLeft-", "AltLeft+", "Tab+", "Tab-", "release"]);
  input.dispose();
});
