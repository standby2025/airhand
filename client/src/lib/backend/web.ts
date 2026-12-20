// 网页版：浏览器打开 airhand-web 的端口（或反向代理 / 飞牛统一网关路径），控制端服务跑在那台机器上（web/src/console.rs）。
//
// 会话和桌面版一样走 WebSocket（console.ts），连的是同一个入口下的 `ws`（附加服务器为 `ws?relay=<地址>`）。网页版自己的：
// * 剪贴板在浏览器里同步（navigator.clipboard，HTTP 下支持 paste 同步与 execCommand 回退），规则与桌面版相同；
// * 支持通过 `/api/*` 修改连接的中转服务器与多中继列表、持久化"我的设备"，以及（当本机内置 airhand-server 时）一键开启本机中继。
import type {
  AppInfo,
  Backend,
  Command,
  ConnectOptions,
  LocalRelayControl,
  LocalRelayResult,
  LocalRelayStatus,
  Problem,
  SavedDevice,
  ServerConfig,
  ServerSettings,
  SessionEvent,
  SessionInfo,
  SessionLink,
} from "../api";
import { ConsoleLink, type MediaView } from "../console";
import { getLang } from "../i18n";
import { THEME_KEY, type ThemePref } from "../theme";
import { browserWallpaper, type Wallpaper } from "../wallpaper";

/** 一个会话的剪贴板同步（sid 只在各自 link 内唯一） */
interface Clip {
  link?: ConsoleLink;
  /** connect 返回之后才知道 */
  sid: number | null;
  /** 是否同步 */
  enabled: boolean;
  /** 双方已经一致的剪贴板文本；null 表示还没读到过本机剪贴板（第一次读到的内容不发送） */
  synced: string | null;
}

/** 与 airhand_proto::session::MAX_CLIPBOARD_TEXT 相同（按字符数粗略限制，服务端还会按字节检查） */
const MAX_CLIPBOARD = 1 << 20;
const CLIPBOARD_POLL_MS = 1000;

/** 当前页面所在的基准目录 URL（即使子路径末尾没有 `/` 也能正确拼相对路径） */
function baseUrl(): URL {
  const url = new URL(location.href);
  url.search = "";
  url.hash = "";
  if (!url.pathname.endsWith("/") && !url.pathname.endsWith(".html")) {
    url.pathname += "/";
  }
  return url;
}

/** 同一个地址（也可能在反向代理的子路径下）的 `ws` */
function consoleUrl(relay?: string): string {
  const url = new URL("ws", baseUrl());
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  if (relay) url.searchParams.set("relay", relay);
  return url.href;
}

async function apiJson<T>(subpath: string, init?: RequestInit): Promise<T> {
  const url = new URL(subpath, baseUrl());
  const headers: Record<string, string> = {};
  if (init?.body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const res = await fetch(url.href, {
    ...init,
    cache: "no-store",
    headers: { ...headers, ...(init?.headers as Record<string, string> | undefined) },
  });
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    if (data && typeof data === "object" && typeof (data as { kind?: unknown }).kind === "string") {
      throw data;
    }
    throw { kind: "failed", detail: `HTTP ${res.status}` } satisfies Problem;
  }
  return data as T;
}

/** 附加中转服务器的连接：会话的剪贴板同步复用主 WebConsole 的状态机 */
class WebRelayLink extends ConsoleLink {
  private readonly owner: WebConsole;

  constructor(owner: WebConsole, server: string) {
    super(async () => consoleUrl(server));
    this.owner = owner;
  }

  override connect(
    code: string,
    opts: ConnectOptions,
    view: MediaView | null,
    onEvent: (ev: SessionEvent) => void,
    clipboard: boolean,
  ): Promise<SessionInfo> {
    return this.owner.connectOnLink(this, (c, o, v, ev, cb) => super.connect(c, o, v, ev, cb), code, opts, view, onEvent, clipboard);
  }

  override command(c: Command): Promise<void> {
    return this.owner.commandOnLink(this, (cmd) => super.command(cmd), c);
  }

  override dispose() {
    this.owner.dropLinkClips(this);
    super.dispose();
  }
}

class WebConsole extends ConsoleLink implements Backend {
  readonly kind = "web" as const;
  /** 在浏览器的标签页里，没有自己的窗口 */
  readonly frame = null;

  readonly serverSettings: ServerSettings = {
    get: () => apiJson<ServerConfig>("api/server-config"),
    set: (server, fingerprint) =>
      apiJson<ServerConfig>("api/server-config", {
        method: "POST",
        body: JSON.stringify({ server, fingerprint }),
      }),
    setRelays: (relays) =>
      apiJson<ServerConfig>("api/server-relays", {
        method: "POST",
        body: JSON.stringify({ relays }),
      }),
    open: (server): SessionLink & { dispose(): void } => new WebRelayLink(this, server),
  };

  readonly localRelay: LocalRelayControl = {
    status: () => apiJson<LocalRelayStatus>("api/local-relay"),
    update: (req) =>
      apiJson<LocalRelayResult>("api/local-relay", {
        method: "POST",
        body: JSON.stringify(req),
      }),
  };

  private clips = new Set<Clip>();
  /** 最近一次读到 / 写入的本机剪贴板文本 */
  private clipSeen: string | null = null;
  /** 页面没有焦点时浏览器不让写剪贴板：先记下，回到页面时再写 */
  private clipToWrite: { text: string; revision: number; source: Clip } | null = null;
  private clipRevision = 0;
  private clipWriteTask: Promise<void> | null = null;
  private clipBusy = false;

  constructor() {
    super(async () => consoleUrl());
    setInterval(() => {
      if (document.hasFocus()) void this.syncClipboard(false);
    }, CLIPBOARD_POLL_MS);
    // 在别的程序里复制完切回来：马上同步
    window.addEventListener("focus", () => void this.syncClipboard(false));
  }

  override async appInfo(): Promise<AppInfo> {
    // 界面语言由浏览器决定
    return { ...(await super.appInfo()), lang: getLang() };
  }

  async webHttpsPort(): Promise<number | null> {
    try {
      const info = await apiJson<{ httpsPort?: number | null }>("api/web-info");
      return typeof info?.httpsPort === "number" ? info.httpsPort : null;
    } catch {
      return null;
    }
  }

  override connect(
    code: string,
    opts: ConnectOptions,
    view: MediaView | null,
    onEvent: (ev: SessionEvent) => void,
    clipboard: boolean,
  ): Promise<SessionInfo> {
    return this.connectOnLink(undefined, (c, o, v, ev, cb) => super.connect(c, o, v, ev, cb), code, opts, view, onEvent, clipboard);
  }

  /** 剪贴板同步的开关在浏览器里 */
  override command(c: Command): Promise<void> {
    return this.commandOnLink(undefined, (cmd) => super.command(cmd), c);
  }

  async connectOnLink(
    link: ConsoleLink | undefined,
    rawConnect: (
      code: string,
      opts: ConnectOptions,
      view: MediaView | null,
      onEvent: (ev: SessionEvent) => void,
      clipboard: boolean,
    ) => Promise<SessionInfo>,
    code: string,
    opts: ConnectOptions,
    view: MediaView | null,
    onEvent: (ev: SessionEvent) => void,
    clipboard: boolean,
  ): Promise<SessionInfo> {
    const clip: Clip = { link, sid: null, enabled: clipboard, synced: this.clipSeen };
    this.clips.add(clip);
    const events = (ev: SessionEvent) => {
      if (ev.type === "viewOnly" && (ev.on || ev.locked)) this.pauseClipboard(clip);
      if (ev.type === "clipboard") return this.remoteClipboard(clip, ev.text);
      if (ev.type === "closed") this.clips.delete(clip);
      onEvent(ev);
    };
    try {
      const info = await rawConnect(code, opts, view, events, clipboard);
      clip.sid = info.sid;
      return info;
    } catch (e) {
      this.clips.delete(clip);
      throw e;
    }
  }

  commandOnLink(
    link: ConsoleLink | undefined,
    rawCommand: (c: Command) => Promise<void>,
    c: Command,
  ): Promise<void> {
    if (c.cmd === "clipboardSync") return this.clipboardSync(c.sid, c.enabled, link);
    if (c.cmd === "clipboard") {
      const clip = this.findClip(c.sid, link);
      if (clip) {
        if (clip.synced === c.text) return Promise.resolve();
        clip.synced = c.text;
      }
      this.clipSeen = c.text;
    }
    if (c.cmd === "disconnect") {
      for (const clip of this.clips) {
        if (clip.sid === c.sid && clip.link === link) this.clips.delete(clip);
      }
    }
    return rawCommand(c);
  }

  dropLinkClips(link: ConsoleLink) {
    for (const clip of this.clips) {
      if (clip.link === link) {
        if (this.clipToWrite?.source === clip) this.clipToWrite = null;
        this.clips.delete(clip);
      }
    }
  }

  private findClip(sid: number, link?: ConsoleLink): Clip | undefined {
    return [...this.clips].find((c) => c.sid === sid && c.link === link);
  }

  private sendClipText(clip: Clip, text: string) {
    if (clip.sid === null) return;
    const cmd: Command = { cmd: "clipboard", sid: clip.sid, text };
    const p = clip.link ? clip.link.command(cmd) : super.command(cmd);
    void p.catch(() => {});
  }

  // ───────────────────────── 剪贴板 ─────────────────────────

  /** `ask`：没有权限时请求权限（只在用户操作时这样做，浏览器会弹出询问） */
  private async readClipboard(ask: boolean): Promise<string | null> {
    if (!navigator.clipboard?.readText) return null;
    if (!ask) {
      try {
        const p = await navigator.permissions.query({ name: "clipboard-read" as PermissionName });
        if (p.state !== "granted") return null;
      } catch {
        // 不支持查询这个权限（例如 Firefox）：只在用户操作时读
        return null;
      }
    }
    try {
      return await navigator.clipboard.readText();
    } catch {
      return null;
    }
  }

  private writeClipboard(text: string, source: Clip): Promise<void> {
    this.clipToWrite = { text, revision: ++this.clipRevision, source };
    return this.flushClipboard();
  }

  /** 串行写入，只保留最新待执行值；旧调用的失败不能恢复已经被替换的重试。 */
  private flushClipboard(): Promise<void> {
    if (this.clipWriteTask) return this.clipWriteTask;
    const drain = async () => {
      while (this.clipToWrite !== null) {
        const update = this.clipToWrite;
        if (!navigator.clipboard?.writeText) {
          // HTTP（非安全上下文）没有 navigator.clipboard：尝试 execCommand 回退，不再无限重试
          if (typeof document.createElement === "function" && document.body) {
            const ta = document.createElement("textarea");
            ta.value = update.text;
            ta.readOnly = true;
            ta.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0;pointer-events:none";
            document.body.appendChild(ta);
            try {
              ta.select();
              document.execCommand("copy");
            } catch {
              /* ignore */
            } finally {
              ta.remove();
            }
          }
          if (this.clipToWrite === update) {
            this.clipSeen = update.text;
            this.clipToWrite = null;
          }
          continue;
        }
        try {
          await navigator.clipboard.writeText(update.text);
        } catch {
          if (this.clipToWrite === update) break; // 等下次获得焦点再试
          continue; // 已有更新的值，继续写最新的
        }
        if (this.clipToWrite === update) {
          this.clipSeen = update.text;
          this.clipToWrite = null;
        }
      }
    };
    this.clipWriteTask = drain().finally(() => {
      this.clipWriteTask = null;
    });
    return this.clipWriteTask;
  }

  /** 被控端复制了文本 */
  private remoteClipboard(clip: Clip, text: string) {
    if (!clip.enabled) return;
    clip.synced = text;
    void this.writeClipboard(text, clip);
  }

  /**
   * 本机剪贴板有变化就发给打开了同步的会话。
   *
   * 读到空的时候不发 clipboardCleared：网页版的文件是粘贴时才公告的（见 Session.offerFiles），
   * 浏览器剪贴板里是文件时 readText 也是空的，发了会把刚粘贴的文件撤回。换成文字时 Rust 那边会撤回
   */
  private async syncClipboard(ask: boolean) {
    if (this.clipBusy) return;
    this.clipBusy = true;
    try {
      if (document.hasFocus()) await this.flushClipboard();
      if (this.clipToWrite !== null || this.clipWriteTask !== null) return;
      if (![...this.clips].some((c) => c.enabled && c.sid !== null)) return;
      const revision = this.clipRevision;
      const text = await this.readClipboard(ask);
      // 读取期间收到远端更新：这个读结果属于更早的状态，不能回传。
      if (revision !== this.clipRevision || text === null || text === "" || text.length > MAX_CLIPBOARD) return;
      this.clipSeen = text;
      for (const c of this.clips) {
        if (c.synced === null) {
          c.synced = text;
        } else if (c.sid !== null && c.synced !== text) {
          // 关闭同步的会话也要记下，否则重新打开时会把旧内容发过去
          c.synced = text;
          if (c.enabled) this.sendClipText(c, text);
        }
      }
    } finally {
      this.clipBusy = false;
    }
  }

  private pauseClipboard(clip: Clip) {
    clip.enabled = false;
    clip.synced = null;
    if (this.clipToWrite?.source === clip) this.clipToWrite = null;
  }

  private async clipboardSync(sid: number, enabled: boolean, link?: ConsoleLink) {
    const clip = this.findClip(sid, link);
    if (!clip) return;
    if (!enabled) return this.pauseClipboard(clip);
    clip.enabled = true;
    clip.synced = null;
    // 不补发关闭期间复制的内容，包括恢复控制时暂时没有读取权限的情况。
    const revision = this.clipRevision;
    const text = await this.readClipboard(true);
    if (clip.enabled && revision === this.clipRevision && this.clipToWrite === null && text !== null) {
      clip.synced = text;
      this.clipSeen = text;
    }
  }

  async localClipboardText() {
    const text = await this.readClipboard(true);
    if (text === null) throw { kind: "clipboardBlocked" } satisfies Problem;
    return text;
  }

  // 网页版没有托盘和窗口
  async setLanguage() {}
  /** 未设置时默认深色，用户明确选择的“跟随系统”也必须保存。 */
  async setTheme(theme: ThemePref) {
    localStorage.setItem(THEME_KEY, theme);
  }
  loadWallpaper() {
    return browserWallpaper();
  }
  async saveWallpaper(value: Wallpaper) {
    await browserWallpaper(value);
  }
  onLangChanged() {
    return () => {};
  }
  async setWindowFullscreen() {}
  onWindowFullscreenExit() {
    return () => {};
  }
  async loadDevices(): Promise<SavedDevice[] | null> {
    try {
      return await apiJson<SavedDevice[] | null>("api/devices");
    } catch {
      return null;
    }
  }
  async saveDevices(devices: SavedDevice[]): Promise<void> {
    try {
      await apiJson("api/devices", {
        method: "POST",
        body: JSON.stringify(devices),
      });
    } catch {
      // 未配置持久化目录时忽略
    }
  }
}

export function webBackend(): Backend {
  return new WebConsole();
}
