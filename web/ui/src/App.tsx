import { lazy, Suspense, useEffect, useRef } from "react";
import { ConfirmDialog } from "./components/ConfirmDialog";
import { DeviceConnectionDialog } from "./components/DeviceConnectionDialog";
import { GridView } from "./components/GridView";
import { HomeView } from "./components/HomeView";
import { GlassOptics } from "./components/LiquidGlass";
import { Popouts } from "./components/PopoutView";
import { SessionView } from "./components/SessionView";
import { SettingsView } from "./components/SettingsView";
import { TitleBar } from "./components/TitleBar";
import { WebUnsupported, webUnsupported } from "./components/WebUnsupported";
import { applyFullscreen } from "./lib/actions";
import { api } from "./lib/browser";
import { supportedWebDecoders } from "./lib/codec";
import { useLang } from "./lib/i18n";
import { isDesktop, observeServer, store, useStore } from "./lib/store";
import { watchVisibility } from "./lib/visibility";

/** 远程终端的标签页（和 xterm.js 一起用到时才加载） */
const TerminalView = lazy(() => import("./components/TerminalView").then((m) => ({ default: m.TerminalView })));

export function App() {
  // 语言切换时整个界面重新渲染
  useLang();
  // 网页版：不是安全页面（HTTPS / localhost）或浏览器太旧，没有视频解码可用
  const unsupported = webUnsupported();
  return unsupported ? <WebUnsupported reason={unsupported} /> : <Main />;
}

function Main() {
  const view = useStore((s) => s.view);
  const sessions = useStore((s) => s.sessions);
  const immersive = useStore((s) => s.immersive);

  useEffect(() => {
    const unVisibility = watchVisibility(document, store.setConsoleHidden);
    let live = true;
    void api.appInfo().then((info) => {
      if (!live) return;
      store.setApp(info);
    });
    void api.loadDevices().then((saved) => {
      if (!live) return;
      if (saved) {
        store.setDevices(saved);
        store.setDevicesSaved(true);
      } else {
        store.setDevicesSaved(false);
      }
    });
    const unServer = observeServer();
    void supportedWebDecoders().then(store.setDecoders);
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
      const { view } = store.get();
      if (view === "home" || view === "settings" || view === "grid") return;
      // 屏蔽浏览器自带的刷新/查找/打印等快捷键，避免误触
      if (e.key === "F5" || ((e.ctrlKey || e.metaKey) && ["r", "p", "f", "g", "j", "u"].includes(e.key.toLowerCase()))) {
        e.preventDefault();
      }
    };
    window.addEventListener("keydown", onKey);
    const noMenu = (e: MouseEvent) => {
      if (["home", "settings"].includes(store.get().view)) return;
      if (!(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement)) e.preventDefault();
    };
    window.addEventListener("contextmenu", noMenu);
    // 网页版：关闭或刷新标签页会断开所有会话，先让浏览器确认一下
    const confirmLeave = (e: BeforeUnloadEvent) => {
      if (store.get().sessions.length > 0) e.preventDefault();
    };
    window.addEventListener("beforeunload", confirmLeave);
    // 全屏被系统退出（长按 Esc、系统快捷键……）时同步状态
    const exitImmersive = () => {
      if (store.get().immersive) store.setImmersive(false);
    };
    const onFullscreenChange = () => {
      if (!document.fullscreenElement) exitImmersive();
    };
    document.addEventListener("fullscreenchange", onFullscreenChange);
    return () => {
      unVisibility();
      live = false;
      unServer();
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("contextmenu", noMenu);
      window.removeEventListener("beforeunload", confirmLeave);
      document.removeEventListener("fullscreenchange", onFullscreenChange);
    };
  }, []);

  // 退出沉浸模式（包括关掉了全屏中的会话、切到了别的页面）时，窗口也退出全屏
  const wasImmersive = useRef(immersive);
  useEffect(() => {
    if (wasImmersive.current && !immersive) void applyFullscreen(false);
    wasImmersive.current = immersive;
  }, [immersive]);

  const active = sessions.find((s) => s.id === view);
  const browsing = !active && !immersive;

  return (
    <div className={`app ${browsing ? "console" : immersive ? "immersive" : ""}`}>
      {browsing && <GlassOptics />}
      {!immersive && <TitleBar />}
      <main className="main">
        {view === "settings" ? (
          <SettingsView />
        ) : view === "grid" && sessions.some(isDesktop) ? (
          <GridView />
        ) : active?.kind === "terminal" ? (
          <Suspense fallback={null}>
            <TerminalView key={active.id} s={active} />
          </Suspense>
        ) : active ? (
          <SessionView key={active.id} s={active} />
        ) : (
          <HomeView />
        )}
      </main>
      <DeviceConnectionDialog />
      <ConfirmDialog />
      {/* 放在单独窗口里的显示器：界面渲染到那些窗口里（portal） */}
      <Popouts />
    </div>
  );
}
