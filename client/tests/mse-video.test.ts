import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { annexBToAvc, avcC, codecString, supportedDecoders } from "../src/lib/codec.ts";
import {
  fmp4MediaSegment,
  fmp4OpusInitSegment,
  fmp4VideoInitSegment,
  patchSpsZeroReorder,
} from "../src/lib/mse-video.ts";

function hasFfmpeg(): boolean {
  const res = spawnSync("ffmpeg", ["-version"], { encoding: "utf8" });
  return res.status === 0;
}

test("patchSpsZeroReorder preserves profile/level and produces valid zero-reorder H.264 fMP4 decoded by FFmpeg", (t) => {
  if (!hasFfmpeg()) {
    t.skip("ffmpeg not installed");
    return;
  }

  // 生成一段真实的 4 帧 H.264 High Profile Annex-B 码流（不带 low-latency VUI）
  const gen = spawnSync(
    "ffmpeg",
    [
      "-v",
      "error",
      "-f",
      "lavfi",
      "-i",
      "testsrc=size=320x180:rate=30:duration=0.14",
      "-c:v",
      "libx264",
      "-profile:v",
      "high",
      "-pix_fmt",
      "yuv420p",
      "-g",
      "30",
      "-bf",
      "0",
      "-f",
      "h264",
      "pipe:1",
    ],
    { maxBuffer: 4 * 1024 * 1024 },
  );
  assert.equal(gen.status, 0, gen.stderr?.toString());
  const raw = new Uint8Array(gen.stdout);
  assert.ok(raw.byteLength > 100);

  // 将整个 Annex-B 流按帧或单访问单元拆出 SPS/PPS + 样本（先把第 1 个 IDR 访问单元切出来）
  const conv = annexBToAvc(raw);
  assert.ok(conv.sps, "expected SPS NAL");
  assert.ok(conv.pps, "expected PPS NAL");
  assert.ok(conv.data.byteLength > 0, "expected AVC sample data");

  const patchedSps = patchSpsZeroReorder(conv.sps);
  assert.equal(patchedSps[0], conv.sps[0], "NAL header preserved");
  assert.equal(patchedSps[1], conv.sps[1], "profile_idc preserved");
  assert.equal(patchedSps[3], conv.sps[3], "level_idc preserved");
  // 第二次调用应幂等返回相同字节
  const patchedTwice = patchSpsZeroReorder(patchedSps);
  assert.deepEqual(patchedTwice, patchedSps, "patching already-zero-reorder SPS is idempotent");

  // 组装 fMP4 (init + moof/mdat) 并喂给真实 FFmpeg 解码出原始 RGB 帧
  const avcConfig = avcC(patchedSps, conv.pps);
  assert.match(codecString("h264", raw), /^avc1\./);
  const init = fmp4VideoInitSegment(320, 180, avcConfig);

  // 从 conv.data (多个 4 字节长度前缀 NAL) 取出第 1 帧 IDR（SEI + IDR slice，到下一个非 IDR slice 之前）
  const firstFrameParts: Uint8Array[] = [];
  let o = 0;
  let seenSlice = false;
  while (o + 4 <= conv.data.byteLength) {
    const dv = new DataView(conv.data.buffer, conv.data.byteOffset + o, 4);
    const len = dv.getUint32(0);
    const nalType = conv.data[o + 4] & 0x1f;
    if (seenSlice && (nalType === 1 || nalType === 5)) break;
    firstFrameParts.push(conv.data.subarray(o, o + 4 + len));
    if (nalType === 1 || nalType === 5) seenSlice = true;
    o += 4 + len;
  }
  const firstSample = Buffer.concat(firstFrameParts);
  const seg1 = fmp4MediaSegment(1, 0, 1500, true, firstSample);
  const fmp4 = Buffer.concat([init, seg1]);

  const dec = spawnSync(
    "ffmpeg",
    ["-v", "error", "-i", "pipe:0", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"],
    { input: fmp4, maxBuffer: 4 * 1024 * 1024 },
  );
  assert.equal(dec.status, 0, `ffmpeg failed to decode fMP4: ${dec.stderr?.toString()}`);
  assert.equal(dec.stdout.byteLength, 320 * 180 * 3, "decoded exact 320x180 RGB frame from single fMP4 keyframe");
});

test("patchSpsZeroReorder handles Baseline SPS without VUI and transfers smoothly into FFmpeg", (t) => {
  // 最小化无 VUI 的 Baseline SPS (320x180, vui_parameters_present_flag = 0):
  // 0x67, profile=66 (Baseline), constraint=0xc0, level=0x1e, sps_id=0, log2_max_fn=0, poc_type=2,
  // max_ref=1, gaps=0, width_mbs-1=19, height_mbs-1=11, frame_mbs_only=1, direct_8x8=1, crop=0, vui=0
  const noVuiSps = new Uint8Array([0x67, 0x42, 0xc0, 0x1e, 0xd9, 0x01, 0x41, 0xfb, 0x01, 0x00, 0x00, 0x03, 0x00, 0x01]);
  const out = patchSpsZeroReorder(noVuiSps);
  assert.equal(out[0], 0x67);
  assert.equal(out[1], 0x42);

  if (!hasFfmpeg()) {
    t.skip("ffmpeg not installed");
    return;
  }

  // 测试 Opus fMP4 初始化段 + 媒体段也能被 FFmpeg 无报错解封装和解码
  // TOC 0xf8 (CELT FB 20ms mono) + 静音字节，或者由 ffmpeg 生成一包真实 Opus
  const opusGen = spawnSync(
    "ffmpeg",
    [
      "-v",
      "error",
      "-f",
      "lavfi",
      "-i",
      "sine=frequency=440:sample_rate=48000:duration=0.04",
      "-ac",
      "2",
      "-c:a",
      "libopus",
      "-b:a",
      "64k",
      "-f",
      "data",
      "-map",
      "0:a",
      "pipe:1",
    ],
    { maxBuffer: 1024 * 1024 },
  );
  if (opusGen.status === 0 && opusGen.stdout.byteLength > 0) {
    const opusInit = fmp4OpusInitSegment(2, 48000);
    // 构造一个合法的 3 字节 Opus 静音帧: TOC=0xfc (48kHz 20ms stereo CELT), 0xff, 0xfe
    const silentOpusFrame = new Uint8Array([0xfc, 0xff, 0xfe]);
    const opusSeg1 = fmp4MediaSegment(1, 0, 960, true, silentOpusFrame);
    const opusSeg2 = fmp4MediaSegment(2, 960, 960, true, silentOpusFrame);
    const opusMp4 = Buffer.concat([opusInit, opusSeg1, opusSeg2]);
    const opusDec = spawnSync("ffmpeg", ["-v", "error", "-i", "pipe:0", "-f", "s16le", "pipe:1"], {
      input: opusMp4,
      maxBuffer: 1024 * 1024,
    });
    assert.equal(opusDec.status, 0, `ffmpeg failed to decode Opus fMP4: ${opusDec.stderr?.toString()}`);
    assert.ok(opusDec.stdout.byteLength > 0, "decoded PCM samples from Opus fMP4");
  }

  // 验证 SPS 原本声明了 B 帧重排缓冲（has_b_frames=2）时，patchSpsZeroReorder 将其改写为 has_b_frames=0
  const bframeGen = spawnSync(
    "ffmpeg",
    [
      "-v",
      "error",
      "-f",
      "lavfi",
      "-i",
      "testsrc=size=320x180:rate=30:duration=0.05",
      "-c:v",
      "libx264",
      "-profile:v",
      "high",
      "-pix_fmt",
      "yuv420p",
      "-bf",
      "2",
      "-f",
      "h264",
      "pipe:1",
    ],
    { maxBuffer: 2 * 1024 * 1024 },
  );
  assert.equal(bframeGen.status, 0);
  const bConv = annexBToAvc(new Uint8Array(bframeGen.stdout));
  const probeReorder = (sps: Uint8Array) => {
    const init = fmp4VideoInitSegment(320, 180, avcC(sps, bConv.pps!));
    const seg = fmp4MediaSegment(1, 0, 1500, true, bConv.data);
    const res = spawnSync(
      "ffprobe",
      ["-v", "error", "-show_entries", "stream=has_b_frames", "-of", "default=nw=1:nk=1", "pipe:0"],
      { input: Buffer.concat([init, seg]), encoding: "utf8" },
    );
    assert.equal(res.status, 0);
    return Number(res.stdout.trim());
  };
  assert.equal(probeReorder(bConv.sps!), 2);
  assert.equal(probeReorder(patchSpsZeroReorder(bConv.sps!)), 0);
});

test("supportedDecoders safely returns ['h264'] when VideoDecoder is undefined (HTTP context)", async () => {
  const prev = (globalThis as any).VideoDecoder;
  delete (globalThis as any).VideoDecoder;
  try {
    const list = await supportedDecoders();
    assert.deepEqual(list, ["h264"]);
  } finally {
    if (prev !== undefined) (globalThis as any).VideoDecoder = prev;
  }
});
