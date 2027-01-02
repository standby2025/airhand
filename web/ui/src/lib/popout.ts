// 弹出窗口：把对方的一个显示器放到单独的窗口里。本机也有好几个显示器时，一个窗口放到一个显示器上、各自全屏。
//
// 弹出窗口是主窗口用 window.open 打开的同源空白页（about:blank），里面的东西全由主窗口建、主窗口管：
// * 画面的 canvas 照样交给主窗口的 Worker 绘制（console-worker.ts）：解码、连接都还是那一份，不用另外连一次对方。
//   哪一路画面放在哪个窗口里由会话决定（session.ts 的 placeCanvases）；
// * 鼠标键盘由主窗口挂在这个窗口的画面上（会话给每个弹出窗口一个 RemoteInput，见 input.ts）；
// * 工具栏、提示由主窗口的 React 用 portal 渲染进来（PopoutView.tsx），样式表从主窗口复制过来。
import { pageFullscreen } from "./keyboard-lock";
import { watchVisibility } from "./visibility";

/** 等弹出窗口的空白页准备好最多这么久 */
const READY_TIMEOUT_MS = 5000;
const READY_POLL_MS = 20;
/** 关掉窗口时网页不一定收得到 pagehide。 */
const CLOSED_CHECK_MS = 500;

let seq = 0;
/** 开着的弹出窗口：主窗口关掉、刷新时一起关。 */
const opened = new Set<Popout>();
if (typeof window !== "undefined") {
  window.addEventListener("pagehide", () => {
    for (const p of [...opened]) p.close();
  });
}

export class Popout {
  /** 窗口的名字（window.open 的 target） */
  readonly label: string;
  readonly win: Window;
  /** 下面这些在准备好（onReady）之后才有 */
  doc!: Document;
  /** 铺满窗口：画面 + 工具栏。全屏时加上 immersive */
  root!: HTMLDivElement;
  /** 画面的显示区域 */
  host!: HTMLDivElement;
  /** 包着画面的 canvas：键盘焦点、鼠标事件、锁定指针都在它上面 */
  screen!: HTMLDivElement;
  /** 工具栏、提示：React 用 portal 渲染到这里 */
  ui!: HTMLDivElement;

  ready = false;
  closed = false;
  fullscreen = false;
  hidden = false;

  /** 准备好了：可以往里面放 canvas 了 */
  onReady: (() => void) | null = null;
  /** 窗口关掉了（用户关的，或者 close） */
  onClosed: (() => void) | null = null;
  /** 画面的显示区域变了（窗口大小、全屏、所在显示器的缩放） */
  onResize: (() => void) | null = null;
  /** 最小化或还原，不等于关闭。 */
  onVisibilityChange: (() => void) | null = null;
  /** 全屏变了（界面刷新） */
  onChange: (() => void) | null = null;

  private readonly abort = new AbortController();
  private closedTimer: ReturnType<typeof setInterval> | undefined;
  /** 最近一次量到的显示区域（窗口最小化时量不到） */
  private lastViewport: { w: number; h: number } | null = null;

  private constructor(label: string, win: Window, title: string) {
    this.label = label;
    this.win = win;
    opened.add(this);
    this.closedTimer = setInterval(() => this.checkClosed(), CLOSED_CHECK_MS);
    this.waitReady(title);
  }

  /**
   * 打开一个弹出窗口（要在用户操作里调用：浏览器只在点击这类操作里让开新窗口）。打不开（被拦住了）时为 null。
   * 返回时还没准备好，准备好了调用 onReady
   */
  static open(title: string, app?: { width: number; height: number }): Popout | null {
    const prefix = app ? `popout-app-${app.width}x${app.height}-` : "popout-";
    const label = `${prefix}${Date.now().toString(36)}-${(seq++).toString(36)}`;
    let features = `popup,width=${Math.round(window.outerWidth * 0.8)},height=${Math.round(window.outerHeight * 0.8)}`;
    // 应用优先按原始像素打开，过大时等比缩到工作区内。之后用户可以自由移动、缩放。
    if (app && app.width > 0 && app.height > 0) {
      const scale = Math.min(1 / (window.devicePixelRatio || 1),
        screen.availWidth * 0.9 / app.width, screen.availHeight * 0.85 / app.height);
      features = `popup,width=${Math.max(260, Math.round(app.width * scale))},height=${Math.max(160, Math.round(app.height * scale))}`;
    }
    let win: Window | null = null;
    try {
      win = window.open(`about:blank#${label}`, label, features);
    } catch (e) {
      console.warn("can't open a popout window", e);
    }
    return win ? new Popout(label, win, title) : null;
  }

  /** 等新窗口导航到 about:blank#label，再创建页面内容。 */
  private waitReady(title: string) {
    const start = performance.now();
    const tick = () => {
      if (this.closed) return;
      let ok = false;
      try {
        ok = this.win.location.href.endsWith(`#${this.label}`) && this.win.document.readyState === "complete";
      } catch {
        // 还没好
      }
      if (ok) return this.build(title);
      if (performance.now() - start > READY_TIMEOUT_MS) {
        console.warn("the popout window didn't load");
        this.close();
        return;
      }
      setTimeout(tick, READY_POLL_MS);
    };
    // 第一次也不在这里马上看：空白页可能已经好了，调用的地方还没设好 onReady
    setTimeout(tick, 0);
  }

  private build(title: string) {
    const win = this.win;
    const doc = win.document;
    this.doc = doc;
    doc.title = title;
    const html = doc.documentElement;
    html.lang = document.documentElement.lang;
    // 播放窗口始终用深色。
    html.dataset.theme = "dark";
    html.style.colorScheme = "dark";
    // 样式表：开发时是 <style>，打包后是 <link>（相对地址：换成绝对的，空白页的基准地址不一定是主窗口的）
    for (const el of document.head.querySelectorAll('style, link[rel="stylesheet"]')) {
      const copy = doc.importNode(el, true);
      if (el instanceof HTMLLinkElement) (copy as HTMLLinkElement).href = el.href;
      doc.head.appendChild(copy);
    }
    const div = (cls: string) => {
      const d = doc.createElement("div");
      d.className = cls;
      return d;
    };
    this.root = div("popout");
    const stage = div("stage popout-stage");
    this.host = div("canvas-host");
    this.screen = div("remote-screen");
    this.screen.tabIndex = 0;
    this.ui = div("popout-ui");
    this.host.appendChild(this.screen);
    stage.appendChild(this.host);
    this.root.append(stage, this.ui);
    doc.body.appendChild(this.root);

    const signal = this.abort.signal;
    const unVisibility = watchVisibility(doc, (hidden) => {
      this.hidden = hidden;
      this.onVisibilityChange?.();
    });
    signal.addEventListener("abort", unVisibility, { once: true });
    // 显示区域变了：用这个窗口自己的 ResizeObserver（观察的是它的网页）
    const Observer = (win as unknown as typeof globalThis).ResizeObserver;
    const observer = new Observer(() => this.onResize?.());
    observer.observe(this.host);
    signal.addEventListener("abort", () => observer.disconnect());
    this.watchDpr();
    // 网页全屏被浏览器退出了（例如长按 Esc）：窗口也退出
    doc.addEventListener(
      "fullscreenchange",
      () => {
        if (this.fullscreen && !doc.fullscreenElement) void this.setFullscreen(false);
      },
      { signal },
    );
    // 和主窗口一样屏蔽浏览器自带的刷新 / 查找 / 打印等快捷键。
    win.addEventListener(
      "keydown",
      (e) => {
        if (e.key === "F5" || ((e.ctrlKey || e.metaKey) && ["r", "p", "f", "g", "j", "u"].includes(e.key.toLowerCase()))) {
          e.preventDefault();
        }
      },
      { signal },
    );
    win.addEventListener("contextmenu", (e) => e.preventDefault(), { signal });
    // 拖进来的文件不让浏览器打开（会把这一页换掉）
    win.addEventListener("dragover", (e) => e.preventDefault(), { signal });
    win.addEventListener("drop", (e) => e.preventDefault(), { signal });
    win.addEventListener("pagehide", () => this.checkClosed(true), { signal });

    this.ready = true;
    this.onReady?.();
  }

  /** 所在显示器的缩放变了（拖到另一个显示器上）：显示区域的设备像素跟着变，CSS 大小可能没变 */
  private watchDpr() {
    if (this.closed) return;
    const mq = this.win.matchMedia(`(resolution: ${this.win.devicePixelRatio}dppx)`);
    mq.addEventListener(
      "change",
      () => {
        this.onResize?.();
        this.watchDpr();
      },
      { once: true, signal: this.abort.signal },
    );
  }

  /** 窗口关掉了、或者网页被换掉了（放进去的东西都没了）就算关掉了。`gone`：网页正在被卸载 */
  private checkClosed(gone = false) {
    if (this.closed) return;
    let replaced = false;
    try {
      replaced = this.ready && this.win.document !== this.doc;
    } catch {
      replaced = true;
    }
    if (gone || this.win.closed || replaced) this.close();
  }

  /** 显示区域（设备像素）；量不到（例如最小化了）时是上一次的 */
  get viewport(): { w: number; h: number } | null {
    if (!this.ready || this.closed) return this.lastViewport;
    const r = this.host.getBoundingClientRect();
    const dpr = this.dpr;
    if (r.width > 0 && r.height > 0) this.lastViewport = { w: Math.floor(r.width * dpr), h: Math.floor(r.height * dpr) };
    return this.lastViewport;
  }

  /** 这个窗口的设备像素比例（所在显示器的缩放，可能和主窗口不一样） */
  get dpr(): number {
    return this.win.devicePixelRatio || 1;
  }

  setTitle(title: string) {
    if (this.ready && !this.closed && this.doc.title !== title) this.doc.title = title;
  }

  focus() {
    if (this.closed) return;
    this.win.focus();
    if (this.ready) this.screen.focus({ preventScroll: true });
  }

  /** 进入 / 退出全屏（网页全屏 + 键盘锁定）。要进入时在这个窗口里的点击里调用 */
  async setFullscreen(on: boolean) {
    if (!this.ready || this.closed) return;
    this.applyFullscreenFlag(on);
    await pageFullscreen(this.doc).setImmersive(on);
    if (this.closed) return;
    this.screen.focus({ preventScroll: true });
  }

  private applyFullscreenFlag(on: boolean) {
    if (this.fullscreen === on) return;
    this.fullscreen = on;
    this.root.classList.toggle("immersive", on);
    this.onChange?.();
  }

  /** 关掉窗口（之后调用 onClosed）。可以重复调用 */
  close() {
    if (this.closed) return;
    this.closed = true;
    opened.delete(this);
    clearInterval(this.closedTimer);
    this.abort.abort();
    if (!this.win.closed) this.win.close();
    this.onClosed?.();
  }
}
