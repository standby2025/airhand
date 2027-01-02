import { useLayoutEffect } from "react";
import { pageFullscreen } from "../lib/keyboard-lock";
import type { RemoteSession } from "../lib/session";

/** 主窗口和每个独立窗口只在全屏且可操作时接管键盘。 */
export function SystemShortcuts({ s, screen }: { s: RemoteSession; screen: HTMLElement }) {
  const enabled = s.canCaptureKeyboard;
  useLayoutEffect(() => {
    if (enabled) return pageFullscreen(screen.ownerDocument).bind(screen);
  }, [screen, enabled]);
  return null;
}
