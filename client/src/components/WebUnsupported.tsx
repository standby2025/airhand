// 网页版用不了时的说明页。
//
// 浏览器只在安全的页面（HTTPS 或 localhost）上提供 WebCodecs、AudioWorklet、剪贴板这些功能；
// HTTP 页面通过 fMP4 MSE + libopus WASM 降级解码，画面仍在 Worker 里绘制（OffscreenCanvas）。
// airhand-web 在同一个端口上同时支持 HTTP 和 HTTPS（通过反向代理 / 飞牛统一网关打开时也支持跳转到其独立 HTTPS 端口）。
import { useEffect, useState } from "react";
import { api } from "../lib/api";
import { useT } from "../lib/i18n";
import { mseVideoSupported } from "../lib/mse-video";
import { IconWarn } from "./Icons";
import { LangSwitch } from "./SettingsView";
import smoke from "./smoke.webp";

export type Unsupported = "insecure" | "noWebCodecs";

export function webUnsupported(): Unsupported | null {
  if (api.kind !== "web") return null;
  if (typeof OffscreenCanvas === "undefined") return "noWebCodecs";
  if (typeof VideoDecoder !== "undefined") return null;
  if (mseVideoSupported() && typeof createImageBitmap === "function") return null;
  return window.isSecureContext ? "noWebCodecs" : "insecure";
}

export function WebUnsupported({ reason }: { reason: Unsupported }) {
  const t = useT();
  const [httpsPort, setHttpsPort] = useState<number | null>(null);

  useEffect(() => {
    if (reason !== "insecure" || !api.webHttpsPort) return;
    let live = true;
    void api.webHttpsPort().then((p) => {
      if (live && p) setHttpsPort(p);
    });
    return () => {
      live = false;
    };
  }, [reason]);

  const https = new URL(location.href);
  https.protocol = "https:";
  if (httpsPort && String(httpsPort) !== location.port) {
    https.port = String(httpsPort);
    https.pathname = "/";
    https.search = "";
  }

  return (
    <div className="app">
      <div className="wallpaper" aria-hidden><img className="scene" src={smoke} alt="" /></div>
      <main className="main">
        <div className="home">
          <div className="home-inner">
            <section className="card notice-card">
              <div className="notice-icon">
                <IconWarn size={22} />
              </div>
              {reason === "insecure" ? (
                <>
                  <h1 className="card-title">{t("web.insecure.title")}</h1>
                  <p className="card-text">{t("web.insecure.body")}</p>
                  <a className="primary-btn large link-btn" href={https.href} target="_top">
                    {https.href}
                  </a>
                  <p className="field-hint">{t("web.insecure.cert")}</p>
                </>
              ) : (
                <>
                  <h1 className="card-title">{t("web.unsupported.title")}</h1>
                  <p className="card-text">{t("web.unsupported.body")}</p>
                </>
              )}
              <LangSwitch />
            </section>
          </div>
        </div>
      </main>
    </div>
  );
}
