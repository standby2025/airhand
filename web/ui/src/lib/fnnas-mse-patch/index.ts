// 飞牛 fnOS 独立 HTTP（非安全上下文）MSE/fMP4 降级解码补丁包入口。
//
// 策略模式：
// - 安全上下文（HTTPS / localhost / 127.0.0.1）：直接走上游原生 WebCodecs（VideoDecoder）路径，不介入；
// - 非安全上下文（局域网 HTTP，无 VideoDecoder）：切换至本补丁包的 MSE fMP4 降级解码实现。
//
// 每次跟进上游新 tag 时先检查上游是否已原生支持非 HTTPS 解码；若已支持即可整体移除本目录。
import type { Codec } from "../api";
import { MseOpusPlayer, MseVideoDecoder, mseOpusSupported, mseVideoSupported, patchSpsZeroReorder } from "./mse-video.ts";

export { MseOpusPlayer, MseVideoDecoder, mseOpusSupported, mseVideoSupported, patchSpsZeroReorder };
export type { MseDecodeInput } from "./mse-video.ts";

/** 当前页面是否处于非安全上下文且缺少 WebCodecs VideoDecoder，需要切入 MSE 补丁。 */
export function shouldUseMseFallback(): boolean {
  if (typeof window === "undefined") return false;
  return !window.isSecureContext && typeof VideoDecoder === "undefined";
}

/** 当前环境是否具备可用的 HTTP 降级解码能力（MSE H.264 或 Wasm RIV）。 */
export function canUseHttpFallback(): boolean {
  return shouldUseMseFallback() && (mseVideoSupported() || typeof WebAssembly !== "undefined");
}

/** 返回补丁包在非安全上下文中可宣告支持的视频解码格式。 */
export function mseFallbackDecoders(): Codec[] {
  const out: Codec[] = [];
  if (mseVideoSupported()) out.push("h264");
  return out;
}
