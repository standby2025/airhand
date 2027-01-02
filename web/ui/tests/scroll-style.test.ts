import assert from "node:assert/strict";
import { test } from "node:test";
import { RemoteInput } from "../src/lib/input.ts";
import { ViewScroll, edgeDepth, followScroll } from "../src/lib/scroll-style.ts";

test("跟随指针：窗口两头对着画面两头，指针出了窗口也不越界，画面放得下时不滚", () => {
  const cases: [string, number, number, number, number][] = [
    ["最左", 0, 1000, 3000, 0],
    ["中间", 500, 1000, 3000, 1000],
    ["最右", 1000, 1000, 3000, 2000],
    ["拖到窗口外左边", -50, 1000, 3000, 0],
    ["拖到窗口外右边", 1200, 1000, 3000, 2000],
    ["画面放得下", 700, 1000, 800, 0],
  ];
  for (const [name, p, view, content, want] of cases) assert.equal(followScroll(p, view, content), want, name);
});

test("边缘深度：只在边上一圈里有，越靠外越深，窗口太小时两圈不重叠", () => {
  const cases: [string, number, number, number, number][] = [
    ["里面", 500, 1000, 64, 0],
    ["刚到左边那一圈", 64, 1000, 64, 0],
    ["左边最外", 0, 1000, 64, -64],
    ["右边最外", 1000, 1000, 64, 64],
    ["拖到窗口外", 1300, 1000, 64, 64],
    ["窗口只有 100：中间以左往左", 30, 100, 64, -20],
    ["窗口只有 100：正中不动", 50, 100, 64, 0],
  ];
  for (const [name, p, view, edge, want] of cases) assert.equal(edgeDepth(p, view, edge), want, name);
});

/**
 * 假的 .canvas-host：在网页的 (0, 40) 处（上面是工具栏），显示区域 1000×600（右边、下边各有 10 像素的滚动条），
 * 画面 3000×2000，现在滚到 (1000, 700)。
 * `fire` 发一个指针事件（默认是没按键的鼠标移动），返回事件，看它有没有被拦下
 */
function fakeHost() {
  const handlers = new Map<string, (e: any) => void>();
  const frames: ((now: number) => void)[] = [];
  const host: any = {
    clientWidth: 1000,
    clientHeight: 600,
    scrollWidth: 3000,
    scrollHeight: 2000,
    scrollLeft: 1000,
    scrollTop: 700,
    getBoundingClientRect: () => ({ left: 0, top: 40, width: 1010, height: 610 }),
    addEventListener(name: string, fn: (e: any) => void) { handlers.set(name, fn); },
    ownerDocument: {
      defaultView: {
        devicePixelRatio: 1,
        requestAnimationFrame: (cb: (now: number) => void) => frames.push(cb),
        cancelAnimationFrame() {},
      },
    },
  };
  const fire = (type: string, init: any = {}) => {
    const e = {
      type, pointerType: "mouse", button: -1, buttons: 0, target: host, stopped: false, prevented: false,
      stopPropagation() { e.stopped = true; },
      preventDefault() { e.prevented = true; },
      ...init,
    };
    handlers.get(type)?.(e);
    return e;
  };
  return { host, fire, frames, handlers };
}

test("滚轮停在横向滚动条上：左右滚；纵向滚动条、交汇角、画面上、Ctrl + 滚轮不管", () => {
  const { host, fire } = fakeHost();
  const s = new ViewScroll(() => "bar", () => {});
  s.attach(host);
  const wheel = (clientX: number, clientY: number, init: any = {}) =>
    fire("wheel", { clientX, clientY, deltaX: 0, deltaY: 120, deltaMode: 0, ...init });

  // 横向滚动条：y 在 40 + 600 到 40 + 610 之间
  assert.equal(wheel(500, 645).prevented, true);
  assert.equal(host.scrollLeft, 1120);
  assert.equal(host.scrollTop, 700);
  wheel(500, 645, { deltaY: -2, deltaMode: 1 }); // 按行算：一行 40 像素
  assert.equal(host.scrollLeft, 1040);
  wheel(500, 645, { deltaX: 30, deltaY: 2 }); // 触控板往右划：取动得多的 deltaX
  assert.equal(host.scrollLeft, 1070);
  wheel(500, 645, { deltaY: 5000 }); // 到画面的边为止
  assert.equal(host.scrollLeft, 2000);

  const untouched: [string, number, number, any?][] = [
    ["纵向滚动条：浏览器自己上下滚", 1005, 340],
    ["两条滚动条交汇的角", 1005, 645],
    ["Ctrl + 滚轮：浏览器缩放", 500, 645, { ctrlKey: true }],
    ["画面上（指针锁定时位置不变，target 也是画面）", 500, 645, { target: {} }],
    ["画面中间", 500, 340],
  ];
  for (const [name, x, y, init] of untouched) assert.equal(wheel(x, y, init).prevented, false, name);
  assert.equal(host.scrollLeft, 2000);
  assert.equal(host.scrollTop, 700);

  // 左右放得下，没有横向滚动条
  host.scrollWidth = 1000;
  assert.equal(wheel(500, 645).prevented, false);
  // 不显示滚动条（适应窗口、自动滚动、边缘滚动）：clientWidth / clientHeight 就是整个大小
  host.scrollWidth = 3000;
  host.clientWidth = 1010;
  host.clientHeight = 610;
  assert.equal(wheel(500, 645).prevented, false);
});

test("边缘滚动：触摸、手写笔持续移动", () => {
  const { host, fire, frames } = fakeHost();
  const s = new ViewScroll(() => "edge", () => {});
  s.attach(host);
  fire("pointermove", { pointerType: "touch", clientX: 500, clientY: 340 });
  assert.equal(fire("pointermove", { pointerType: "touch", clientX: 10, clientY: 340 }).stopped, false);
  assert.equal(frames.length, 1);
});

test("边缘滚动：从外面进来先不移；离开画面里面的元素不算离开", () => {
  const { host, fire, frames } = fakeHost();
  const s = new ViewScroll(() => "edge", () => {});
  s.attach(host);
  // 从工具栏下来，直接进到上边那一圈：不移
  fire("pointermove", { clientX: 500, clientY: 50 });
  assert.equal(frames.length, 0);
  fire("pointermove", { clientX: 500, clientY: 340 });
  // 按下时 RemoteInput 捕获指针、多屏时换了一块画面：里面的元素收到 pointerleave，还在画面上
  fire("pointerleave", { target: {} });
  fire("pointermove", { clientX: 10, clientY: 340 });
  assert.equal(frames.length, 1);
  // 真的离开了：要再进到里面一次
  fire("pointerleave");
  fire("pointermove", { clientX: 10, clientY: 340 });
  assert.equal(frames.length, 1);
});

test("自动滚动：跟着移动走；按下时不移，点到的就是看到的地方", () => {
  const { host, fire, handlers } = fakeHost();
  const s = new ViewScroll(() => "auto", () => {});
  s.attach(host);
  fire("pointermove", { clientX: 1000, clientY: 640 });
  assert.equal(host.scrollLeft, 2000);
  assert.equal(host.scrollTop, 1400);
  assert.equal(handlers.has("pointerdown"), false);
});

test("画面在指针下面移动了：按上次指针位置重发", async () => {
  const batches: any[][] = [];
  const handlers = new Map<string, (e: any) => void>();
  const canvas: any = {
    addEventListener(name: string, fn: (e: any) => void) { handlers.set(name, fn); },
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 100, height: 100 }),
  };
  const input = new RemoteInput(canvas, () => true, (events) => batches.push(events));
  input.interactive = true;
  handlers.get("pointermove")!({ pointerType: "mouse", clientX: 25, clientY: 50, button: -1, buttons: 0 });
  await new Promise((r) => setTimeout(r, 20));
  input.repoint();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(batches, [[{ type: "mouseMove", x: 0.25, y: 0.5 }], [{ type: "mouseMove", x: 0.25, y: 0.5 }]]);
  input.dispose();
});
