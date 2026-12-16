// 远程声音的输出：Worker 解码 Opus（audio-decoder.ts：WebCodecs 或 libopus WASM）→ AudioWorklet（HTTPS）
// 或 ScriptProcessorNode（HTTP 非安全上下文，无 AudioWorklet）抖动缓冲 → 扬声器。
//
// * 所有会话共用一个 AudioContext，每个正在播放的会话一个音频节点；
// * 解码后的 PCM 由 Worker 经 MessageChannel 交给抖动缓冲；
// * 音频输出定期报告"正在播放的是被控端哪一刻的声音"，这里换算成本地时间后交给音画同步（在 Worker 里）。
import type { ControlMessage, PlayerMessage, WorkletMessage } from "./audio-worklet";
import workletUrl from "./audio-worklet?worker&url";
import { AUDIO_CHANNELS, AUDIO_RATE } from "./media";
import { JitterBuffer, type JitterStats } from "./jitter";

const CLOCK_INTERVAL = 0.1;

let shared: { ctx: AudioContext; ready: Promise<boolean> } | null = null;

function audioContext() {
  if (shared) return shared;
  let ctx: AudioContext;
  try {
    ctx = new AudioContext({ latencyHint: "interactive", sampleRate: AUDIO_RATE });
  } catch {
    ctx = new AudioContext({ latencyHint: "interactive" });
  }
  const hasWorklet = Boolean(ctx.audioWorklet) && typeof AudioWorkletNode !== "undefined";
  const ready = hasWorklet
    ? ctx.audioWorklet.addModule(workletUrl).then(
        () => true,
        (e) => {
          console.warn("can't load audio worklet, falling back to ScriptProcessorNode", e);
          return false;
        },
      )
    : Promise.resolve(false);
  // 自动播放策略：没有用户操作时 AudioContext 可能处于 suspended，在第一次点击/按键时恢复
  const resume = () => {
    if (ctx.state === "suspended") void ctx.resume().catch(() => {});
  };
  window.addEventListener("pointerdown", resume, { capture: true });
  window.addEventListener("keydown", resume, { capture: true });
  resume();
  shared = { ctx, ready };
  return shared;
}

export class AudioOutput {
  /** 最近一次统计（约每秒更新） */
  stats: JitterStats | null = null;
  onUnsupported: (() => void) | null = null;
  /** 被控端 `hostUs`（微秒）采集的声音在本地 `localMs`（performance.now() 时基）被听到 */
  onClock: ((hostUs: number, localMs: number, appliedMs: number) => void) | null = null;

  private enabled = false;
  private gen = 0;
  private node: AudioWorkletNode | null = null;
  private fallbackNode: ScriptProcessorNode | null = null;
  private fallbackPort: MessagePort | null = null;
  private ctx: AudioContext | null = null;
  /** 把解码那边（Worker）接到音频线程的端口上；null = 停止播放 */
  private readonly attach: (port: MessagePort | null) => void;

  constructor(attach: (port: MessagePort | null) => void) {
    this.attach = attach;
  }

  enable() {
    if (this.enabled) return;
    this.enabled = true;
    const gen = ++this.gen;
    void this.start(gen).catch((e) => {
      if (gen !== this.gen) return;
      console.warn("can't start audio output", e);
      this.onUnsupported?.();
    });
  }

  private async start(gen: number) {
    // 主线程只负责 Web Audio，Opus 能力由实际编解码的 Worker（WebCodecs / libopus WASM）判断。
    const { ctx, ready } = audioContext();
    const workletReady = await ready;
    if (gen !== this.gen) return;
    this.ctx = ctx;

    if (workletReady) {
      const node = new AudioWorkletNode(ctx, "airhand-audio", {
        numberOfInputs: 0,
        numberOfOutputs: 1,
        outputChannelCount: [AUDIO_CHANNELS],
        processorOptions: { inputRate: AUDIO_RATE },
      });
      node.port.onmessage = (e: MessageEvent<WorkletMessage>) => {
        if (gen === this.gen) this.onWorklet(e.data);
      };
      node.connect(ctx.destination);
      this.node = node;
      const pipe = new MessageChannel();
      this.post({ type: "port", port: pipe.port2 }, [pipe.port2]);
      this.attach(pipe.port1);
      return;
    }

    // HTTP 非安全上下文没有 AudioWorklet：回退到 ScriptProcessorNode + 同款 JitterBuffer
    if (typeof ctx.createScriptProcessor !== "function") {
      this.onUnsupported?.();
      return;
    }
    const jb = new JitterBuffer(AUDIO_RATE, ctx.sampleRate, AUDIO_CHANNELS);
    const proc = ctx.createScriptProcessor(512, 0, AUDIO_CHANNELS);
    let sinceStats = 0;
    let sinceClock = Infinity;
    proc.onaudioprocess = (ev) => {
      if (gen !== this.gen) return;
      const buf = ev.outputBuffer;
      const out: Float32Array[] = [];
      for (let c = 0; c < buf.numberOfChannels; c++) out.push(buf.getChannelData(c));
      const n = buf.length;
      const clock = jb.clock();
      jb.pull(out, n);
      sinceClock += n / ctx.sampleRate;
      if (clock && sinceClock >= CLOCK_INTERVAL) {
        sinceClock = 0;
        this.onWorklet({ type: "clock", ctxTime: ev.playbackTime, hostUs: clock.hostUs, appliedMs: clock.appliedMs });
      }
      sinceStats += n;
      if (sinceStats >= ctx.sampleRate) {
        sinceStats = 0;
        this.onWorklet({ type: "stats", ...jb.stats() });
      }
    };
    const pipe = new MessageChannel();
    pipe.port2.onmessage = (e: MessageEvent<PlayerMessage>) => {
      if (gen !== this.gen) return;
      const m = e.data;
      if (m.type === "pcm") jb.push(m.planes, m.start, m.hostUs, Date.now());
      else if (m.type === "extra") jb.setExtraMs(m.ms);
      else if (m.type === "unsupported") this.onWorklet(m);
      else jb.reset();
    };
    proc.connect(ctx.destination);
    this.fallbackNode = proc;
    this.fallbackPort = pipe.port2;
    this.attach(pipe.port1);
  }

  disable() {
    if (!this.enabled) return;
    this.enabled = false;
    this.gen++;
    if (this.node) {
      this.attach(null);
      this.post({ type: "close" });
      this.node.disconnect();
      this.node = null;
    }
    if (this.fallbackNode) {
      this.attach(null);
      this.fallbackPort?.close();
      this.fallbackPort = null;
      this.fallbackNode.onaudioprocess = null;
      this.fallbackNode.disconnect();
      this.fallbackNode = null;
    }
    this.stats = null;
  }

  private onWorklet(m: WorkletMessage) {
    if (m.type === "unsupported") {
      this.onUnsupported?.();
    } else if (m.type === "stats") {
      this.stats = m;
    } else if (m.type === "clock" && this.ctx && this.onClock) {
      // 音频上下文时间 → 本地时间：getOutputTimestamp 给出"此刻扬声器正在播放的位置"，已含输出延迟
      const ts = this.ctx.getOutputTimestamp();
      if (!ts.performanceTime || ts.contextTime === undefined) return;
      this.onClock(m.hostUs, ts.performanceTime + (m.ctxTime - ts.contextTime) * 1000, m.appliedMs);
    }
  }

  private post(m: ControlMessage, transfer: Transferable[] = []) {
    this.node?.port.postMessage(m, transfer);
  }
}
