import wechatGroupQr from "../assets/wechat-group-qr.png";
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
  causes?: {
    zh: string[];
    en: string[];
  };
  solutions?: FaqSolution[];
  commands?: string[];
  qr?: {
    src: string;
    alt: FaqText;
    description: FaqText;
    note: FaqText;
  };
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
      zh: "Chrome 等浏览器局域网 HTTP 访问提示「本机无法解码或播放远程声音」或黑屏「本机无法解码 H.264 画面」",
      en: 'LAN HTTP access in Chrome/Chromium warns about remote audio or shows black screen "cannot decode H.264"',
    },
    symptoms: {
      zh: [
        "飞牛版当前状态：画面已通过 MSE 降级补丁正常显示，但顶部会弹出黄色提示「本机无法解码或播放远程声音」（远程声音不可用）。",
        "部分旧版本或无 MSE 支持的浏览器：已连上设备（状态栏能看到延迟和分辨率），但画面黑屏、0 fps / 0 kbps，弹出「本机无法解码 H.264 画面」。",
        "打开浏览器开发者工具（Console），可能会看到以下报错：",
      ],
      en: [
        'Current fnOS build: video displays normally via the MSE fallback patch, but a yellow notice warns that remote audio cannot be decoded or played.',
        'Older browsers without MSE support: connected with latency and resolution shown, but black screen at 0 fps / 0 kbps with a "cannot decode H.264" notice.',
        "Browser DevTools (Console) may show errors similar to:",
      ],
    },
    consoleErrors: [
      "ReferenceError: VideoDecoder is not defined",
      "TypeError: Cannot read properties of undefined (reading 'addModule')",
    ],
    causes: {
      zh: [
        "Chrome 等 Chromium 内核浏览器要求在安全上下文（HTTPS 或 localhost / 127.0.0.1）下才启用 WebCodecs（VideoDecoder / AudioDecoder）和 AudioWorklet。",
        "直接通过局域网 http://<IP>:<端口> 访问时，浏览器会禁用这些 API：飞牛版已用独立 MSE 补丁恢复 H.264 视频出画，但远程音频仍需安全上下文。",
      ],
      en: [
        "Chromium-based browsers only enable WebCodecs (VideoDecoder / AudioDecoder) and AudioWorklet inside a secure context (HTTPS, localhost, or 127.0.0.1).",
        "When opening the console over plain LAN HTTP (http://<IP>:<port>), these APIs are disabled: the fnOS MSE patch restores H.264 video, while remote audio still requires a secure context.",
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
  {
    id: "password-gated-recent-devices",
    number: 3,
    title: {
      zh: "刷新页面后「最近连接」记录被清空 / 密码登录框的用户名填什么",
      en: "Recent connections clear on reload / What username to enter in the password prompt",
    },
    causes: {
      zh: [
        "为避免在未鉴权的网页环境中暴露连接记录或续连凭证，飞牛 fnOS 版默认仅在开启了网页访问密码（AIRHAND_WEB_PASSWORD）时才会在服务端安全持久化「最近连接」记录。",
        "未设置访问密码时，连接记录仅保留在当前页面内存中，刷新后会自动清空。",
      ],
      en: [
        "To avoid exposing connection history or resume tokens without authentication, the fnOS build persists recent connections only when AIRHAND_WEB_PASSWORD is set.",
        "When no web password is configured, recent connections remain in memory only and clear when you reload the page.",
      ],
    },
    solutions: [
      {
        title: {
          zh: "开启密码访问",
          en: "Enable password protection",
        },
        steps: {
          zh: [
            "在安装/修改应用配置时填写「网页控制台访问密码（AIRHAND_WEB_PASSWORD）」，保存并重启应用后即可开启「最近连接」持久化。",
          ],
          en: [
            "Set AIRHAND_WEB_PASSWORD during install or app reconfiguration, save, and restart the app to enable recent-connection persistence.",
          ],
        },
      },
      {
        title: {
          zh: "用户名随意填写",
          en: "Any username works",
        },
        steps: {
          zh: [
            "浏览器弹出登录验证框时，用户名可以随意填写（如 admin 或任意字符），系统仅校验访问密码是否正确。",
          ],
          en: [
            "When the browser prompts for HTTP Basic credentials, any username is accepted (e.g. admin); only the password is verified.",
          ],
        },
      },
      {
        title: {
          zh: "安全说明",
          en: "Security note",
        },
        steps: {
          zh: [
            "服务端仅保存脱敏后的设备信息（控制码、别名、设备名、系统及偏好），不会保存免确认续连凭证（resume）。",
          ],
          en: [
            "Only sanitized device metadata and preferences are stored on disk (mode 0600); resume tokens are strictly stripped.",
          ],
        },
      },
    ],
  },
  {
    id: "community-wechat-group",
    number: 4,
    title: {
      zh: "交流反馈：加入「飞牛 AirHand 交流群」",
      en: 'Community & feedback: Join the "fnOS AirHand" WeChat group',
    },
    qr: {
      src: wechatGroupQr,
      alt: {
        zh: "飞牛 AirHand 交流群微信二维码",
        en: "fnOS AirHand WeChat group QR code",
      },
      description: {
        zh: "如遇安装、中继配置或画面/音频问题，欢迎微信扫码加入「飞牛 AirHand 交流群」交流反馈。",
        en: 'For install, relay, video, or audio feedback, scan the QR code in WeChat to join the "fnOS AirHand" group.',
      },
      note: {
        zh: "注意：微信群二维码 7 天内有效（当前二维码有效期至 12 月 30 日），过期前请及时更换最新二维码。",
        en: "Note: WeChat group QR codes expire after 7 days (current QR code valid until Dec 30).",
      },
    },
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

            {entry.causes && entry.causes[lang].length > 0 && (
              <div className="row stack faq-block">
                <div className="row-title faq-section-label">{t("faq.section.cause")}</div>
                <ul className="faq-list">
                  {entry.causes[lang].map((line, i) => (
                    <li key={i}>{line}</li>
                  ))}
                </ul>
              </div>
            )}

            {entry.solutions && entry.solutions.length > 0 && (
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
            )}

            {entry.qr && (
              <div className="row stack faq-block faq-qr-block">
                <p className="faq-qr-desc">{entry.qr.description[lang]}</p>
                <div className="faq-qr-frame">
                  <img className="faq-qr-img" src={entry.qr.src} alt={entry.qr.alt[lang]} width={220} height={220} />
                </div>
                <p className="faq-note faq-qr-note">
                  <IconInfo size={14} />
                  <span>{entry.qr.note[lang]}</span>
                </p>
              </div>
            )}
          </div>
        </section>
      ))}
    </>
  );
}
