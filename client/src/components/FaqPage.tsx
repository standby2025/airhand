import { useLang, useT } from "../lib/i18n";
import { IconCheck, IconInfo } from "./Icons";

interface FaqText {
  zh: string;
  en: string;
}

interface FaqSolution {
  title: FaqText;
  recommended?: boolean;
  steps: {
    zh: string[];
    en: string[];
  };
}

export interface FaqEntry {
  id: string;
  number: number;
  title: FaqText;
  symptoms?: {
    zh: string[];
    en: string[];
  };
  consoleErrors?: string[];
  causes: {
    zh: string[];
    en: string[];
  };
  solutions: FaqSolution[];
  commands?: string[];
}

/**
 * 飞牛 fnOS 版 Airhand — 常见问题列表。
 * 与独立源文档 memory/fnnas-faq.md 保持同步，后续新增条目只需向此数组追加对象。
 */
export const FAQ_ENTRIES: readonly FaqEntry[] = [
  {
    id: "http-insecure-video-decoder",
    number: 1,
    title: {
      zh: "Chrome 等浏览器连接后黑屏，提示「本机无法解码 H.264 画面」",
      en: 'Black screen after connecting in Chrome/Chromium with "cannot decode H.264"',
    },
    symptoms: {
      zh: [
        "已正常连上设备，状态栏能看到延迟和分辨率（如 11 ms、1088×2416），但画面黑屏、0 fps / 0 kbps，并弹出「本机无法解码 H.264 画面」。",
        "部分浏览器（如 Safari）可能正常出画面，但 Chrome 不行。",
        "打开浏览器开发者工具（Console），会看到类似以下报错：",
      ],
      en: [
        'Connected to the remote device with latency and resolution shown (e.g. 11 ms, 1088×2416), but the picture is black at 0 fps / 0 kbps with a "cannot decode H.264" notice.',
        "Some browsers (such as Safari) may display the picture normally while Chrome does not.",
        "Browser DevTools (Console) shows errors similar to:",
      ],
    },
    consoleErrors: [
      "ReferenceError: VideoDecoder is not defined",
      "TypeError: Cannot read properties of undefined (reading 'addModule')",
    ],
    causes: {
      zh: [
        "Chrome 等 Chromium 内核浏览器要求在安全上下文（HTTPS 或 localhost / 127.0.0.1）下才启用 WebCodecs（VideoDecoder）和 AudioWorklet。",
        "直接通过局域网 http://<IP>:<端口> 访问时，浏览器会禁用这两个 API，导致无法解码画面与输出音频；前端捕获到 ReferenceError 后，会误报为「本机无法解码 H.264 画面」。",
      ],
      en: [
        "Chromium-based browsers only enable WebCodecs (VideoDecoder) and AudioWorklet inside a secure context (HTTPS, localhost, or 127.0.0.1).",
        "When opening the console over plain LAN HTTP (http://<IP>:<port>), both APIs are disabled so video decoding and audio playback fail; catching ReferenceError is reported as an H.264 decoding failure.",
      ],
    },
    solutions: [
      {
        title: {
          zh: "推荐：改用 HTTPS 访问",
          en: "Recommended: Use HTTPS",
        },
        recommended: true,
        steps: {
          zh: [
            "将地址栏的 http:// 改为 https://（如 https://<飞牛IP>:<端口>），或通过飞牛反向代理使用 HTTPS 域名访问。",
            "提示说明：使用内置自签名证书通过 HTTPS 访问时，浏览器首次会弹出「您的连接不是私密连接 / 证书警告」提示。点击「高级 → 继续前往」跳过该提示后即可正常使用，视频解码与音频都会恢复。",
          ],
          en: [
            "Change http:// in the address bar to https:// (e.g. https://<fnOS-IP>:<port>), or access through a reverse proxy with an HTTPS domain.",
            'Note: When using the built-in self-signed certificate over HTTPS, the browser will show a certificate warning on first visit. Click "Advanced → Proceed" to continue and restore video decoding and audio.',
          ],
        },
      },
      {
        title: {
          zh: "临时方案（仅 Chrome）",
          en: "Temporary workaround (Chrome only)",
        },
        steps: {
          zh: [
            "在地址栏打开 chrome://flags/#unsafely-treat-insecure-origin-as-secure。",
            "填入当前访问地址（例如 http://192.168.89.111:4433），设为 Enabled 并重启 Chrome。",
          ],
          en: [
            "Open chrome://flags/#unsafely-treat-insecure-origin-as-secure in Chrome.",
            "Add your current console origin (for example http://192.168.89.111:4433), set it to Enabled, and restart Chrome.",
          ],
        },
      },
      {
        title: {
          zh: "本机访问",
          en: "Localhost access",
        },
        steps: {
          zh: [
            "如果是在运行服务的那台机器本机查看，改用 http://127.0.0.1:<端口> 或 http://localhost:<端口> 访问（浏览器默认将 localhost 视为安全上下文）。",
          ],
          en: [
            "If viewing directly on the machine hosting Airhand, use http://127.0.0.1:<port> or http://localhost:<port> (browsers treat localhost as a secure context).",
          ],
        },
      },
    ],
  },
  {
    id: "client-unsigned-warning",
    number: 2,
    title: {
      zh: "macOS / iOS / Windows 客户端下载后提示「已损坏」「无法验证」或需要重签",
      en: 'macOS / iOS / Windows client shows "damaged", "unverified", or requires re-signing',
    },
    causes: {
      zh: [
        "上游官方发布的桌面端和移动端安装包目前均未使用商业认证签名（macOS 为临时自签且未公证，iOS 为未签名包，Windows 安装包未做代码签名）。",
      ],
      en: [
        "Upstream official desktop and mobile packages are currently released without commercial code signing (macOS is ad-hoc signed and unnotarized, iOS is unsigned, and Windows is unsigned).",
      ],
    },
    solutions: [
      {
        title: {
          zh: "macOS（.dmg）",
          en: "macOS (.dmg)",
        },
        steps: {
          zh: [
            "将 Airhand.app 拖入「应用程序」文件夹后，在终端执行一次以下命令解除隔离属性，即可正常打开：",
          ],
          en: [
            "After dragging Airhand.app into Applications, run the following command once in Terminal to remove the quarantine attribute:",
          ],
        },
      },
      {
        title: {
          zh: "iOS / iPadOS（ios-unsigned.ipa）",
          en: "iOS / iPadOS (ios-unsigned.ipa)",
        },
        steps: {
          zh: [
            "官方包未正式签名，需使用 Sideloadly、AltStore 或自有开发者证书重签后安装。",
          ],
          en: [
            "The official IPA is unsigned. Re-sign and install it with Sideloadly, AltStore, or your own developer certificate.",
          ],
        },
      },
      {
        title: {
          zh: "Windows（.exe）",
          en: "Windows (.exe)",
        },
        steps: {
          zh: [
            "如弹出 SmartScreen「未知发布者」提示，点击「更多信息 → 仍要运行」即可。",
          ],
          en: [
            'If Windows SmartScreen warns about an unknown publisher, click "More info → Run anyway".',
          ],
        },
      },
    ],
    commands: ["xattr -dr com.apple.quarantine /Applications/Airhand.app"],
  },
];

/** 「设置 → FAQ」页面（位于「客户端」与「关于」之间，仅网页版显示）。 */
export function FaqPage() {
  const t = useT();
  const lang = useLang();

  return (
    <>
      <h1 className="page-title">{t("settings.faq")}</h1>
      <p className="row-desc faq-intro">{t("faq.page.intro")}</p>
      {FAQ_ENTRIES.map((entry) => (
        <section className="group faq-entry" key={entry.id} aria-labelledby={`faq-${entry.id}`}>
          <h2 className="group-title faq-entry-title" id={`faq-${entry.id}`}>
            <span className="faq-number">Q{entry.number}</span>
            <span>{entry.title[lang]}</span>
          </h2>
          <div className="rows">
            {entry.symptoms && entry.symptoms[lang].length > 0 && (
              <div className="row stack faq-block">
                <div className="row-title faq-section-label">{t("faq.section.symptom")}</div>
                <ul className="faq-list">
                  {entry.symptoms[lang].map((line, i) => (
                    <li key={i}>{line}</li>
                  ))}
                </ul>
                {entry.consoleErrors && entry.consoleErrors.length > 0 && (
                  <div className="faq-code-list">
                    {entry.consoleErrors.map((err) => (
                      <code className="faq-code mono" key={err}>
                        {err}
                      </code>
                    ))}
                  </div>
                )}
              </div>
            )}

            <div className="row stack faq-block">
              <div className="row-title faq-section-label">{t("faq.section.cause")}</div>
              <ul className="faq-list">
                {entry.causes[lang].map((line, i) => (
                  <li key={i}>{line}</li>
                ))}
              </ul>
            </div>

            <div className="row stack faq-block">
              <div className="row-title faq-section-label">{t("faq.section.solutions")}</div>
              <div className="faq-solutions">
                {entry.solutions.map((sol, idx) => (
                  <div
                    className={`faq-solution ${sol.recommended ? "recommended" : ""}`}
                    key={idx}
                  >
                    <div className="faq-solution-head">
                      <span className="faq-solution-index">{idx + 1}</span>
                      <span className="faq-solution-title">{sol.title[lang]}</span>
                      {sol.recommended && (
                        <span className="badge good">
                          <IconCheck size={12} />
                          <span>{t("faq.recommended")}</span>
                        </span>
                      )}
                    </div>
                    <ul className="faq-list faq-solution-steps">
                      {sol.steps[lang].map((step, i) => (
                        <li key={i}>
                          {i === 1 && sol.recommended ? (
                            <span className="faq-note">
                              <IconInfo size={14} />
                              <span>{step}</span>
                            </span>
                          ) : (
                            step
                          )}
                        </li>
                      ))}
                    </ul>
                    {entry.commands && idx === 0 && entry.commands.length > 0 && (
                      <div className="faq-code-list">
                        {entry.commands.map((cmd) => (
                          <code className="faq-code mono" key={cmd}>
                            {cmd}
                          </code>
                        ))}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            </div>
          </div>
        </section>
      ))}
    </>
  );
}
