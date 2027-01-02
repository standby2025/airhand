// 每个窗口一份：同一网页的不同会话共用 navigator.keyboard，弹出窗口有自己的。

type Keyboard = { lock(): Promise<void>; unlock(): void };
const pages = new WeakMap<Document, PageFullscreen>();

export function pageFullscreen(doc: Document) {
  let page = pages.get(doc);
  if (!page) {
    page = new PageFullscreen(doc);
    pages.set(doc, page);
  }
  return page;
}

class PageFullscreen {
  private readonly doc: Document;
  private readonly keyboard?: Keyboard;
  private immersive = false;
  private entering?: Promise<void>;
  private focused = false;
  private request?: Promise<void>;
  private unbind?: () => void;

  constructor(doc: Document) {
    this.doc = doc;
    const { keyboard } = (doc.defaultView?.navigator ?? {}) as { keyboard?: Partial<Keyboard> };
    if (keyboard?.lock && keyboard.unlock) this.keyboard = keyboard as Keyboard;
    doc.addEventListener("fullscreenchange", () => {
      // 进入由 requestFullscreen 的结果处理。这里只跟进浏览器主动退出（例如长按 Esc）。
      if (doc.fullscreenElement) return;
      if (this.request) this.unlock();
    });
  }

  async setImmersive(on: boolean) {
    this.immersive = on;
    if (on) await this.enter();
    else await this.leave();
  }

  private enter() {
    if (this.entering) return this.entering;
    if (this.doc.fullscreenElement) return this.syncLock();
    if (!this.doc.documentElement.requestFullscreen) return;
    this.entering = this.doc.documentElement.requestFullscreen().then(() => {
      // 等待浏览器授权时可能已经退出全屏。
      if (this.immersive) this.syncLock();
      else void this.leave();
    }).catch(() => {}).finally(() => { this.entering = undefined; });
    return this.entering;
  }

  private leave() {
    this.unlock();
    if (this.doc.fullscreenElement) return this.doc.exitFullscreen?.().catch(() => {});
  }

  private unlock() {
    if (this.request) {
      this.request = undefined;
      this.keyboard?.unlock();
    }
  }

  private syncLock() {
    if (!this.focused || !this.doc.fullscreenElement || !this.immersive) return this.unlock();
    if (this.request || !this.keyboard) return;
    const request = this.keyboard.lock();
    this.request = request;
    // 失焦时 unlock() 也取消尚未完成的请求；旧请求的结果不能覆盖新会话。
    void request.catch(() => {
      if (this.request === request) this.request = undefined;
    });
  }

  /** 只给当前可操作的画面（或终端）绑定。切换标签时先解绑旧画面。 */
  bind(screen: HTMLElement) {
    this.unbind?.();
    const doc = this.doc;
    const win = doc.defaultView!;
    const abort = new AbortController();
    const { signal } = abort;
    const blur = () => {
      this.focused = false;
      this.unlock();
    };
    const sync = () => {
      this.focused = !doc.hidden && doc.hasFocus() && screen.contains(doc.activeElement);
      this.syncLock();
    };
    screen.addEventListener("focusin", sync, { signal });
    screen.addEventListener("focusout", blur, { signal });
    win.addEventListener("focus", sync, { signal });
    win.addEventListener("blur", blur, { signal });
    win.addEventListener("pagehide", blur, { signal });
    doc.addEventListener("visibilitychange", sync, { signal });
    sync();
    this.unbind = () => {
      if (signal.aborted) return; // 旧标签晚到的清理不能释放另一个画面的锁
      abort.abort();
      this.unbind = undefined;
      blur();
    };
    return this.unbind;
  }
}
