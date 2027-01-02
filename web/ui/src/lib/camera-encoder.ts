// 控制台 Worker 的摄像头上行：每帧独立压缩成 JPEG，不依赖摄像头的物理接口。
import { imageSize, type VideoImage } from "./fit.ts";

/** 等比缩放，不裁剪。 */
function fit(ctx: OffscreenCanvasRenderingContext2D, frame: VideoImage) {
  const { width, height } = ctx.canvas;
  const [fw, fh] = imageSize(frame);
  const k = Math.min(width / fw, height / fh);
  const w = Math.round(fw * k), h = Math.round(fh * k);
  if (w !== width || h !== height) {
    ctx.fillStyle = "black";
    ctx.fillRect(0, 0, width, height);
  }
  ctx.drawImage(frame, (width - w) >> 1, (height - h) >> 1, w, h);
}

/** 摄像头有单独的端口。关掉/换会话之后，异步编码才完成的帧也不能发出去。 */
export class WebcamEncoder {
  private port: MessagePort;
  private closed = false;
  private ctx: OffscreenCanvasRenderingContext2D | null = null;
  private nextAt = 0;

  constructor(port: MessagePort, sid: number, generation: number, socket: WebSocket) {
    this.port = port;
    port.onmessage = async (e: MessageEvent<VideoFrame>) => {
      const frame = e.data;
      let result = "next";
      try {
        const now = performance.now();
        // 优先留给按键和画面确认。不要因为共享摄像头触发控制台的发送队列溢出。
        if (this.closed || socket.readyState !== WebSocket.OPEN || socket.bufferedAmount > 128 * 1024 || now < this.nextAt) return;
        this.ctx ??= new OffscreenCanvas(1280, 720).getContext("2d", { alpha: false })!;
        fit(this.ctx, frame);
        const jpeg = await this.ctx.canvas.convertToBlob({ type: "image/jpeg", quality: 0.73 });
        if (jpeg.type !== "image/jpeg" || jpeg.size > 512 * 1024) throw new Error("bad webcam frame");
        if (this.closed || socket.readyState !== WebSocket.OPEN || socket.bufferedAmount > 128 * 1024) return;
        // 避免转成 base64/JSON，Blob 的两个部分作为一条二进制消息发送。
        const head = new DataView(new ArrayBuffer(9));
        head.setUint8(0, 4);
        head.setUint32(1, sid, true);
        head.setUint32(5, generation, true);
        socket.send(new Blob([head, jpeg]));
        // 高噪声或复杂画面优先降帧，平均上行限制在约 10 Mbit/s。
        this.nextAt = Math.max(now - 33, this.nextAt) + jpeg.size / 1250;
      } catch {
        result = "failed";
      } finally {
        frame.close();
        if (!this.closed) port.postMessage(result);
      }
    };
  }

  close() {
    this.closed = true;
    this.port.close();
    this.ctx = null;
  }
}
