import assert from "node:assert/strict";
import { test } from "node:test";
import { CameraCapture } from "../src/lib/camera.ts";
import { WebcamEncoder } from "../src/lib/camera-encoder.ts";

test("关闭期间才得到摄像头权限：立即释放轨道，不把端口接到新会话", async () => {
  const media = Object.getOwnPropertyDescriptor(navigator, "mediaDevices");
  const old = { canvas: globalThis.OffscreenCanvas, frame: globalThis.VideoFrame };
  let resolve!: (stream: unknown) => void;
  Object.defineProperty(navigator, "mediaDevices", { configurable: true, value: {
    getUserMedia: () => new Promise(r => { resolve = r; }),
  } });
  Object.assign(globalThis, { OffscreenCanvas: class { convertToBlob() {} }, VideoFrame: class {} });
  try {
    const capture = new CameraCapture(() => assert.fail("stale camera"), () => assert.fail("stale error"));
    let stopped = 0;
    const opening = capture.start(1);
    capture.stop();
    resolve({ getTracks: () => [{ stop: () => stopped++ }] });
    await opening;
    assert.equal(stopped, 1);
  } finally {
    if (media) Object.defineProperty(navigator, "mediaDevices", media);
    else Reflect.deleteProperty(navigator, "mediaDevices");
    Object.assign(globalThis, { OffscreenCanvas: old.canvas, VideoFrame: old.frame });
  }
});

test("摄像头帧带会话和代号；拥塞时不编码，关闭后不再发晚到的 JPEG", async () => {
  const old = globalThis.OffscreenCanvas;
  let resolve!: (value: Blob) => void;
  let encodes = 0;
  Object.assign(globalThis, { OffscreenCanvas: class {
    width = 1280;
    height = 720;
    getContext() { return { canvas: this, drawImage() {} }; }
    convertToBlob() { encodes++; return new Promise<Blob>(r => { resolve = r; }); }
  } });
  try {
    const sent: Blob[] = [];
    const ws: any = { readyState: 1, bufferedAmount: 0, send: (b: Blob) => sent.push(b) };
    const port: any = { postMessage() {}, close() {} };
    let closed = 0;
    const push = () => port.onmessage({ data: { displayWidth: 1280, displayHeight: 720, close() { closed++; } } });
    const encoder = new WebcamEncoder(port, 0x102, 7, ws);
    const jpeg = new Blob([new Uint8Array([255, 216, 255, 217])], { type: "image/jpeg" });
    const first = push();
    resolve(jpeg);
    await first;
    assert.deepEqual([...new Uint8Array(await sent[0].arrayBuffer())], [4, 2, 1, 0, 0, 7, 0, 0, 0, 255, 216, 255, 217]);
    ws.bufferedAmount = 1024 * 1024;
    await push();
    assert.equal(encodes, 1);
    ws.bufferedAmount = 0;
    const late = push();
    encoder.close();
    resolve(jpeg);
    await late;
    assert.equal(sent.length, 1);
    assert.equal(closed, 3);
  } finally { globalThis.OffscreenCanvas = old; }
});
