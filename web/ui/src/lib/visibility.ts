/** 主页和弹出窗口各自观察页面可见性；失焦不表示隐藏。 */
export function watchVisibility(
  doc: Document,
  changed: (hidden: boolean) => void,
): () => void {
  const abort = new AbortController();
  const { signal } = abort;
  let last: boolean | undefined;
  const sync = () => {
    const hidden = doc.hidden;
    if (hidden === last || signal.aborted) return;
    last = hidden;
    changed(hidden);
  };
  doc.addEventListener("visibilitychange", sync, { signal });
  sync();
  return () => abort.abort();
}
