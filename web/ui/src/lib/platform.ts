// 控制台所在电脑的系统，用于键盘映射和操作提示。
export type Os = "mac" | "win" | "linux";

const ua = typeof navigator === "undefined" ? "" : navigator.platform || navigator.userAgent;

export const OS: Os = /Mac/.test(ua) ? "mac" : /Win/.test(ua) ? "win" : "linux";
