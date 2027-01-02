export type RivBackend = WebAssembly.Module;

async function backend(): Promise<RivBackend | null> {
  if (typeof document === "undefined" || typeof WebAssembly === "undefined") return null;
  try {
    const url = new URL("../../../../target/airhand-cache/web/riv_web.wasm", import.meta.url);
    const res = await fetch(url, { signal: AbortSignal.timeout(5000) });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return await WebAssembly.compile(await res.arrayBuffer());
  } catch (error) {
    console.warn("RIV decoder unavailable", error);
    return null;
  }
}

export const rivBackend = backend();
