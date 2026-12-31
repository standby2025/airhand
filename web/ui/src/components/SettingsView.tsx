// 设置：齿轮按钮打开，占满窗口（不是弹出层），左边是各部分，右边是内容。Esc 或"返回"回到原来的页面。
import { useEffect, useId, useState, type ReactNode } from "react";
import { LAN_SERVER } from "../lib/devices";
import { setLang, useLang, useT, type Lang, type MsgKey } from "../lib/i18n";
import { problemText } from "../lib/messages";
import { serverStatus, store, useStore, type SettingsSection } from "../lib/store";
import { THEMES, saveThemePref, setThemePref, useResolvedTheme, useThemePref, type ThemePref } from "../lib/theme";
import {
  IconArrowLeft, IconCheck, IconContrast, IconCopy, IconDownload, IconHelp, IconInfo, IconMoon, IconServer, IconSettings, IconSun,
} from "./Icons";
import { ClientsPage } from "./ClientDownloads";
import { FaqPage } from "./FaqPage";
import { FnnasRelayGroup } from "./FnnasRelayGroup";
import { Logo } from "./Logo";
import { ToolbarPositionPicker } from "./SessionToolbar";
import { RoutePreference } from "./Route";
import { useGlassNav } from "./LiquidGlass";

const SECTIONS: { id: SettingsSection; label: MsgKey; icon: typeof IconSettings }[] = [
  { id: "general", label: "settings.general", icon: IconSettings },
  { id: "server", label: "settings.server", icon: IconServer },
  { id: "clients", label: "settings.clients", icon: IconDownload },
  { id: "faq", label: "settings.faq", icon: IconHelp },
  { id: "about", label: "settings.about", icon: IconInfo },
];

export function SettingsView() {
  const t = useT();
  const section = useStore((s) => s.settingsSection);
  const nav = useGlassNav(section);

  useEffect(() => {
    const active = nav.current?.querySelector<HTMLElement>(".active");
    if (document.activeElement === document.body) active?.focus({ preventScroll: true });
    active?.scrollIntoView({ inline: "nearest", block: "nearest" });
  }, [section, nav]);

  // Esc 回到原来的页面（正在输入、弹出层或对话框开着时不算）
  useEffect(() => {
    const esc = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const el = document.activeElement;
      if (e.isComposing || e.keyCode === 229 || el instanceof HTMLTextAreaElement) return;
      if (el instanceof HTMLInputElement && !["checkbox", "radio"].includes(el.type)) return;
      if (document.querySelector("dialog[open], .popover")) return;
      store.closeSettings();
    };
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, []);

  return (
    <div className="settings">
      <nav className="settings-nav glass-panel" ref={nav} aria-label={t("settings.title")}>
        <button className="settings-back" aria-label={t("settings.back")} onClick={store.closeSettings}>
          <IconArrowLeft size={16} />
          <span>{t("settings.back")}</span>
        </button>
        <div className="settings-nav-title">{t("settings.title")}</div>
        {SECTIONS.map((s) => (
          <button
            key={s.id}
            className={`nav-item ${section === s.id ? "active" : ""}`}
            aria-current={section === s.id ? "page" : undefined}
            onClick={() => store.setSettingsSection(s.id)}
          >
            <s.icon size={19} />
            <span>{t(s.label)}</span>
          </button>
        ))}
      </nav>
      <div className="settings-body" key={section}>
        <div className="settings-page">
          {section === "general" && <GeneralPage />}
          {section === "server" && <ServerPage />}
          {section === "clients" && <ClientsPage />}
          {section === "faq" && <FaqPage />}
          {section === "about" && <AboutPage />}
        </div>
      </div>
    </div>
  );
}

// ───────────────────────── 通用的小部件 ─────────────────────────

function Group({ title, children, foot }: { title?: string; children: ReactNode; foot?: ReactNode }) {
  return (
    <section className="group">
      {title && <h2 className="group-title">{title}</h2>}
      <div className="rows">{children}</div>
      {foot && <div className="group-foot">{foot}</div>}
    </section>
  );
}

function Row({ title, desc, children, stack }: { title: ReactNode; desc?: ReactNode; children?: ReactNode; stack?: boolean }) {
  return (
    <div className={`row ${stack ? "stack" : ""}`}>
      <div className="row-text">
        <div className="row-title">{title}</div>
        {desc && <div className="row-desc">{desc}</div>}
      </div>
      {children && <div className="row-control">{children}</div>}
    </div>
  );
}

export function ToggleRow({
  title,
  desc,
  checked,
  disabled,
  onChange,
  children,
}: {
  title: string;
  desc?: ReactNode;
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
  children?: ReactNode;
}) {
  const id = useId();
  return (
    <div className={`row ${disabled ? "disabled" : ""}`}>
      <div className="row-text">
        <label className="row-title" htmlFor={id}>
          {title}
        </label>
        {desc && <div className="row-desc" id={`${id}-hint`}>{desc}</div>}
        {children}
      </div>
      <div className="row-control">
        <input
          id={id}
          type="checkbox"
          {...{ switch: "" }}
          role="switch"
          aria-describedby={desc ? `${id}-hint` : undefined}
          className="switch"
          checked={checked}
          disabled={disabled}
          onChange={(e) => onChange(e.target.checked)}
        />
      </div>
    </div>
  );
}

/** 复制一段文字，复制好了显示一会儿"已复制" */
function CopyButton({ text }: { text: string }) {
  const t = useT();
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const timer = window.setTimeout(() => setDone(false), 1500);
    return () => clearTimeout(timer);
  }, [done]);
  return (
    <button
      className={`ghost-btn small ${done ? "done" : ""}`}
      onClick={() =>
        void navigator.clipboard?.writeText(text).then(
          () => setDone(true),
          () => {},
        )
      }
    >
      {done ? <IconCheck size={14} /> : <IconCopy size={14} />}
      <span>{t(done ? "common.copied" : "common.copy")}</span>
    </button>
  );
}

// ───────────────────────── 通用 ─────────────────────────

function GeneralPage() {
  const t = useT();
  const app = useStore((s) => s.app);
  const playRemoteSound = useStore((s) => s.playRemoteSound);
  const soundSaveFailed = useStore((s) => s.soundSaveFailed);
  const toolbarSaveFailed = useStore((s) => s.toolbarSaveFailed);
  return (
    <>
      <h1 className="page-title">{t("settings.general")}</h1>
      <Group title={t("settings.appearance")}>
        <div className="row stack">
          <ThemePicker />
        </div>
      </Group>
      <Group title={t("settings.preferences")}>
        <Row title={t("toolbar.position")} desc={toolbarSaveFailed ? <span role="alert">{t("toolbar.saveFailed")}</span> : t("toolbar.hint")}>
          <ToolbarPositionPicker />
        </Row>
        <ToggleRow
          title={t("settings.playRemoteSound")}
          desc={soundSaveFailed ? <span role="alert">{t("settings.soundSaveFailed")}</span> : t("settings.playRemoteSoundHint")}
          checked={playRemoteSound}
          onChange={store.setPlayRemoteSound}
        />
        <Row title="Language / 语言">
          <LangSwitch />
        </Row>
        <Row title={t("settings.name")} desc={t("settings.nameHintWeb")}>
          <span className="row-value" title={app?.hostname}>
            {app?.hostname || t("common.thisComputer")}
          </span>
        </Row>
      </Group>
    </>
  );
}

const THEME_ICONS: Record<ThemePref, typeof IconSun> = { system: IconContrast, light: IconSun, dark: IconMoon };

/** 外观：三个选项，每个带一小块预览。跟随系统时写出系统现在是什么 */
function ThemePicker() {
  const t = useT();
  const pref = useThemePref();
  const resolved = useResolvedTheme();
  const [failed, setFailed] = useState<ThemePref | null>(null);
  const choose = (p: ThemePref, origin: HTMLElement) => {
    // 保存不依赖下一帧的过渡动画：用户切换后可能马上关窗。
    setFailed(saveThemePref(p) ? null : p);
    const apply = () => setThemePref(p);
    if (!document.startViewTransition || matchMedia("(prefers-reduced-motion: reduce)").matches) return apply();
    const box = origin.getBoundingClientRect();
    document.documentElement.style.setProperty("--theme-origin", `${box.x + box.width / 2}px ${box.y + box.height / 2}px`);
    // 快速连续切换会跳过上一次动画，此时 ready 会被拒绝。
    void document.startViewTransition(apply).ready.catch(() => {});
  };
  return (
    <div className="theme-picker">
      <div className="theme-options" role="radiogroup" aria-label={t("settings.appearance")}>
        {THEMES.map((p) => {
          const Icon = THEME_ICONS[p];
          return (
            <label key={p} className={`theme-option ${pref === p ? "active" : ""}`}>
              <input type="radio" className="visually-hidden" name="theme" value={p} checked={pref === p}
                onChange={(e) => choose(p, e.currentTarget.parentElement!)} />
              <span className={`theme-preview ${p}`} aria-hidden>
                <span className="tp-bar" />
                <span className="tp-card" />
                <span className="tp-card" />
              </span>
              <span className="theme-label">
                <Icon size={15} />
                {t(`theme.${p}`)}
              </span>
            </label>
          );
        })}
      </div>
      {pref === "system" && <div className="row-desc">{t(`theme.systemNow.${resolved}`)}</div>}
      {failed === pref && <div className="field-error" role="alert">{t("theme.saveFailed")}</div>}
    </div>
  );
}

/** 每个选项都用它自己的语言书写，看不懂当前语言的人也能找到 */
const LANGS: { id: Lang; label: string }[] = [
  { id: "zh", label: "简体中文" },
  { id: "en", label: "English" },
];

export function LangSwitch() {
  const lang = useLang();
  return (
    <div className="segmented" role="group" aria-label="Language / 语言">
      {LANGS.map((l) => (
        <button key={l.id} className={lang === l.id ? "active" : ""} aria-pressed={lang === l.id} onClick={() => setLang(l.id)}>
          {l.label}
        </button>
      ))}
    </div>
  );
}

// ───────────────────────── 服务器 ─────────────────────────

function ServerPage() {
  const t = useT();
  const relay = useStore((s) => s.relay);
  const app = useStore((s) => s.app);
  const status = serverStatus(relay);
  const tone = status === "connected" ? "good" : status === "connecting" ? "warn" : "bad";
  const lanOnly = relay.server === LAN_SERVER;
  const lan = (lanOnly || relay.lanTargets.length > 0) && (
    <Group foot={t("lan.config")}>
      <Row title={t("lan.title")} desc={lanOnly && relay.problem ? problemText(relay.problem) : t("lan.hint")}>
        {lanOnly && <span className={`status-pill ${tone}`}><span className="dot" />{t(`server.short.${status}`)}</span>}
      </Row>
    </Group>
  );
  return (
    <>
      <h1 className="page-title">{t("settings.server")}</h1>
      <FnnasRelayGroup />
      {lan}
      {!lanOnly && <Group
        title={t("server.title")}
        foot={
          <>
            {t("server.hint")}
            <span className="block">{t("server.webHint")}</span>
          </>
        }
      >
        {app && (
          <Row title={t("server.address")} desc={<>
            <span className="mono">{relay.server}</span>
            {!app.pinned && <span className="badge warn" title={t("server.unpinnedHint")}>{t("server.unpinned")}</span>}
            {relay.problem && <span className="block field-error">{problemText(relay.problem)}
              {relay.problem.kind !== "relayChanged" && ` · ${t(relay.status.state === "connecting" ? "server.retrying" : "server.retryLater")}`}
            </span>}
          </>}>
            <span className={`status-pill ${tone} ${relay.status.state === "connecting" ? "trying" : ""}`}>
              <span className="dot" />{t(`server.short.${status}`)}
            </span>
          </Row>
        )}
      </Group>}
      {!lanOnly && <Group foot={t("route.apply")}>
        <RoutePreference />
      </Group>}
    </>
  );
}

// ───────────────────────── 关于 ─────────────────────────

const PROJECT_URL = "https://github.com/sqlpxc/airhand";

function AboutPage() {
  const t = useT();
  const app = useStore((s) => s.app);
  return (
    <>
      <h1 className="page-title">{t("settings.about")}</h1>
      <div className="about-head">
        <Logo size={52} />
        <div>
          <div className="about-name">Airhand</div>
          <div className="row-desc">{t("about.tagline")}</div>
          <div className="row-desc">{t("about.web", { version: app?.version ?? "—" })}</div>
        </div>
      </div>

      <Group>
        <Row
          title="GitHub"
          desc={
            <a className="text-btn" href={PROJECT_URL} target="_blank" rel="noopener noreferrer">
              {PROJECT_URL}
            </a>
          }
        >
          <CopyButton text={PROJECT_URL} />
        </Row>
      </Group>
    </>
  );
}
