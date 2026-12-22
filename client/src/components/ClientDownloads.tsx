import {
  CLIENT_DOWNLOADS,
  CLIENT_RELEASE_VERSION,
  detectClientPlatform,
  quickClientDownloads,
  type ClientDownload,
} from "../lib/downloads";
import { useT } from "../lib/i18n";
import { store } from "../lib/store";
import { IconDownload, IconMonitor } from "./Icons";

/** 首页底部「客户端下载」条（仅网页版显示）。 */
export function ClientDownloadBar() {
  const t = useT();
  const detected = detectClientPlatform();
  const quick = quickClientDownloads(detected);

  return (
    <section className="client-dl-bar glass-panel" aria-label={t("clients.bar.title")}>
      <div className="client-dl-left">
        <div className="client-dl-heading">
          <IconDownload size={16} />
          <span className="client-dl-title">{t("clients.bar.title")}</span>
          <span className="badge client-dl-version">v{CLIENT_RELEASE_VERSION}</span>
        </div>
        <div className="client-dl-sub">{t("clients.bar.subtitle")}</div>
      </div>
      <div className="client-dl-actions">
        {quick.map((item) => {
          const isCurrent = item.id === detected;
          return (
            <a
              key={item.id}
              className={isCurrent ? "primary-btn small client-dl-btn" : "ghost-btn small client-dl-btn"}
              href={item.url}
              download={item.filename}
              title={`${item.filename} (${item.sizeText})`}
            >
              <IconDownload size={14} />
              <span>{item.shortLabel}</span>
            </a>
          );
        })}
        <button
          type="button"
          className="text-btn client-dl-all"
          onClick={() => store.openSettings("clients")}
        >
          {t("clients.bar.all", { n: CLIENT_DOWNLOADS.length })}
        </button>
      </div>
    </section>
  );
}

/** 「设置 → 客户端」页面：分组展示全部 7 个平台安装包。 */
export function ClientsPage() {
  const t = useT();
  const detected = detectClientPlatform();
  const desktop = CLIENT_DOWNLOADS.filter((d) => d.group === "desktop");
  const mobile = CLIENT_DOWNLOADS.filter((d) => d.group === "mobile");

  return (
    <>
      <h1 className="page-title">{t("settings.clients")}</h1>
      <p className="row-desc clients-intro">
        {t("clients.page.intro", { version: CLIENT_RELEASE_VERSION })}
      </p>
      <ClientGroupSection title={t("clients.group.desktop")} items={desktop} detected={detected} />
      <ClientGroupSection title={t("clients.group.mobile")} items={mobile} detected={detected} />
    </>
  );
}

function ClientGroupSection({
  title,
  items,
  detected,
}: {
  title: string;
  items: readonly ClientDownload[];
  detected: string | null;
}) {
  const t = useT();
  return (
    <section className="group">
      <h2 className="group-title">{title}</h2>
      <div className="rows">
        {items.map((item) => {
          const isCurrent = item.id === detected;
          return (
            <div className="row client-row" key={item.id}>
              <div className="row-text">
                <div className="row-title client-row-title">
                  <IconMonitor size={15} />
                  <span>{item.label}</span>
                  {item.arch && (
                    <span className="client-row-arch">
                      {item.id === "windows-x64"
                        ? t("clients.arch.windows")
                        : item.id === "ios"
                          ? t("clients.arch.ios")
                          : item.arch}
                    </span>
                  )}
                  {isCurrent && <span className="badge good">{t("clients.currentOs")}</span>}
                </div>
                <div className="row-desc client-row-meta">
                  <span className="mono">{item.filename}</span>
                  <span className="client-row-dot">·</span>
                  <span>{item.sizeText}</span>
                </div>
              </div>
              <div className="row-control">
                <a
                  className={isCurrent ? "primary-btn small client-dl-btn" : "ghost-btn small client-dl-btn"}
                  href={item.url}
                  download={item.filename}
                >
                  <IconDownload size={14} />
                  <span>{t("clients.download")}</span>
                </a>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
