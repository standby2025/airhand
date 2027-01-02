import { useEffect, useRef } from "react";
import { ClientDownloadBar } from "./ClientDownloads";
import { ConnectCard } from "./ConnectCard";
import { DeviceList } from "./DeviceList";

export function HomeView() {
  const root = useRef<HTMLDivElement>(null);

  // 跟手的高光只在主页、精确指针移动时更新。不要把帧循环或监听器留给远程画面。
  useEffect(() => {
    const home = root.current!;
    const mark = home.querySelector<HTMLElement>(".crystal-mark")!;
    const motion = matchMedia("(prefers-reduced-motion: no-preference) and (hover: hover)");
    let frame = 0;
    const move = (e: PointerEvent) => {
      if (!motion.matches) return;
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        const target = (e.target as Element).closest<HTMLElement>(".glass-panel, .choices, .connect-button, .code-entry");
        const box = target?.getBoundingClientRect();
        if (target && box) {
          target.style.setProperty("--shine-x", `${e.clientX - box.x}px`);
          target.style.setProperty("--shine-y", `${e.clientY - box.y}px`);
        }
        mark.style.setProperty("--tilt-x", `${(e.clientX / innerWidth - 0.5) * 26}deg`);
        mark.style.setProperty("--tilt-y", `${(0.5 - e.clientY / innerHeight) * 24}deg`);
      });
    };
    const reset = () => {
      cancelAnimationFrame(frame);
      mark.style.removeProperty("--tilt-x");
      mark.style.removeProperty("--tilt-y");
    };
    motion.addEventListener("change", reset);
    home.addEventListener("pointermove", move);
    home.addEventListener("pointerleave", reset);
    return () => {
      cancelAnimationFrame(frame);
      motion.removeEventListener("change", reset);
      home.removeEventListener("pointermove", move);
      home.removeEventListener("pointerleave", reset);
    };
  }, []);
  return (
    <div className="home" ref={root}>
      <div className="home-inner">
        <div className="connect-scroll"><ConnectCard /></div>
        <aside className="device-pane glass-panel">
          <div className="device-scroll">
            <DeviceList />
          </div>
        </aside>
      </div>
      <ClientDownloadBar />
    </div>
  );
}
