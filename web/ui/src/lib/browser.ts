// 同源控制台连接与浏览器剪贴板同步。协议类型本身不启动 Worker 或访问浏览器。
import type { Command, ConnectOptions, Problem, SavedDevice, SessionEvent, SessionInfo } from "./api";
import { ConsoleLink, type MediaView } from "./console";

/** 一个会话的剪贴板同步 */
interface ClipboardSession {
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

/** 同一个地址（也可能在反向代理的子路径下）的 `ws` */
function consoleUrl(): string {
  const url = new URL("ws", location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.search = "";
  url.hash = "";
  return url.href;
}

class BrowserConsole extends ConsoleLink {
  private clips = new Set<ClipboardSession>();
  private readonly pollTimer: ReturnType<typeof setInterval>;
  private readonly onFocus = () => void this.syncClipboard();
  /** 页面没有焦点时浏览器不让写剪贴板：先记下，回到页面时再写 */
  private clipToWrite: { text: string; source: ClipboardSession } | null = null;
  private clipRevision = 0;
  private clipWriteTask: Promise<void> | null = null;
  private clipBusy = false;
  /** 仅在 AIRHAND_WEB_PASSWORD 已设置且后端明确返回 enabled: true 时开启设备记录持久化 */
  private devicesEnabled = false;

  constructor() {
    super(consoleUrl);
    this.pollTimer = setInterval(() => {
      if (document.hasFocus()) void this.syncClipboard();
    }, CLIPBOARD_POLL_MS);
    // 在别的程序里复制完切回来：马上同步
    window.addEventListener("focus", this.onFocus);
  }

  override dispose() {
    clearInterval(this.pollTimer);
    window.removeEventListener("focus", this.onFocus);
    for (const clip of this.clips) this.detachClipboard(clip);
    super.dispose();
  }

  override async connect(
    code: string,
    opts: ConnectOptions,
    view: MediaView | null,
    onEvent: (ev: SessionEvent) => void,
    clipboard: boolean,
    expectedServer: string,
  ): Promise<SessionInfo> {
    const clip: ClipboardSession = { sid: null, enabled: clipboard, synced: null };
    this.clips.add(clip);
    const events = (ev: SessionEvent) => {
      if (ev.type === "viewOnly" && (ev.on || ev.locked)) this.pauseClipboard(clip);
      if (ev.type === "clipboard") return this.remoteClipboard(clip, ev.text);
      if (ev.type === "closed") this.detachClipboard(clip);
      onEvent(ev);
    };
    try {
      const info = await super.connect(code, opts, view, events, clipboard, expectedServer);
      ++this.clipRevision;
      clip.sid = info.sid;
      if (!clip.enabled && opts.mode.kind === "desktop" && this.clips.has(clip)) {
        void super.command({ cmd: "clipboardSync", sid: info.sid, enabled: false }).catch(() => {});
      }
      return info;
    } catch (e) {
      this.detachClipboard(clip);
      throw e;
    }
  }

  /** 读写在浏览器；撤销也要到达服务端的文件层。 */
  override command(c: Command): Promise<void> {
    if (c.cmd === "clipboardSync") return this.clipboardSync(c.sid, c.enabled);
    if (c.cmd === "disconnect") {
      for (const clip of this.clips) if (clip.sid === c.sid) this.detachClipboard(clip);
    }
    return super.command(c);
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

  private writeClipboard(text: string, source: ClipboardSession): Promise<void> {
    ++this.clipRevision;
    this.clipToWrite = { text, source };
    return this.flushClipboard();
  }

  /** 串行写入，只保留最新待执行值；旧调用的失败不能恢复已经被替换的重试。 */
  private flushClipboard(): Promise<void> {
    if (this.clipWriteTask) return this.clipWriteTask;
    const drain = async () => {
      while (this.clipToWrite !== null) {
        const update = this.clipToWrite;
        try {
          await navigator.clipboard.writeText(update.text);
        } catch {
          if (this.clipToWrite === update) break; // 等下次获得焦点再试
          continue; // 已有更新的值，继续写最新的
        }
        if (this.clipToWrite === update) {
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
  private remoteClipboard(clip: ClipboardSession, text: string) {
    if (!clip.enabled) return;
    clip.synced = text;
    void this.writeClipboard(text, clip);
  }

  /**
   * 本机剪贴板有变化就发给打开了同步的会话。
   *
   * 读到空的时候不发 clipboardCleared：文件是粘贴时才公告的（见 RemoteSession.offerFiles），
   * 浏览器剪贴板里是文件时 readText 也是空的，发了会把刚粘贴的文件撤回。换成文字时 Rust 那边会撤回
   */
  private async syncClipboard() {
    if (this.clipBusy) return;
    this.clipBusy = true;
    try {
      if (document.hasFocus()) await this.flushClipboard();
      if (this.clipToWrite !== null || this.clipWriteTask !== null) return;
      if (![...this.clips].some((c) => c.enabled && c.sid !== null)) return;
      const revision = this.clipRevision;
      const text = await this.readClipboard(false);
      // 读取期间收到远端更新：这个读结果属于更早的状态，不能回传。
      if (revision !== this.clipRevision || text === null || text.length > MAX_CLIPBOARD) return;
      for (const c of this.clips) {
        if (!c.enabled || c.sid === null) continue;
        if (c.synced !== null && text !== "" && c.synced !== text) {
          void super.command({ cmd: "clipboard", sid: c.sid, text }).catch(() => {});
        }
        c.synced = text;
      }
    } finally {
      this.clipBusy = false;
    }
  }

  private pauseClipboard(clip: ClipboardSession) {
    ++this.clipRevision;
    clip.enabled = false;
    clip.synced = null;
    // 网页版由浏览器管理授权；恢复同步时也不能再取上一次授权的文件。
    if (clip.sid !== null) this.revokeFiles(clip.sid);
    if (this.clipToWrite?.source === clip) this.clipToWrite = null;
  }

  private detachClipboard(clip: ClipboardSession) {
    // 断开后重新获得焦点，也不能补写已经关闭的会话留下的文本。
    this.pauseClipboard(clip);
    this.clips.delete(clip);
  }

  private async clipboardSync(sid: number, enabled: boolean) {
    const clip = [...this.clips].find((c) => c.sid === sid);
    if (!clip) return;
    if (!enabled) {
      this.pauseClipboard(clip);
      return super.command({ cmd: "clipboardSync", sid, enabled });
    }
    clip.enabled = true;
    clip.synced = null;
    // 不补发关闭期间复制的内容，包括恢复控制时暂时没有读取权限的情况。
    const revision = ++this.clipRevision;
    const [text] = await Promise.all([this.readClipboard(true), super.command({ cmd: "clipboardSync", sid, enabled })]);
    if (clip.enabled && clip.synced === null && revision === this.clipRevision && !this.clipWriteTask && this.clipToWrite === null && text !== null) {
      clip.synced = text;
    }
  }

  async localClipboardText() {
    const text = await this.readClipboard(true);
    if (text === null) throw { kind: "clipboardBlocked" } satisfies Problem;
    return text;
  }

  // 仅在设置 AIRHAND_WEB_PASSWORD 时由后端持久化脱敏设备记录（严格剔除 resume 凭证）；
  // 未设置密码时返回 null，保持上游仅内存行为。
  async loadDevices(): Promise<SavedDevice[] | null> {
    try {
      const url = new URL("api/fnnas/devices", location.href).href;
      const r = await fetch(url, { credentials: "same-origin" });
      if (!r.ok) {
        this.devicesEnabled = false;
        return null;
      }
      const data = (await r.json()) as { enabled?: boolean; devices?: SavedDevice[] | null };
      if (data.enabled !== true || !Array.isArray(data.devices)) {
        this.devicesEnabled = false;
        return null;
      }
      this.devicesEnabled = true;
      return data.devices.map(({ resume: _resume, ...rest }) => ({ ...rest, resume: null }));
    } catch {
      this.devicesEnabled = false;
      return null;
    }
  }

  async saveDevices(devices: SavedDevice[]): Promise<void> {
    if (!this.devicesEnabled) return;
    const sanitized = devices.map(({ resume: _resume, ...rest }) => ({ ...rest, resume: null }));
    const url = new URL("api/fnnas/devices", location.href).href;
    const r = await fetch(url, {
      method: "PUT",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ devices: sanitized }),
    });
    if (!r.ok) throw new Error(`save devices failed: HTTP ${r.status}`);
  }
}

export const api = new BrowserConsole();
