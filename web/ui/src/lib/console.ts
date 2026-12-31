// 网页控制台和 airhand-web 的 WebSocket 连接。
//
// 协议见 web/src/protocol.rs。WebSocket、画面和声音的解码、绘制都在 Worker 里（console-worker.ts），
// 这里（主线程）只处理 JSON：
// * 命令 `{"id", "cmd", ...参数}`；对会话的操作就是 Command。输入这类高频消息不带 id，不等回复。
//   命令都经同一个 Worker、同一条 WebSocket，按调用的先后到达；
// * 会话的画面是一个 canvas：交给 Worker（transferControlToOffscreen）之后由它绘制，这边是 MediaView；
// * 画面确认由 Worker 收到画面时自己发（二进制，见 ack.ts）；
// * 显示的延迟 = 控制端服务到被控端的往返 + 这里到控制端服务的往返。
import type {
  AppInfo,
  Codec,
  Command,
  ConnectOptions,
  DevicePresence,
  FileEntry,
  FileError,
  Problem,
  ResumeToken,
  SavedDevice,
  ServerState,
  SessionEvent,
  SessionInfo,
} from "./api";
import { validControlCode } from "./connection-form";
import { LAN_SERVER } from "./devices";
import { FILE_ERRORS, type LocalFiles } from "./files";

import type { AvSyncStats } from "./avsync";
import type { FromWorker, ToWorker } from "./console-worker";
import type { Area, EnhanceLevel } from "./enhance";
import { MseVideoDecoder } from "./fnnas-mse-patch/index.ts";
import type { PlaybackStats } from "./video";
import ConsoleWorker from "./console-worker?worker";
import { rivBackend } from "./riv-module";

/** 读文件时抛出来的东西变成 FileError（不认识的当作读不了） */
function fileError(e: unknown): FileError {
  return typeof e === "string" && (FILE_ERRORS as string[]).includes(e) ? (e as FileError) : "io";
}

/** 会话的画面在 Worker 里，它告诉主线程的 */
export interface ViewOutput {
  /** 第 stream 路画面的大小（像素）变了 */
  size(stream: number, w: number, h: number, firstSeq?: number): void;
  /** 光标包（见 media.ts） */
  cursor(pkt: Uint8Array): void;
  /** 本机实际解不了这种格式 */
  undecodable(codec: Codec, rivVideo?: Codec): void;
  /** 实际播放的 Worker 探测到的格式，用来协商 RIV 视频层。 */
  rivDecoders(codecs: Codec[]): void;
  /** 解出了画面（之前的解码问题没了） */
  recovered(): void;
  /** 约每秒一次：平均解码耗时、音画同步、第 0 路本机绘制 */
  stats(decodeMs: number, sync: AvSyncStats, playback: PlaybackStats): void;
}

/** 主线程对一个会话的画面（在 Worker 里）的操作 */
export interface MediaView {
  readonly id: number;
  readonly rivReady: Promise<void>;
  /** 音画同步是否生效（开关打开且正在播放声音） */
  setSync(on: boolean): void;
  /** 声音输出：音频线程的端口（见 audio.ts）；null = 不播放 */
  setAudio(port: MessagePort | null): void;
  /** 本机麦克风：采集它的音频线程的端口（见 mic.ts），Worker 编码之后发给被控端；null = 不发 */
  setMic(port: MessagePort | null): void;
  setCamera(generation: number, port: MessagePort | null): void;
  /** 声音时钟（见 avsync.ts）：`localMs` 是主线程 performance.now() 的时基 */
  audioClock(hostUs: number, localMs: number, appliedMs: number): void;
  /** 请被控端给每一路画面编一个关键帧（例如刚切回这个会话）。和解码出错时 Worker 自己要的一起限流 */
  requestKeyframe(): void;
  /** 第 stream 路画面（多屏）画在 canvas 上：要看这一路之前交过去（之后主线程不能再画它） */
  addCanvas(stream: number, canvas: HTMLCanvasElement, firstSeq?: number): void;
  /** 第 stream 路画面怎么显示：显示区域（设备像素；null = 1:1 显示）、画面增强的强度（见 enhance.ts） */
  setLayout(stream: number, area: Area | null, enhance: EnhanceLevel): void;
  /** 会话关掉了 */
  dispose(): void;
}

/** 服务取用浏览器里的文件。路径只在指定会话的这一次公告里有意义。 */
type FileRequest = { sid: number; offer: number; req: number; path: string[] } & (
  | { type: "fileList" }
  | { type: "fileRead"; offset: number; len: number }
);

type Incoming =
  | { type: "reply"; id: number; ok?: unknown; err?: Problem }
  | { type: "server"; server: string; state: ServerState; lanTargets?: string[] }
  | { type: "event"; ch: number; event: SessionEvent }
  | { type: "hostOnline"; code: number }
  | { type: "devicePresence"; generation: number; online: number[]; offline: number[] }
  | FileRequest;

/** 二进制消息的类型：这里复制的文件的内容（web/src/protocol.rs 的 BINARY_FILE） */
const BINARY_FILE = 3;
const NO_ERROR = 0xffffffff;
/** 与 airhand-link 的 KEEP_OFFERS 一致：每个会话保留最新和前一次复制的文件。 */
const KEEP_LOCAL = 2;
/** 等一块被控端的文件最多这么久 */
const READ_TIMEOUT_MS = 120_000;

interface Pending {
  resolve: (v: unknown) => void;
  reject: (e: Problem) => void;
  timer: ReturnType<typeof setTimeout>;
}

interface DeviceWatch {
  server: string;
  devices: { code: number; resume: ResumeToken }[];
  update: (presence: DevicePresence) => void;
  generation?: number;
}

/** 会话的一次连接（connect 时选的 ch） */
interface Chan {
  /** connect 返回之后才知道 */
  sid: number | null;
  onEvent: (ev: SessionEvent) => void;
}

/** 与控制端服务的连接断了 */
export const LOST: Problem = { kind: "consoleLost" };
const RECONNECT_MAX_MS = 5000;
const PING_MS = 2000;
const CALL_TIMEOUT_MS = 30_000;
const MAX_PENDING = 128;

export class ConsoleLink {
  private readonly url: () => string;
  private readonly worker: Worker;
  private readonly pingTimer: ReturnType<typeof setInterval>;
  private retryTimer?: ReturnType<typeof setTimeout>;
  private disposed = false;
  private connected = false;
  private retries = 0;
  private nextId = 1;
  private nextCh = 1;
  private nextView = 1;
  private pending = new Map<number, Pending>();
  private openWaiters: { resolve: () => void; reject: (error: Problem) => void }[] = [];
  private chans = new Map<number, Chan>();
  private views = new Map<number, ViewOutput>();
  /** HTTP 下无 WebCodecs 时，按 `${viewId}:${stream}` 在主线程用 MSE 补丁包解码 */
  private mse = new Map<string, MseVideoDecoder>();
  private status: ServerState = { state: "connecting" };
  private statusListeners = new Set<(s: ServerState) => void>();
  private onlineListeners = new Set<(code: number) => void>();
  private deviceWatch?: DeviceWatch;
  private watchGeneration = 0;
  /** 到控制端服务的往返时间（毫秒，平滑后） */
  private rtt: number | null = null;
  /** 这里复制的文件：会话 → 公告 → 用户为这次复制选中的文件。 */
  private local = new Map<number, Map<number, LocalFiles>>();
  private nextOffer = 1;
  private socketGeneration = 0;
  private socketServer?: string;
  private socketTargets: readonly string[] = [];
  get lanTargets() { return this.socketTargets; }
  /** 只在页面初始化时确定。重连不能把现有标签和凭证重新归到另一台中转。 */
  private pageServer?: string;
  /** 在等的被控端的文件的一块 */
  private reads = new Map<number, { resolve: (d: Uint8Array) => void; reject: (e: FileError) => void; timer: ReturnType<typeof setTimeout> }>();
  private nextRead = 1;

  /** `url`：控制端服务的 WebSocket 地址（每次连接前取一次） */
  constructor(url: () => string) {
    this.url = url;
    this.worker = new ConsoleWorker();
    this.worker.onmessage = (e: MessageEvent<FromWorker>) => this.onWorker(e.data);
    void rivBackend.then((backend) => {
      if (!backend || this.disposed) return;
      try { this.post({ t: "riv", backend }); }
      catch (error) { console.warn("can't share RIV decoder with Worker", error); }
    });
    this.open();
    this.pingTimer = setInterval(() => void this.ping(), PING_MS);
  }

  /** 停止重试，释放 Worker 和它的 WebSocket。 */
  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    clearInterval(this.pingTimer);
    clearTimeout(this.retryTimer);
    this.statusListeners.clear();
    this.onlineListeners.clear();
    for (const waiter of this.openWaiters) waiter.reject(LOST);
    this.openWaiters = [];
    this.views.clear();
    this.deviceWatch = undefined;
    this.worker.terminate();
    this.onClose();
  }

  // ───────────────────────── 连接 ─────────────────────────

  private open() {
    if (this.disposed) return;
    try {
      this.post({ t: "open", url: this.url() });
    } catch (e) {
      console.warn("can't get the console's address", e);
      this.reopen();
    }
  }

  private reopen() {
    if (this.disposed) return;
    const delay = Math.min(500 * 2 ** this.retries, RECONNECT_MAX_MS);
    this.retries++;
    this.retryTimer = setTimeout(() => this.open(), delay);
  }

  private onClose() {
    this.connected = false;
    this.socketServer = undefined;
    this.socketTargets = [];
    this.socketGeneration++;
    this.local.clear();
    this.rtt = null;
    for (const r of this.reads.values()) {
      clearTimeout(r.timer);
      r.reject("closed");
    }
    this.reads.clear();
    for (const p of this.pending.values()) {
      clearTimeout(p.timer);
      p.reject(LOST);
    }
    this.pending.clear();
    // 服务那边的会话随这条连接一起结束了（Worker 已经扔掉了它们的通道）：告诉会话，它们会自己重试
    const chans = [...this.chans.values()];
    this.chans.clear();
    for (const c of chans) {
      if (c.sid === null) continue;
      c.onEvent({ type: "closed", reason: LOST, recovery: { action: "after", delayMs: 5_000, failures: 0 } });
    }
    this.setStatus({ state: "disconnected", reason: LOST });
    this.reopen();
  }

  private whenOpen(): Promise<void> {
    if (this.disposed) return Promise.reject(LOST);
    if (this.connected) return Promise.resolve();
    return new Promise((resolve, reject) => this.openWaiters.push({ resolve, reject }));
  }

  private post(m: ToWorker, transfer: Transferable[] = []) {
    this.worker.postMessage(m, transfer);
  }

  private call<T>(cmd: string, args: object = {}): Promise<T> {
    if (!this.connected) return Promise.reject(LOST);
    if (this.pending.size >= MAX_PENDING) {
      this.post({ t: "close", reason: "too many pending calls" });
      return Promise.reject(LOST);
    }
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(LOST);
        // 回复丢了（不应该发生）：断开重来，免得那边留下没人管的会话
        this.post({ t: "close", reason: "command timeout" });
      }, CALL_TIMEOUT_MS);
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject, timer });
      this.post({ t: "send", text: JSON.stringify({ id, cmd, ...args }) });
    });
  }

  /** 不要回复的命令 */
  private notify(c: Command): Promise<void> {
    if (!this.connected) return Promise.reject(LOST);
    this.post({ t: "send", text: JSON.stringify(c) });
    return Promise.resolve();
  }

  private setStatus(s: ServerState) {
    const wasConnected = this.status.state === "connected";
    this.status = s;
    if (this.deviceWatch && wasConnected !== (s.state === "connected")) this.setDeviceWatch(this.deviceWatch);
    for (const l of this.statusListeners) l(s);
  }

  private async ping() {
    if (!this.connected) return;
    const t0 = performance.now();
    try {
      await this.call("ping");
    } catch {
      return;
    }
    const ms = performance.now() - t0;
    this.rtt = this.rtt === null ? ms : this.rtt * 0.7 + ms * 0.3;
  }

  // ───────────────────────── 收到的 ─────────────────────────

  private onWorker(m: FromWorker) {
    if (this.disposed) return;
    switch (m.t) {
      case "open": {
        this.connected = true;
        this.retries = 0;
        const waiters = this.openWaiters;
        this.openWaiters = [];
        for (const waiter of waiters) waiter.resolve();
        return;
      }
      case "closed":
        this.onClose();
        return;
      case "text":
        this.onText(m.text);
        return;
      case "cursor":
        this.views.get(m.id)?.cursor(m.pkt);
        return;
      case "size":
        this.views.get(m.id)?.size(m.stream, m.w, m.h, m.firstSeq);
        return;
      case "rivDecoders":
        this.views.get(m.id)?.rivDecoders(m.codecs);
        return;
      case "undecodable":
        this.views.get(m.id)?.undecodable(m.codec, m.rivVideo);
        return;
      case "recovered":
        this.views.get(m.id)?.recovered();
        return;
      case "stats":
        this.views.get(m.id)?.stats(m.decodeMs, m.sync, m.playback);
        return;
      case "fileData": {
        const r = this.reads.get(m.req);
        if (!r) return;
        this.reads.delete(m.req);
        clearTimeout(r.timer);
        if (m.err === NO_ERROR) r.resolve(m.data);
        else r.reject(FILE_ERRORS[m.err] ?? "io");
        return;
      }
      case "mseDecode": {
        if (!this.views.has(m.id)) return;
        const key = `${m.id}:${m.stream}`;
        let dec = this.mse.get(key);
        if (!dec) {
          dec = new MseVideoDecoder({
            onFrame: (gen, seq, bitmap) =>
              this.post({ t: "mseFrame", id: m.id, stream: m.stream, gen, seq, bitmap }, [bitmap]),
            onError: (gen, fatal) => this.post({ t: "mseError", id: m.id, stream: m.stream, gen, fatal }),
            onNeedKeyframe: () => this.post({ t: "mseKeyframe", id: m.id, stream: m.stream }),
          });
          this.mse.set(key, dec);
        }
        dec.push(m.pkt);
        return;
      }
      case "mseReset":
        this.mse.get(`${m.id}:${m.stream}`)?.reset();
        return;
    }
  }

  private onText(text: string) {
    let msg: Incoming;
    try {
      msg = JSON.parse(text) as Incoming;
    } catch {
      return;
    }
    switch (msg.type) {
      case "reply": {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        clearTimeout(p.timer);
        if (msg.err !== undefined) p.reject(msg.err);
        else p.resolve(msg.ok);
        return;
      }
      case "server":
        // Only the initial report authorizes LAN targets, for this socket alone.
        if (this.socketServer === undefined) this.socketTargets = msg.lanTargets ?? [];
        this.socketServer = msg.server;
        this.setStatus(this.pageServer && this.pageServer !== msg.server
          ? { state: "disconnected", reason: { kind: "relayChanged" } }
          : msg.state);
        return;
      case "event":
        this.onEvent(msg.ch, msg.event);
        return;
      case "hostOnline":
        if (this.pageServer && this.socketServer !== this.pageServer) return;
        for (const l of this.onlineListeners) l(msg.code);
        return;
      case "devicePresence": {
        const watch = this.deviceWatch;
        if (!watch || watch.generation === undefined || msg.generation !== watch.generation
          || !Array.isArray(msg.online) || !Array.isArray(msg.offline)) return;
        const online = new Set(msg.online);
        const offline = new Set(msg.offline);
        const presence = new Map<string, boolean>();
        for (const { code } of watch.devices) {
          if (online.has(code) !== offline.has(code)) presence.set(String(code), online.has(code));
        }
        watch.update(presence);
        return;
      }
      case "fileList":
      case "fileRead":
        void this.answerFile(msg);
        return;
    }
  }

  private async answerFile(msg: FileRequest) {
    const { sid, offer, req, path } = msg;
    const generation = this.socketGeneration;
    const files = this.local.get(sid)?.get(offer);
    let reply: { entries: FileEntry[] } | { data: Uint8Array } | { error: FileError };
    try {
      if (!files) throw "expired";
      reply = msg.type === "fileList"
        ? { entries: await files.list(path) }
        : { data: await files.read(path, msg.offset, msg.len) };
    } catch (e) {
      reply = { error: fileError(e) };
    }
    // req 只在原 WebSocket 内唯一。即使还在同一条连接上，读取期间也可能已撤销公告。
    if (!this.connected || generation !== this.socketGeneration) return;
    if (!this.local.get(sid)?.has(offer)) reply = { error: "expired" };
    if (msg.type === "fileList") {
      this.post({ t: "send", text: JSON.stringify({ cmd: "fileListed", req, ...reply }) });
      return;
    }
    const buf = new ArrayBuffer(9 + ("data" in reply ? reply.data.length : 0));
    const dv = new DataView(buf);
    dv.setUint8(0, BINARY_FILE);
    dv.setUint32(1, req, true);
    dv.setUint32(5, "error" in reply ? FILE_ERRORS.indexOf(reply.error) : NO_ERROR, true);
    if ("data" in reply) new Uint8Array(buf, 9).set(reply.data);
    this.post({ t: "binary", data: buf }, [buf]);
  }

  private onEvent(ch: number, ev: SessionEvent) {
    const chan = this.chans.get(ch);
    if (!chan) return;
    // 被控端测的是它到控制端服务的往返，再加上这一段
    if (ev.type === "stats" && ev.rttMs !== null && this.rtt !== null) ev = { ...ev, rttMs: ev.rttMs + this.rtt };
    if (ev.type === "closed") this.unbind(ch);
    chan.onEvent(ev);
  }

  private unbind(ch: number) {
    const chan = this.chans.get(ch);
    if (!chan) return;
    this.chans.delete(ch);
    if (chan.sid !== null) this.local.delete(chan.sid);
    this.post({ t: "unbind", ch });
  }

  // ───────────────────────── 控制台和会话 ─────────────────────────

  async appInfo(): Promise<AppInfo> {
    // 刚打开时可能还没连上（或者服务暂时不在）：等连上再问
    for (;;) {
      await this.whenOpen();
      try {
        const generation = this.socketGeneration;
        const info = await this.call<AppInfo>("appInfo");
        if (generation !== this.socketGeneration) continue;
        this.pageServer ??= info.server;
        return info;
      } catch (e) {
        if (e !== LOST) throw e;
      }
    }
  }

  async serverStatus(): Promise<ServerState> {
    return this.status;
  }

  onServerStatus(cb: (s: ServerState) => void): () => void {
    this.statusListeners.add(cb);
    return () => void this.statusListeners.delete(cb);
  }

  onHostOnline(cb: (code: number) => void): () => void {
    this.onlineListeners.add(cb);
    return () => void this.onlineListeners.delete(cb);
  }

  watchDevices(server: string, saved: readonly SavedDevice[], update: (presence: DevicePresence) => void) {
    const devices: DeviceWatch["devices"] = [];
    const seen = new Set<string>();
    for (const { server: address, code, resume } of saved) {
      if (!server || server === LAN_SERVER || address !== server || !validControlCode(code) || seen.has(code)
        || !Array.isArray(resume) || resume.length !== 16
        || !resume.every((n) => Number.isInteger(n) && n >= 0 && n <= 255)) continue;
      seen.add(code);
      devices.push({ code: Number(code), resume });
      if (devices.length === 128) break;
    }
    const watch = { server, devices, update };
    this.setDeviceWatch(watch);
    return () => {
      if (this.deviceWatch === watch) this.setDeviceWatch(undefined);
    };
  }

  private nextWatchGeneration() {
    this.watchGeneration = (this.watchGeneration + 1) >>> 0;
    return this.watchGeneration;
  }

  private setDeviceWatch(watch: DeviceWatch | undefined) {
    // 中转断开时本地 WebSocket 可能仍然连着。清除 Rust 端的订阅，避免离开列表后还重发旧凭证。
    if (this.connected && this.deviceWatch?.generation !== undefined) {
      const generation = this.nextWatchGeneration();
      this.post({ t: "send", text: JSON.stringify({ cmd: "watchDevices", generation, devices: [] }) });
    }
    this.deviceWatch = watch;
    if (!watch) return;
    watch.generation = undefined;
    watch.update(new Map());
    const generation = this.nextWatchGeneration();
    if (!watch.devices.length || !this.connected || this.status.state !== "connected") return;
    if (this.socketServer !== watch.server) return;
    watch.generation = generation;
    this.post({ t: "send", text: JSON.stringify({ cmd: "watchDevices", generation, devices: watch.devices }) });
  }

  view(canvas: HTMLCanvasElement, out: ViewOutput): MediaView {
    const id = this.nextView++;
    const offscreen = canvas.transferControlToOffscreen();
    // A missing worker reply must not block the handshake. A late probe
    // still updates the live session through the normal settings path.
    const rivReady = new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, 100);
      this.views.set(id, {
        ...out,
        rivDecoders: (codecs) => {
          clearTimeout(timer);
          out.rivDecoders(codecs);
          resolve();
        },
      });
    });
    this.post({ t: "view", id, canvas: offscreen }, [offscreen]);
    return {
      id,
      rivReady,
      setSync: (on) => this.post({ t: "sync", id, on }),
      setAudio: (port) => this.post({ t: "audio", id, port }, port ? [port] : []),
      setMic: (port) => this.post({ t: "mic", id, port }, port ? [port] : []),
      setCamera: (generation, port) => this.post({ t: "camera", id, generation, port }, port ? [port] : []),
      // Worker 的 performance.now() 从它自己创建时算起：换成绝对时间交过去
      audioClock: (hostUs, localMs, appliedMs) =>
        this.post({ t: "clock", id, hostUs, at: performance.timeOrigin + localMs, appliedMs }),
      requestKeyframe: () => this.post({ t: "keyframe", id }),
      addCanvas: (stream, canvas, firstSeq) => {
        const offscreen = canvas.transferControlToOffscreen();
        this.post({ t: "canvas", id, stream, canvas: offscreen, firstSeq }, [offscreen]);
      },
      setLayout: (stream, area, enhance) => this.post({ t: "layout", id, stream, area, enhance }),
      dispose: () => {
        this.views.delete(id);
        this.post({ t: "drop", id });
      },
    };
  }

  async connect(
    code: string,
    opts: ConnectOptions,
    view: MediaView | null,
    onEvent: (ev: SessionEvent) => void,
    _clipboard: boolean,
    expectedServer: string,
  ): Promise<SessionInfo> {
    // 目标来自本次 WebSocket 的首条状态消息，不复用页面启动时取得的 appInfo。
    // 核对、绑定和发送之间不能 await，以免把配对码或恢复凭证带到下一条连接。
    if (!this.connected || !this.socketServer) throw LOST;
    const lan = expectedServer === LAN_SERVER;
    if ((!lan && this.socketServer !== expectedServer) || (this.pageServer && this.pageServer !== this.socketServer)) {
      throw { kind: "relayChanged" } satisfies Problem;
    }
    if (lan && !this.socketTargets.includes(code)) throw { kind: "lanDenied" } satisfies Problem;
    const ch = this.nextCh++;
    const chan: Chan = { sid: null, onEvent };
    this.chans.set(ch, chan);
    // 先告诉 Worker 这个 ch 的画面画在哪里：会话的第一批数据可能比 connect 的回复先到（终端会话没有画面）
    if (view) this.post({ t: "bind", ch, id: view.id });
    try {
      // Clipboard permission is browser-local, not a Rust connection option.
      const info = lan
        ? await this.call<SessionInfo>("connectLan", { ...opts, resume: null, route: undefined, address: code, ch })
        : await this.call<SessionInfo>("connect", { ...opts, code, ch });
      // A close can be processed after the reply but before this continuation.
      // Never bind a sid to a replacement WebSocket, even on the same relay.
      if (this.chans.get(ch) !== chan) throw LOST;
      chan.sid = info.sid;
      this.local.set(info.sid, new Map());
      this.post({ t: "sid", ch, sid: info.sid });
      return info;
    } catch (e) {
      this.unbind(ch);
      throw e;
    }
  }

  // ───────────────────────── 剪贴板里的文件（见 files.ts） ─────────────────────────

  protected revokeFiles(sid: number) {
    this.local.get(sid)?.clear();
  }

  async offerFiles(sid: number, files: LocalFiles): Promise<void> {
    if (!this.connected) throw LOST;
    const offers = this.local.get(sid);
    if (!offers) throw { kind: "noSession" } satisfies Problem;
    const offer = this.nextOffer++;
    // 被控端可能在命令回复之前就来取文件。
    offers.set(offer, files);
    if (offers.size > KEEP_LOCAL) offers.delete(offers.keys().next().value!);
    try {
      await this.call<void>("offerFiles", { sid, offer, items: files.items() });
    } catch (e) {
      offers.delete(offer);
      throw e;
    }
  }

  async remoteList(sid: number, clip: number, path: string[], recursive: boolean): Promise<FileEntry[]> {
    const r = await this.call<{ entries: FileEntry[]; error: FileError | null }>("remoteList", {
      sid,
      clip,
      path,
      recursive,
    });
    if (r.error) throw r.error;
    return r.entries;
  }

  remoteRead(
    sid: number,
    clip: number,
    file: number,
    path: string[],
    size: number,
    mtime: number | null,
    offset: number,
    len: number,
  ): Promise<Uint8Array> {
    if (!this.connected) return Promise.reject("closed" satisfies FileError);
    const req = this.nextRead++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.reads.delete(req);
        reject("closed" satisfies FileError);
      }, READ_TIMEOUT_MS);
      this.reads.set(req, { resolve, reject, timer });
      this.post({
        t: "send",
        text: JSON.stringify({ cmd: "remoteRead", sid, clip, file, req, path, size, mtime, offset, len }),
      });
    });
  }

  remoteClose(sid: number, file: number) {
    if (this.connected) this.post({ t: "send", text: JSON.stringify({ cmd: "remoteClose", sid, file }) });
  }

  /** 对会话的操作。输入这类高频消息不等回复 */
  command(c: Command): Promise<void> {
    switch (c.cmd) {
      case "input":
      case "ack":
      // 终端的输入、确认、改大小也很频繁：不等回复（和输入一样按先后到达）
      case "terminalInput":
      case "terminalAck":
      case "terminalResize":
        return this.notify(c);
      case "disconnect":
        for (const [ch, chan] of this.chans) if (chan.sid === c.sid) this.unbind(ch);
        return this.notify(c);
      default:
        return this.call<void>(c.cmd, c);
    }
  }
}
