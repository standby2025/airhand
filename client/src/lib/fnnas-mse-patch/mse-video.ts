// HTTP（非安全上下文，没有 WebCodecs VideoDecoder / AudioDecoder）下的 MSE fMP4 低延迟解码器。
//
// 浏览器在 http://<局域网IP>:<端口> 下隐藏了 WebCodecs，但保留了 MediaSource (MSE)、HTMLVideoElement、
// createImageBitmap、OffscreenCanvas 与 WebGL2：
// 1. 将 H.264 SPS 补充 / 改写 VUI bitstream_restriction（max_num_reorder_frames = 0），让浏览器硬件解码器
//    零重排延迟立即吐出每一帧（避免 High Profile 默认按 DPB 深度缓存多帧导致静态桌面首帧不出画）；
// 2. 封装成极简 ISO BMFF 分片 MP4（ftyp+moov 初始化段 + 每帧 112 字节头的 moof+mdat 媒体段）；
// 3. 连续运动时由 <video>.play() 硬件流式解码（不触发管线 Flush）；画面静止时若最后 1~3 帧停在浏览器
//    预缓冲队列里，35ms 空闲定时器将 currentTime 推到最新帧立即出画，并通过 createImageBitmap 零拷贝
//    传回 Worker 走原有的 OffscreenCanvas / WebGL2 画面增强管线。

const VIDEO_TIMESCALE = 90_000;
const VIDEO_FRAME_TICKS = 1_500; // 16.667ms (60fps 标称时间轴，连续无空洞)
const VIDEO_FRAME_SEC = VIDEO_FRAME_TICKS / VIDEO_TIMESCALE;
const OPUS_TIMESCALE = 48_000;
const OPUS_FRAME_SAMPLES = 960; // 20ms @ 48kHz
const IDLE_FLUSH_MS = 35;
const MAX_PENDING_SEGMENTS = 60;

// ───────────────────── H.264 SPS VUI 零重排补丁 ─────────────────────

const HIGH_PROFILES = new Set([100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135]);

/** 去除 Annex-B RBSP 里的防竞争字节 0x00 0x00 0x03 */
function unescapeRbsp(nalPayload: Uint8Array): Uint8Array {
  const out = new Uint8Array(nalPayload.length);
  let o = 0;
  let zeros = 0;
  for (let i = 0; i < nalPayload.length; i++) {
    const b = nalPayload[i];
    if (zeros === 2 && b === 3 && i + 1 < nalPayload.length && nalPayload[i + 1] <= 3) {
      zeros = 0;
      continue;
    }
    out[o++] = b;
    zeros = b === 0 ? zeros + 1 : 0;
  }
  return out.subarray(0, o);
}

/** 重新插入防竞争字节并拼回 1 字节 NAL 头 */
function escapeRbsp(rbsp: Uint8Array, nalHeader: number): Uint8Array {
  const out: number[] = [nalHeader];
  let zeros = 0;
  for (let i = 0; i < rbsp.length; i++) {
    const b = rbsp[i];
    if (zeros === 2 && b <= 3) {
      out.push(3);
      zeros = 0;
    }
    out.push(b);
    zeros = b === 0 ? zeros + 1 : 0;
  }
  return new Uint8Array(out);
}

/** 计算 RBSP 去掉末尾 stop_one_bit 之后的有效比特数 */
function rbspBitLength(rbsp: Uint8Array): number {
  let last = rbsp.length - 1;
  while (last >= 0 && rbsp[last] === 0) last--;
  if (last < 0) return 0;
  let b = rbsp[last];
  let tz = 0;
  while ((b & 1) === 0) {
    b >>= 1;
    tz++;
  }
  return last * 8 + (7 - tz);
}

class BitReader {
  pos = 0;
  private readonly buf: Uint8Array;
  private readonly len: number;

  constructor(buf: Uint8Array, bitLen: number) {
    this.buf = buf;
    this.len = bitLen;
  }

  get remaining(): number {
    return this.len - this.pos;
  }

  u(n: number): number {
    if (n < 0 || n > 32 || this.pos + n > this.len) throw new Error("SPS EOF");
    let v = 0;
    for (let i = 0; i < n; i++) {
      const bit = (this.buf[this.pos >> 3] >> (7 - (this.pos & 7))) & 1;
      v = v * 2 + bit;
      this.pos++;
    }
    return v;
  }

  ue(): number {
    let zeros = 0;
    while (this.pos < this.len && this.u(1) === 0) {
      if (++zeros > 31) throw new Error("SPS ue overflow");
    }
    if (zeros === 0) return 0;
    return ((1 << zeros) - 1 + this.u(zeros)) >>> 0;
  }

  se(): number {
    const v = this.ue();
    return v & 1 ? (v + 1) >>> 1 : -(v >>> 1);
  }
}

class BitWriter {
  private bytes: number[] = [];
  private cur = 0;
  private bits = 0;

  copyBits(src: Uint8Array, count: number) {
    const fullBytes = count >> 3;
    for (let i = 0; i < fullBytes; i++) this.u(8, src[i]);
    for (let b = fullBytes << 3; b < count; b++) {
      this.u(1, (src[b >> 3] >> (7 - (b & 7))) & 1);
    }
  }

  u(n: number, val: number) {
    for (let i = n - 1; i >= 0; i--) {
      this.cur = (this.cur << 1) | ((val >>> i) & 1);
      if (++this.bits === 8) {
        this.bytes.push(this.cur);
        this.cur = 0;
        this.bits = 0;
      }
    }
  }

  ue(val: number) {
    const code = val + 1;
    const len = 31 - Math.clz32(code);
    for (let i = 0; i < len; i++) this.u(1, 0);
    this.u(len + 1, code);
  }

  finishRbsp(): Uint8Array {
    this.u(1, 1); // rbsp_stop_one_bit
    if (this.bits > 0) this.u(8 - this.bits, 0);
    return new Uint8Array(this.bytes);
  }
}

function writeZeroReorderRestriction(w: BitWriter, maxDecFrameBuffering: number) {
  w.u(1, 1); // motion_vectors_over_pic_boundaries_flag
  w.ue(0); // max_bytes_per_pic_denom
  w.ue(0); // max_bits_per_mb_denom
  w.ue(16); // log2_max_mv_length_horizontal
  w.ue(16); // log2_max_mv_length_vertical
  w.ue(0); // max_num_reorder_frames = 0（无 B 帧，解码后立即输出）
  w.ue(maxDecFrameBuffering); // max_dec_frame_buffering
}

/**
 * 为 H.264 SPS（不含起始码，首字节为 NAL header 0x67/0x27/0x47）注入或改写
 * VUI `max_num_reorder_frames = 0`。Airhand 被控端从不编码 B 帧；声明 0 重排帧后，
 * 浏览器 `<video>` MSE 解码器在收到单帧（如静止桌面首帧）时立即输出，不等待 DPB 填满。
 */
export function patchSpsZeroReorder(sps: Uint8Array): Uint8Array {
  if (sps.length < 4 || (sps[0] & 0x1f) !== 7) return sps;
  try {
    const rbsp = unescapeRbsp(sps.subarray(1));
    const totalBits = rbspBitLength(rbsp);
    if (totalBits < 24) return sps;
    const r = new BitReader(rbsp, totalBits);

    const profileIdc = r.u(8);
    r.u(8); // constraint_set_flags
    r.u(8); // level_idc
    r.ue(); // seq_parameter_set_id

    if (HIGH_PROFILES.has(profileIdc)) {
      const chroma = r.ue();
      if (chroma === 3) r.u(1);
      r.ue(); // bit_depth_luma_minus8
      r.ue(); // bit_depth_chroma_minus8
      r.u(1); // qpprime_y_zero_transform_bypass_flag
      if (r.u(1)) {
        const lists = chroma !== 3 ? 8 : 12;
        for (let i = 0; i < lists; i++) {
          if (r.u(1)) {
            const size = i < 6 ? 16 : 64;
            let last = 8;
            let next = 8;
            for (let j = 0; j < size; j++) {
              if (next !== 0) next = (last + r.se() + 256) & 255;
              last = next === 0 ? last : next;
            }
          }
        }
      }
    }

    r.ue(); // log2_max_frame_num_minus4
    const pocType = r.ue();
    if (pocType === 0) {
      r.ue();
    } else if (pocType === 1) {
      r.u(1);
      r.se();
      r.se();
      const cycle = r.ue();
      for (let i = 0; i < cycle; i++) r.se();
    }

    const maxRefFrames = r.ue();
    const maxDecBuf = Math.max(1, maxRefFrames);
    r.u(1); // gaps_in_frame_num_value_allowed_flag
    r.ue(); // pic_width_in_mbs_minus1
    r.ue(); // pic_height_in_map_units_minus1
    const frameMbsOnly = r.u(1);
    if (!frameMbsOnly) r.u(1);
    r.u(1); // direct_8x8_inference_flag
    if (r.u(1)) {
      r.ue();
      r.ue();
      r.ue();
      r.ue();
    }

    const vuiFlagPos = r.pos;
    const vuiPresent = r.u(1);
    if (!vuiPresent) {
      if (r.remaining !== 0) return sps;
      const w = new BitWriter();
      w.copyBits(rbsp, vuiFlagPos);
      w.u(1, 1); // vui_parameters_present_flag = 1
      w.u(8, 0); // 8 个可选 VUI 段全部置 0
      w.u(1, 1); // bitstream_restriction_flag = 1
      writeZeroReorderRestriction(w, maxDecBuf);
      return escapeRbsp(w.finishRbsp(), sps[0]);
    }

    if (r.u(1)) {
      const idc = r.u(8);
      if (idc === 255) {
        r.u(16);
        r.u(16);
      }
    }
    if (r.u(1)) r.u(1); // overscan
    if (r.u(1)) {
      r.u(3);
      r.u(1);
      if (r.u(1)) {
        r.u(8);
        r.u(8);
        r.u(8);
      }
    }
    if (r.u(1)) {
      r.ue();
      r.ue();
    }
    if (r.u(1)) {
      r.u(32);
      r.u(32);
      r.u(1);
    }
    const skipHrd = () => {
      const cnt = r.ue();
      r.u(4);
      r.u(4);
      for (let i = 0; i <= cnt; i++) {
        r.ue();
        r.ue();
        r.u(1);
      }
      r.u(5);
      r.u(5);
      r.u(5);
      r.u(5);
    };
    const nalHrd = r.u(1);
    if (nalHrd) skipHrd();
    const vclHrd = r.u(1);
    if (vclHrd) skipHrd();
    if (nalHrd || vclHrd) r.u(1);
    r.u(1); // pic_struct_present_flag

    const restrictFlagPos = r.pos;
    const restrictPresent = r.u(1);
    if (!restrictPresent) {
      if (r.remaining !== 0) return sps;
      const w = new BitWriter();
      w.copyBits(rbsp, restrictFlagPos);
      w.u(1, 1); // bitstream_restriction_flag = 1
      writeZeroReorderRestriction(w, maxDecBuf);
      return escapeRbsp(w.finishRbsp(), sps[0]);
    }

    r.u(1); // motion_vectors_over_pic_boundaries_flag
    r.ue(); // max_bytes_per_pic_denom
    r.ue(); // max_bits_per_mb_denom
    r.ue(); // log2_max_mv_length_horizontal
    r.ue(); // log2_max_mv_length_vertical
    const reorderPos = r.pos;
    const numReorder = r.ue();
    const maxDec = r.ue();
    if (numReorder === 0) return sps;
    if (r.remaining !== 0) return sps;

    const w = new BitWriter();
    w.copyBits(rbsp, reorderPos);
    w.ue(0);
    w.ue(Math.max(maxDec, maxDecBuf));
    return escapeRbsp(w.finishRbsp(), sps[0]);
  } catch {
    return sps;
  }
}

// ───────────────────── ISO BMFF fMP4 封装 ─────────────────────

function u16(v: number): Uint8Array {
  return new Uint8Array([(v >>> 8) & 0xff, v & 0xff]);
}

function u32(v: number): Uint8Array {
  return new Uint8Array([(v >>> 24) & 0xff, (v >>> 16) & 0xff, (v >>> 8) & 0xff, v & 0xff]);
}

function ascii(s: string): Uint8Array {
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
  return out;
}

function concat(...parts: Uint8Array[]): Uint8Array {
  let len = 0;
  for (const p of parts) len += p.byteLength;
  const out = new Uint8Array(len);
  let o = 0;
  for (const p of parts) {
    out.set(p, o);
    o += p.byteLength;
  }
  return out;
}

function box(type: string, ...payloads: Uint8Array[]): Uint8Array {
  let size = 8;
  for (const p of payloads) size += p.byteLength;
  const out = new Uint8Array(size);
  const dv = new DataView(out.buffer);
  dv.setUint32(0, size);
  for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
  let o = 8;
  for (const p of payloads) {
    out.set(p, o);
    o += p.byteLength;
  }
  return out;
}

function fullBox(type: string, version: number, flags: number, ...payloads: Uint8Array[]): Uint8Array {
  return box(type, u32(((version & 0xff) << 24) | (flags & 0xffffff)), ...payloads);
}

const UNITY_MATRIX = concat(
  u32(0x00010000),
  new Uint8Array(12),
  u32(0x00010000),
  new Uint8Array(12),
  u32(0x40000000),
);

function mvhdBox(timescale: number): Uint8Array {
  return fullBox(
    "mvhd",
    0,
    0,
    new Uint8Array(8), // creation + modification
    u32(timescale),
    u32(0), // duration
    u32(0x00010000), // rate 1.0
    u16(0x0100), // volume 1.0
    new Uint8Array(10),
    UNITY_MATRIX,
    new Uint8Array(24),
    u32(2), // next_track_ID
  );
}

function tkhdBox(width: number, height: number, isAudio: boolean): Uint8Array {
  return fullBox(
    "tkhd",
    0,
    0x000003,
    new Uint8Array(8),
    u32(1), // track_ID
    u32(0),
    u32(0), // duration
    new Uint8Array(8),
    u16(0), // layer
    u16(0), // alternate_group
    u16(isAudio ? 0x0100 : 0),
    u16(0),
    UNITY_MATRIX,
    u32(width << 16),
    u32(height << 16),
  );
}

function mdhdBox(timescale: number): Uint8Array {
  return fullBox("mdhd", 0, 0, new Uint8Array(8), u32(timescale), u32(0), u16(0x55c4), u16(0));
}

function dinfBox(): Uint8Array {
  return box("dinf", fullBox("dref", 0, 0, u32(1), fullBox("url ", 0, 0x000001)));
}

function emptySampleTables(sampleEntry: Uint8Array): Uint8Array {
  return box(
    "stbl",
    fullBox("stsd", 0, 0, u32(1), sampleEntry),
    fullBox("stts", 0, 0, u32(0)),
    fullBox("stsc", 0, 0, u32(0)),
    fullBox("stsz", 0, 0, u32(0), u32(0)),
    fullBox("stco", 0, 0, u32(0)),
  );
}

function mvexBox(): Uint8Array {
  return box("mvex", fullBox("trex", 0, 0, u32(1), u32(1), u32(0), u32(0), u32(0)));
}

/** 生成 H.264 分片 MP4 初始化段（ftyp + moov） */
export function fmp4VideoInitSegment(width: number, height: number, avcCPayload: Uint8Array): Uint8Array {
  const ftyp = box("ftyp", ascii("isom"), u32(0x200), ascii("isomiso6avc1mp41"));
  const avc1 = box(
    "avc1",
    new Uint8Array(6),
    u16(1), // data_reference_index
    new Uint8Array(16),
    u16(width),
    u16(height),
    u32(0x00480000), // 72 dpi
    u32(0x00480000),
    u32(0),
    u16(1), // frame_count
    new Uint8Array(32), // compressorname
    u16(0x0018), // depth 24
    u16(0xffff),
    box("avcC", avcCPayload),
  );
  const trak = box(
    "trak",
    tkhdBox(width, height, false),
    box(
      "mdia",
      mdhdBox(VIDEO_TIMESCALE),
      fullBox("hdlr", 0, 0, u32(0), ascii("vide"), new Uint8Array(12), ascii("VideoHandler\0")),
      box("minf", fullBox("vmhd", 0, 0x000001, new Uint8Array(8)), dinfBox(), emptySampleTables(avc1)),
    ),
  );
  return concat(ftyp, box("moov", mvhdBox(VIDEO_TIMESCALE), trak, mvexBox()));
}

/** 生成 Opus (48kHz 双声道) 分片 MP4 初始化段（ftyp + moov） */
export function fmp4OpusInitSegment(channels = 2, sampleRate = OPUS_TIMESCALE): Uint8Array {
  const ftyp = box("ftyp", ascii("isom"), u32(0x200), ascii("isomiso6mp41"));
  // OpusSpecificBox (dOps)：Version=0, OutputChannelCount, PreSkip=312, InputSampleRate, OutputGain=0, MappingFamily=0
  const dOps = box("dOps", new Uint8Array([0, channels]), u16(312), u32(sampleRate), u16(0), new Uint8Array([0]));
  const opusEntry = box(
    "Opus",
    new Uint8Array(6),
    u16(1), // data_reference_index
    new Uint8Array(8),
    u16(channels),
    u16(16), // samplesize
    u16(0),
    u16(0),
    u32((sampleRate << 16) >>> 0),
    dOps,
  );
  const trak = box(
    "trak",
    tkhdBox(0, 0, true),
    box(
      "mdia",
      mdhdBox(sampleRate),
      fullBox("hdlr", 0, 0, u32(0), ascii("soun"), new Uint8Array(12), ascii("SoundHandler\0")),
      box("minf", fullBox("smhd", 0, 0, new Uint8Array(4)), dinfBox(), emptySampleTables(opusEntry)),
    ),
  );
  return concat(ftyp, box("moov", mvhdBox(sampleRate), trak, mvexBox()));
}

/**
 * 生成单样本媒体分片（104 字节 moof + 8 字节 mdat 头 + sample，单次分配）。
 * `seqNumber` 从 1 递增；`dts` 与 `duration` 按对应轨的 timescale 计。
 */
export function fmp4MediaSegment(
  seqNumber: number,
  dts: number,
  duration: number,
  key: boolean,
  sample: Uint8Array,
): Uint8Array {
  const moofSize = 104;
  const mdatSize = 8 + sample.byteLength;
  const out = new Uint8Array(moofSize + mdatSize);
  const dv = new DataView(out.buffer);
  const tag = (offset: number, s: string) => {
    for (let i = 0; i < 4; i++) out[offset + i] = s.charCodeAt(i);
  };

  // moof (104B)
  dv.setUint32(0, moofSize);
  tag(4, "moof");

  // mfhd (16B @ 8)
  dv.setUint32(8, 16);
  tag(12, "mfhd");
  dv.setUint32(16, 0);
  dv.setUint32(20, seqNumber >>> 0);

  // traf (80B @ 24)
  dv.setUint32(24, 80);
  tag(28, "traf");

  // tfhd (16B @ 32): flags = 0x020000 (default-base-is-moof)
  dv.setUint32(32, 16);
  tag(36, "tfhd");
  dv.setUint32(40, 0x020000);
  dv.setUint32(44, 1); // track_ID

  // tfdt (20B @ 48): version = 1 (64-bit baseMediaDecodeTime)
  dv.setUint32(48, 20);
  tag(52, "tfdt");
  dv.setUint32(56, 0x01000000);
  dv.setUint32(60, Math.floor(dts / 0x100000000) >>> 0);
  dv.setUint32(64, dts >>> 0);

  // trun (36B @ 68): flags = 0x000701 (data-offset | duration | size | flags)
  dv.setUint32(68, 36);
  tag(72, "trun");
  dv.setUint32(76, 0x000701);
  dv.setUint32(80, 1); // sample_count
  dv.setInt32(84, moofSize + 8); // data_offset -> sample start inside mdat
  dv.setUint32(88, duration >>> 0);
  dv.setUint32(92, sample.byteLength >>> 0);
  dv.setUint32(96, key ? 0x02000000 : 0x01010000);

  // mdat (8B + payload @ 104)
  dv.setUint32(104, mdatSize >>> 0);
  tag(108, "mdat");
  out.set(sample, 112);
  return out;
}

// ───────────────────── 主线程 MSE 视频解码器 ─────────────────────

export interface MseDecodeInput {
  gen: number;
  key: boolean;
  seq: number;
  codec: string;
  width: number;
  height: number;
  avcC?: Uint8Array;
  data: Uint8Array;
}

let hiddenContainer: HTMLDivElement | null = null;

function ensureHiddenContainer(): HTMLDivElement | null {
  if (typeof document === "undefined" || !document.body) return null;
  if (hiddenContainer && hiddenContainer.isConnected) return hiddenContainer;
  const el = document.createElement("div");
  el.setAttribute("aria-hidden", "true");
  el.style.cssText =
    "position:fixed;left:-9999px;top:0;width:1px;height:1px;opacity:0;pointer-events:none;overflow:hidden";
  document.body.appendChild(el);
  hiddenContainer = el;
  return el;
}

/** 当前环境是否支持通过 MSE 解码 H.264 */
export function mseVideoSupported(): boolean {
  if (typeof MediaSource === "undefined" || typeof MediaSource.isTypeSupported !== "function") return false;
  return (
    MediaSource.isTypeSupported('video/mp4; codecs="avc1.64001f"') ||
    MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"')
  );
}

/** 当前环境是否支持通过 MSE 播放 Opus 声音 */
export function mseOpusSupported(): boolean {
  if (typeof MediaSource === "undefined" || typeof MediaSource.isTypeSupported !== "function") return false;
  return MediaSource.isTypeSupported('audio/mp4; codecs="opus"');
}

export class MseVideoDecoder {
  private readonly onFrame: (gen: number, seq: number, bitmap: ImageBitmap) => void;
  private readonly onError: (gen: number, fatal: boolean) => void;
  private readonly onNeedKeyframe: () => void;

  private gen = 0;
  private configKey = "";
  private video: HTMLVideoElement | null = null;
  private ms: MediaSource | null = null;
  private sb: SourceBuffer | null = null;
  private objectUrl: string | null = null;
  private rvfcHandle: number | null = null;

  private segments: Uint8Array[] = [];
  private frames: { idx: number; seq: number }[] = [];
  private nextIdx = 0;
  private latestAppendedIdx = -1;
  private displayedIdx = -1;
  private lastKeyIdx = 0;
  private lastTrimmedIdx = 0;
  private framesSinceKey = 0;
  private decodedAny = false;
  private capturing = false;
  private pendingCaptureIdx = -1;
  private idleTimer: ReturnType<typeof setTimeout> | undefined;

  constructor(opts: {
    onFrame: (gen: number, seq: number, bitmap: ImageBitmap) => void;
    onError: (gen: number, fatal: boolean) => void;
    onNeedKeyframe: () => void;
  }) {
    this.onFrame = opts.onFrame;
    this.onError = opts.onError;
    this.onNeedKeyframe = opts.onNeedKeyframe;
  }

  push(m: MseDecodeInput) {
    if (m.key && m.avcC) {
      const key = `${m.codec}/${m.width}x${m.height}/${m.avcC.join(",")}`;
      if (key !== this.configKey || !this.ms || this.ms.readyState === "closed" || m.gen !== this.gen) {
        if (!this.openPipeline(m.gen, key, m.codec, m.width, m.height, m.avcC)) return;
      }
    } else if (!this.ms || m.gen !== this.gen) {
      this.onNeedKeyframe();
      return;
    }

    if (this.segments.length >= MAX_PENDING_SEGMENTS) {
      this.reset();
      this.onNeedKeyframe();
      return;
    }

    const idx = this.nextIdx++;
    if (m.key) {
      this.lastKeyIdx = idx;
      this.framesSinceKey = 0;
    } else {
      this.framesSinceKey++;
    }
    this.frames.push({ idx, seq: m.seq });
    if (this.frames.length > 96) this.frames.shift();

    this.segments.push(fmp4MediaSegment(idx + 1, idx * VIDEO_FRAME_TICKS, VIDEO_FRAME_TICKS, m.key, m.data));
    this.pump();
    this.armIdleFlush();
  }

  reset() {
    clearTimeout(this.idleTimer);
    this.idleTimer = undefined;
    if (this.video && this.rvfcHandle !== null && typeof this.video.cancelVideoFrameCallback === "function") {
      this.video.cancelVideoFrameCallback(this.rvfcHandle);
    }
    this.rvfcHandle = null;
    if (this.sb && this.ms?.readyState === "open") {
      try {
        if (this.sb.updating) this.sb.abort();
      } catch {
        /* ignore */
      }
    }
    if (this.video) {
      this.video.pause();
      this.video.removeAttribute("src");
      this.video.load();
      this.video.remove();
    }
    if (this.objectUrl) {
      URL.revokeObjectURL(this.objectUrl);
      this.objectUrl = null;
    }
    this.video = null;
    this.ms = null;
    this.sb = null;
    this.configKey = "";
    this.segments = [];
    this.frames = [];
    this.nextIdx = 0;
    this.latestAppendedIdx = -1;
    this.displayedIdx = -1;
    this.lastKeyIdx = 0;
    this.lastTrimmedIdx = 0;
    this.framesSinceKey = 0;
    this.capturing = false;
    this.pendingCaptureIdx = -1;
  }

  dispose() {
    this.gen++;
    this.reset();
  }

  private openPipeline(
    gen: number,
    configKey: string,
    codec: string,
    width: number,
    height: number,
    avcCPayload: Uint8Array,
  ): boolean {
    this.reset();
    this.gen = gen;
    if (typeof MediaSource === "undefined" || typeof document === "undefined") {
      this.onError(gen, true);
      return false;
    }
    const candidates = [
      `video/mp4; codecs="${codec}"`,
      'video/mp4; codecs="avc1.640033"',
      'video/mp4; codecs="avc1.640028"',
      'video/mp4; codecs="avc1.42E01E"',
    ];
    const mime = candidates.find((c) => MediaSource.isTypeSupported(c));
    if (!mime) {
      this.onError(gen, true);
      return false;
    }

    this.configKey = configKey;
    this.decodedAny = false;
    this.segments.push(fmp4VideoInitSegment(width, height, avcCPayload));

    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.autoplay = true;
    video.preload = "auto";
    video.width = 1;
    video.height = 1;
    ensureHiddenContainer()?.appendChild(video);

    const ms = new MediaSource();
    const url = URL.createObjectURL(ms);
    this.video = video;
    this.ms = ms;
    this.objectUrl = url;

    ms.addEventListener(
      "sourceopen",
      () => {
        if (this.ms !== ms) return;
        try {
          const sb = ms.addSourceBuffer(mime);
          sb.mode = "segments";
          sb.addEventListener("updateend", () => {
            if (this.sb !== sb) return;
            this.onUpdateEnd();
          });
          sb.addEventListener("error", (ev) => {
            if (this.sb !== sb) return;
            console.warn("MSE SourceBuffer error", ev);
            this.fail();
          });
          this.sb = sb;
          this.pump();
        } catch (e) {
          console.warn("MSE addSourceBuffer failed", e);
          this.fail();
        }
      },
      { once: true },
    );

    const onMediaReady = () => {
      if (this.video !== video) return;
      this.captureCurrent();
    };
    video.addEventListener("loadeddata", onMediaReady);
    video.addEventListener("seeked", onMediaReady);
    video.addEventListener("timeupdate", onMediaReady);
    video.addEventListener("error", () => {
      if (this.video !== video) return;
      console.warn("MSE video element error", video.error?.code, video.error?.message);
      this.fail();
    });

    if (typeof video.requestVideoFrameCallback === "function") {
      const tick = (_now: number, meta: { mediaTime: number }) => {
        if (this.video !== video) return;
        const idx = Math.max(0, Math.min(this.latestAppendedIdx, Math.floor(meta.mediaTime / VIDEO_FRAME_SEC + 1e-4)));
        if (this.latestAppendedIdx >= 0) this.captureAt(idx);
        this.rvfcHandle = video.requestVideoFrameCallback(tick);
      };
      this.rvfcHandle = video.requestVideoFrameCallback(tick);
    }

    video.src = url;
    return true;
  }

  private fail() {
    const gen = this.gen;
    const fatal = !this.decodedAny;
    this.reset();
    this.onError(gen, fatal);
  }

  private pump() {
    const sb = this.sb;
    if (!sb || sb.updating || this.ms?.readyState !== "open") return;

    // 长时间会话定期裁掉旧 GOP，防止 SourceBuffer 内存增长
    if (this.lastKeyIdx - this.lastTrimmedIdx >= 120 && this.displayedIdx >= this.lastKeyIdx) {
      const end = Math.max(0, (this.lastKeyIdx - 1) * VIDEO_FRAME_SEC);
      this.lastTrimmedIdx = this.lastKeyIdx;
      if (end > 0) {
        try {
          sb.remove(0, end);
          return;
        } catch {
          /* ignore */
        }
      }
    }

    if (this.segments.length === 0) return;
    const batch = this.segments.length === 1 ? this.segments[0] : concat(...this.segments);
    this.segments = [];
    try {
      sb.appendBuffer(batch as Uint8Array<ArrayBuffer>);
    } catch {
      this.fail();
    }
  }

  private onUpdateEnd() {
    this.latestAppendedIdx = this.nextIdx - 1;
    const video = this.video;
    if (video && this.latestAppendedIdx >= 0) {
      const curIdx = Math.floor(video.currentTime / VIDEO_FRAME_SEC);
      const lag = this.latestAppendedIdx - curIdx;
      if (lag > 30 && this.lastKeyIdx > curIdx) {
        try {
          video.currentTime = (this.lastKeyIdx + 0.25) * VIDEO_FRAME_SEC;
        } catch {
          /* ignore */
        }
      }
      video.playbackRate = lag <= 1 ? 1.05 : lag === 2 ? 1.25 : lag <= 5 ? 1.75 : 3.0;
      if (video.paused && this.latestAppendedIdx >= 1) {
        void video.play().catch(() => {});
      }
      if (this.displayedIdx < 0 && video.readyState >= 2) {
        this.captureAt(0);
      }
    }
    if (this.segments.length > 0) this.pump();
  }

  /** 画面静止超过 IDLE_FLUSH_MS 且最新帧还停在浏览器预缓冲队列里时，主动将 currentTime 推到最新帧 */
  private armIdleFlush() {
    clearTimeout(this.idleTimer);
    this.idleTimer = setTimeout(() => {
      this.idleTimer = undefined;
      const video = this.video;
      if (!video || this.latestAppendedIdx < 0 || this.displayedIdx >= this.latestAppendedIdx) return;
      if (this.sb?.updating || this.segments.length > 0) {
        this.armIdleFlush();
        return;
      }
      try {
        video.currentTime = (this.latestAppendedIdx + 0.5) * VIDEO_FRAME_SEC;
      } catch {
        /* ignore */
      }
      // 连续长 P 帧链停下后顺便要一个新关键帧，保证后续零星单帧更新也能瞬时定位
      if (this.framesSinceKey > 30) this.onNeedKeyframe();
    }, IDLE_FLUSH_MS);
  }

  private captureCurrent() {
    const video = this.video;
    if (!video || this.latestAppendedIdx < 0 || video.readyState < 2) return;
    const idx = Math.max(0, Math.min(this.latestAppendedIdx, Math.floor(video.currentTime / VIDEO_FRAME_SEC + 1e-4)));
    this.captureAt(idx);
  }

  private seqFor(idx: number): number {
    let seq = this.frames[0]?.seq ?? 0;
    for (const f of this.frames) {
      if (f.idx <= idx) seq = f.seq;
      else break;
    }
    return seq;
  }

  private captureAt(idx: number) {
    const video = this.video;
    if (!video || video.readyState < 2 || video.videoWidth === 0 || idx <= this.displayedIdx) return;
    if (this.capturing) {
      this.pendingCaptureIdx = Math.max(this.pendingCaptureIdx, idx);
      return;
    }
    const gen = this.gen;
    const seq = this.seqFor(idx);
    this.displayedIdx = idx;
    this.capturing = true;
    createImageBitmap(video)
      .then((bitmap) => {
        if (this.gen !== gen || this.video !== video) {
          bitmap.close();
          return;
        }
        this.decodedAny = true;
        this.onFrame(gen, seq, bitmap);
      })
      .catch(() => {})
      .finally(() => {
        this.capturing = false;
        const next = this.pendingCaptureIdx;
        this.pendingCaptureIdx = -1;
        if (next > this.displayedIdx) this.captureAt(next);
      });
  }
}

// ───────────────────── 主线程 MSE Opus 音频播放器 ─────────────────────

export class MseOpusPlayer {
  private audio: HTMLAudioElement | null = null;
  private ms: MediaSource | null = null;
  private sb: SourceBuffer | null = null;
  private objectUrl: string | null = null;
  private segments: Uint8Array[] = [];
  private nextIdx = 0;
  private extraSec = 0;

  constructor() {
    this.open();
  }

  setExtraDelay(ms: number) {
    this.extraSec = Math.max(0, ms) / 1000;
  }

  reset() {
    this.close();
    this.open();
  }

  push(start: boolean, data: Uint8Array) {
    if (start && this.nextIdx > 0 && this.segments.length > 15) {
      this.reset();
    }
    if (!this.ms || this.ms.readyState === "closed") this.open();
    if (this.segments.length > 50) {
      // 积压超过 1s：丢弃旧包贴近实时边缘
      this.segments.splice(this.sb ? 0 : 1);
    }
    const idx = this.nextIdx++;
    this.segments.push(fmp4MediaSegment(idx + 1, idx * OPUS_FRAME_SAMPLES, OPUS_FRAME_SAMPLES, true, data));
    this.pump();
  }

  close() {
    if (this.sb && this.ms?.readyState === "open") {
      try {
        if (this.sb.updating) this.sb.abort();
      } catch {
        /* ignore */
      }
    }
    if (this.audio) {
      this.audio.pause();
      this.audio.removeAttribute("src");
      this.audio.load();
      this.audio.remove();
    }
    if (this.objectUrl) {
      URL.revokeObjectURL(this.objectUrl);
      this.objectUrl = null;
    }
    this.audio = null;
    this.ms = null;
    this.sb = null;
    this.segments = [];
    this.nextIdx = 0;
  }

  private open() {
    if (!mseOpusSupported() || typeof document === "undefined") return;
    this.segments = [fmp4OpusInitSegment(2, OPUS_TIMESCALE)];
    this.nextIdx = 0;
    const audio = document.createElement("audio");
    audio.autoplay = true;
    ensureHiddenContainer()?.appendChild(audio);
    const ms = new MediaSource();
    const url = URL.createObjectURL(ms);
    this.audio = audio;
    this.ms = ms;
    this.objectUrl = url;

    ms.addEventListener(
      "sourceopen",
      () => {
        if (this.ms !== ms) return;
        try {
          const sb = ms.addSourceBuffer('audio/mp4; codecs="opus"');
          sb.mode = "segments";
          sb.addEventListener("updateend", () => {
            if (this.sb !== sb) return;
            this.onUpdateEnd();
          });
          this.sb = sb;
          this.pump();
        } catch {
          this.close();
        }
      },
      { once: true },
    );
    audio.src = url;
  }

  private pump() {
    const sb = this.sb;
    if (!sb || sb.updating || this.ms?.readyState !== "open" || this.segments.length === 0) return;
    const batch = this.segments.length === 1 ? this.segments[0] : concat(...this.segments);
    this.segments = [];
    try {
      sb.appendBuffer(batch as Uint8Array<ArrayBuffer>);
    } catch {
      this.close();
    }
  }

  private onUpdateEnd() {
    const audio = this.audio;
    const sb = this.sb;
    if (audio && sb && sb.buffered.length > 0) {
      const end = sb.buffered.end(sb.buffered.length - 1);
      const targetLag = 0.06 + this.extraSec;
      const lag = end - audio.currentTime;
      if (lag > targetLag + 0.25) {
        try {
          audio.currentTime = Math.max(0, end - targetLag);
        } catch {
          /* ignore */
        }
      } else {
        audio.playbackRate = lag > targetLag + 0.04 ? 1.05 : lag < targetLag - 0.03 ? 0.98 : 1.0;
      }
      if (audio.paused && end - sb.buffered.start(0) >= 0.04) {
        void audio.play().catch(() => {});
      }
      if (end > 20 && audio.currentTime > 12 && !sb.updating && this.segments.length === 0) {
        try {
          sb.remove(0, audio.currentTime - 2);
          return;
        } catch {
          /* ignore */
        }
      }
    }
    if (this.segments.length > 0) this.pump();
  }
}
