// 剪贴板写入兼容辅助：HTTPS / localhost 下优先走 navigator.clipboard，
// HTTP（非安全上下文）下回退到离屏 textarea + document.execCommand("copy")，并保持原有焦点不变。

export async function copyText(text: string): Promise<boolean> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // 权限被拒或无焦点时继续尝试回退方案
    }
  }
  if (typeof document === "undefined" || !document.body) return false;
  const prev = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.readOnly = true;
  ta.setAttribute("aria-hidden", "true");
  ta.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0;pointer-events:none";
  document.body.appendChild(ta);
  let ok = false;
  try {
    ta.focus({ preventScroll: true });
    ta.select();
    ta.setSelectionRange(0, text.length);
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  } finally {
    ta.remove();
    try {
      prev?.focus({ preventScroll: true });
    } catch {
      /* ignore */
    }
  }
  return ok;
}
