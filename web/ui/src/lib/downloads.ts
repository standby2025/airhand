// 上游 Release v0.6.0 的全平台客户端安装包信息，对应 www/downloads/ 下的本地文件。

export const CLIENT_RELEASE_VERSION = "0.6.0";

export type ClientGroup = "desktop" | "mobile";

export type ClientId =
  | "windows-x64"
  | "macos-arm64"
  | "macos-x64"
  | "linux-x64"
  | "linux-arm64"
  | "android"
  | "ios";

export interface ClientDownload {
  id: ClientId;
  group: ClientGroup;
  label: string;
  shortLabel: string;
  arch?: string;
  filename: string;
  sizeBytes: number;
  sizeText: string;
  url: string;
}

function makeDownload(item: Omit<ClientDownload, "url" | "sizeText">): ClientDownload {
  const mb = item.sizeBytes / (1024 * 1024);
  return {
    ...item,
    sizeText: `${mb.toFixed(1)} MB`,
    url: `downloads/${item.filename}`,
  };
}

export const CLIENT_DOWNLOADS: readonly ClientDownload[] = [
  makeDownload({
    id: "windows-x64",
    group: "desktop",
    label: "Windows",
    shortLabel: "Windows",
    arch: "x64 installer (.exe)",
    filename: "Airhand_0.6.0_windows-x64-setup.exe",
    sizeBytes: 16642803,
  }),
  makeDownload({
    id: "macos-arm64",
    group: "desktop",
    label: "macOS (Apple Silicon)",
    shortLabel: "macOS ARM64",
    arch: "arm64 (.dmg)",
    filename: "Airhand_0.6.0_macos-arm64.dmg",
    sizeBytes: 19622713,
  }),
  makeDownload({
    id: "macos-x64",
    group: "desktop",
    label: "macOS (Intel)",
    shortLabel: "macOS Intel",
    arch: "x64 (.dmg)",
    filename: "Airhand_0.6.0_macos-x64.dmg",
    sizeBytes: 21682675,
  }),
  makeDownload({
    id: "linux-x64",
    group: "desktop",
    label: "Linux (x64)",
    shortLabel: "Linux x64",
    arch: "amd64 (.deb)",
    filename: "Airhand_0.6.0_linux-x64.deb",
    sizeBytes: 20382212,
  }),
  makeDownload({
    id: "linux-arm64",
    group: "desktop",
    label: "Linux (ARM64)",
    shortLabel: "Linux ARM64",
    arch: "arm64 (.deb)",
    filename: "Airhand_0.6.0_linux-arm64.deb",
    sizeBytes: 18155092,
  }),
  makeDownload({
    id: "android",
    group: "mobile",
    label: "Android",
    shortLabel: "Android",
    arch: "APK (.apk)",
    filename: "Airhand_0.6.0_android.apk",
    sizeBytes: 24467265,
  }),
  makeDownload({
    id: "ios",
    group: "mobile",
    label: "iOS",
    shortLabel: "iOS",
    arch: "unsigned (.ipa)",
    filename: "Airhand_0.6.0_ios-unsigned.ipa",
    sizeBytes: 8756290,
  }),
];

/** 识别当前访问浏览器所在的操作系统/架构，用于高亮默认下载按钮与「当前系统」徽章。 */
export function detectClientPlatform(): ClientId | null {
  if (typeof navigator === "undefined") return null;
  const ua = navigator.userAgent || "";
  const plat = navigator.platform || "";

  if (/Android/i.test(ua)) return "android";
  if (/iPhone|iPad|iPod/i.test(ua) || (/Mac/i.test(plat) && navigator.maxTouchPoints > 1)) return "ios";
  if (/Win/i.test(plat) || /Windows/i.test(ua)) return "windows-x64";
  if (/Mac/i.test(plat) || /Macintosh|Mac OS X/i.test(ua)) {
    const hints = (navigator as Navigator & { userAgentData?: { architecture?: string } }).userAgentData;
    if (hints?.architecture === "x86") return "macos-x64";
    if (hints?.architecture === "arm") return "macos-arm64";
    if (/Intel/i.test(ua) && !/ARM/i.test(ua)) return "macos-x64";
    return "macos-arm64";
  }
  if (/Linux/i.test(plat) || /Linux/i.test(ua)) {
    if (/aarch64|arm64/i.test(ua) || /aarch64|arm64/i.test(plat)) return "linux-arm64";
    return "linux-x64";
  }
  return null;
}

/** 首页底部下载条展示的快捷平台：当前系统置顶高亮，随后补齐常用平台。 */
export function quickClientDownloads(detected: ClientId | null): ClientDownload[] {
  const byId = new Map(CLIENT_DOWNLOADS.map((d) => [d.id, d]));
  const defaults: ClientId[] = ["windows-x64", "android", "linux-x64"];
  const orderedIds: ClientId[] = [];
  if (detected && byId.has(detected)) orderedIds.push(detected);
  for (const id of defaults) {
    if (!orderedIds.includes(id)) orderedIds.push(id);
  }
  return orderedIds.slice(0, 4).map((id) => byId.get(id)!);
}
