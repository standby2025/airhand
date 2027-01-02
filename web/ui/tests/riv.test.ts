import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { crc32 } from "node:zlib";
import { test } from "node:test";
import { installRiv, RivDecoder, rivVideoMask } from "../src/lib/riv.ts";
import { VideoPlayer } from "../src/lib/video.ts";

// desktop/host/src/runtime/encoder/riv.rs::cropped_video_keeps_the_desktop_and_reveals_exact_pixels
// 320×256 黑屏 → 右下白色视频窗口 → 修改桌面第一个像素 → 撤掉窗口，恢复原黑底。
const records = [
  "AAAAAAAAAAcBQAEAAB4EmnXZUAAAAAEAAAAAAQAAAAEDADSfOSUEox2zxgEAAAAEf6nbgQEAAABamkfB",
  "AAAAAgAAAAEGAMAAgACAAIAAAAAAAAAAAAAAAAABZ0LAFIxoIESagICAg8IhGoAAAAABaM48gAAAAAFluAAECf//+HooAAgkeTFycnJycnJ1i66666666666666666666666666666666666666666666666666666668JKTZkI=",
  "AAAAAwAAAAEGAMAAgACAAIAAAAACAQAAACgAAAACAQAE7+X+GQr4X4OC5cEhEQAADALA6VnQ9K+HxBGE+xPfyLQCNDZQtQ==",
  "AAAABAAAAAMBAAAAAwAAHDa+iGiyJes=",
].map((b) => new Uint8Array(Buffer.from(b, "base64")));
const wasm = new URL("../../../target/airhand-cache/web/riv_web.wasm", import.meta.url);

test("RIV：从模块所在目录加载 Wasm，资源不可用时只禁用 RIV", async (t) => {
  const previous = globalThis.document;
  Object.assign(globalThis, { document: {} });
  t.after(() => { globalThis.document = previous; });
  t.mock.method(console, "warn", () => {});
  const requests: string[] = [];
  t.mock.method(globalThis, "fetch", async (url: URL) => {
    requests.push(url.href);
    return requests.length === 1 ? new Response(readFileSync(wasm)) : new Response(null, { status: 404 });
  });
  const load = async (key: string) => (await import(new URL(`../src/lib/riv-module.ts?${key}`, import.meta.url).href)).rivBackend;
  assert.ok(await load("available") instanceof WebAssembly.Module);
  assert.equal(await load("missing"), null);
  assert.deepEqual(requests, [wasm.href, wasm.href]);
});

test("RIV VideoSet 使用会话编号，不隐含 H.264，不混入 AV1 High", () => {
  assert.equal(rivVideoMask([]), 0);
  assert.equal(rivVideoMask(["riv", "av1High"]), 0);
  assert.equal(rivVideoMask(["av1", "av1"]), 4);
  assert.equal(rivVideoMask(["h265"]), 8);
  assert.equal(rivVideoMask(["h264"]), 16);
});

test("RIV Wasm：从独立桌面头选择后续视频层，切换时重新确认格式", () => {
  installRiv(new WebAssembly.Module(readFileSync(wasm)));
  const decoder = new RivDecoder();
  for (const [id, codec] of [[2, "av1"], [0, null], [3, "h265"], [4, "h264"]] as const) {
    const key = records[0].slice();
    key[14] = id;
    const config = crc32(key.subarray(0, 15));
    new DataView(key.buffer).setUint32(15, config);
    // 只测分层与记录校验，不把样例里的 H.264 送入实际解码器。
    const window = records[1].slice();
    for (const [packet, start] of [[key, 19], [window, 0]] as const) {
      new DataView(packet.buffer).setUint32(packet.length - 4, crc32(packet.subarray(start, -4), config));
    }
    assert.equal(decoder.apply(true, 320, 256, key), null);
    if (codec) assert.equal(decoder.apply(false, 320, 256, window)?.codec, codec);
    else assert.throws(() => decoder.apply(false, 320, 256, window));
  }
  assert.throws(() => decoder.apply(true, 320, 256, new Uint8Array(19)));
});

test("RIV Wasm：校验尺寸、依赖、校验和，不接受跨实例的增量", () => {
  installRiv(new WebAssembly.Module(readFileSync(wasm)));
  const decoder = new RivDecoder();
  const [key, window, edit] = records;
  assert.throws(() => decoder.apply(true, 322, 256, key));
  assert.equal(decoder.apply(true, 320, 256, key), null);
  assert.throws(() => new RivDecoder().apply(false, 320, 256, window));
  assert.throws(() => decoder.apply(false, 320, 256, edit));
  const bad = window.slice();
  bad[bad.length - 1] ^= 1;
  assert.throws(() => decoder.apply(false, 320, 256, bad));
  const video = decoder.apply(false, 320, 256, window)!;
  assert.deepEqual([video.width, video.height, video.key], [128, 128, true]);
  assert.deepEqual([...video.data.slice(0, 5)], [0, 0, 0, 1, 0x67]);
});

test("RIV Wasm：无 WebCodecs 也能显示纯无损首帧", (t) => {
  installRiv(new WebAssembly.Module(readFileSync(wasm)));
  const saved = {
    OffscreenCanvas: globalThis.OffscreenCanvas, ImageData: globalThis.ImageData,
    VideoDecoder: globalThis.VideoDecoder, EncodedVideoChunk: globalThis.EncodedVideoChunk,
  };
  t.after(() => Object.assign(globalThis, saved));
  let patches = 0, drawn = 0;
  Object.assign(globalThis, {
    VideoDecoder: undefined, EncodedVideoChunk: undefined,
    ImageData: class {
      constructor(data: Uint8ClampedArray, w: number, h: number) {
        assert.deepEqual([w, h, data.length], [320, 256, 320 * 256 * 4]);
        assert.deepEqual([...data.subarray(0, 4)], [0, 0, 0, 255]);
      }
    },
    OffscreenCanvas: class {
      width = 320;
      height = 256;
      getContext() { return { canvas: this, putImageData() { patches++; } }; }
    },
  });
  const key = records[0].slice();
  key[14] = 0;
  const config = crc32(key.subarray(0, 15));
  const view = new DataView(key.buffer);
  view.setUint32(15, config);
  view.setUint32(key.length - 4, crc32(key.subarray(19, -4), config));
  const player = new VideoPlayer({
    canvas: { width: 320, height: 256 } as any,
    ctx: { drawImage() { drawn++; } } as any,
    sync: { onVideo: (_t: number, now: number) => now } as any,
    requestKeyframe() { assert.fail("unexpected refresh"); },
    unsupported() { assert.fail("unexpected fallback"); },
    recovered() {}, resized() {},
  });
  t.after(() => player.dispose());
  player.push({ seq: 1, stream: 0, key: true, codec: "riv", width: 320, height: 256, captureUs: 0 }, key);
  assert.deepEqual([patches, drawn], [1, 1]);
});

test("RIV：等窗口解码再提交，保留未变的视频，揭开原底图，缺帧后请求刷新", async (t) => {
  installRiv(new WebAssembly.Module(readFileSync(wasm)));
  const saved = {
    OffscreenCanvas: globalThis.OffscreenCanvas, ImageData: globalThis.ImageData,
    VideoDecoder: globalThis.VideoDecoder, EncodedVideoChunk: globalThis.EncodedVideoChunk,
  };
  let output: (frame: object) => void;
  const paints: number[][] = [];
  let drawn = 0, closed = 0, keys = 0, unsupported = 0;
  Object.assign(globalThis, {
    ImageData: class {
      data: Uint8ClampedArray;
      width: number;
      height: number;
      constructor(data: Uint8ClampedArray, w: number, h: number) {
        this.data = data;
        this.width = w;
        this.height = h;
      }
    },
    OffscreenCanvas: class {
      width = 320;
      height = 256;
      getContext() {
        return {
          canvas: this,
          putImageData(image: ImageData, x: number, y: number) {
            paints.push([...image.data.slice(0, 4), x, y, image.width, image.height]);
          },
          drawImage(_: unknown, x: number, y: number) { paints.push([x, y]); },
        };
      }
    },
    VideoDecoder: class {
      state = "configured";
      decodeQueueSize = 0;
      constructor(init: any) { output = init.output; }
      configure(cfg: VideoDecoderConfig) { assert.equal(cfg.codedWidth, 128); }
      decode() {}
      close() { this.state = "closed"; }
    },
    EncodedVideoChunk: class {},
  });
  t.after(() => { Object.assign(globalThis, saved); });
  const player = new VideoPlayer({
    canvas: { width: 320, height: 256 } as any,
    ctx: { drawImage() { drawn++; } } as any,
    sync: { onVideo: (_t: number, now: number) => now } as any,
    requestKeyframe() { keys++; }, unsupported() { unsupported++; },
    recovered() {}, resized() {},
  });
  t.after(() => player.dispose());
  const push = (i: number) => player.push({
    seq: i + 1, stream: 0, key: !i, codec: "riv", width: 320, height: 256, captureUs: 0,
  }, records[i]);
  push(0);
  push(1);
  push(2);
  player.flush();
  assert.equal(drawn, 1);
  assert.deepEqual(paints, [[0, 0, 0, 255, 0, 0, 320, 256]]);
  output!({ timestamp: 2000, displayWidth: 128, displayHeight: 128, close() { closed++; } });
  await Promise.resolve();
  assert.equal(drawn, 3);
  assert.deepEqual(paints[1], [192, 128]);
  assert.deepEqual(paints[2].slice(0, 4), [30, 20, 10, 255]);
  assert.deepEqual(paints[3], [192, 128]);
  push(3);
  assert.equal(closed, 1);
  assert.deepEqual(paints.at(-1), [0, 0, 0, 255, 192, 128, 128, 128]);
  push(0);
  push(2);
  assert.deepEqual([drawn, keys, unsupported], [5, 1, 0]);
  push(0);
  assert.equal(drawn, 6);
  // 窗口还没解出来就收到刷新。旧帧必须释放，不能覆盖重置后的桌面。
  push(1);
  push(0);
  output!({ timestamp: 2000, displayWidth: 128, displayHeight: 128, close() { closed++; } });
  assert.deepEqual([drawn, closed, keys], [7, 2, 1]);
  // WebCodecs 接收了输入但一直不出图，不能让已到期的帧积压几秒。
  push(1);
  for (let n = 0; n < 9; n++) push(2);
  assert.deepEqual([drawn, keys, unsupported], [7, 2, 0]);
});
