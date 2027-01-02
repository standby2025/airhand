// 一个表单、一个提交入口。切换标签时保留草稿，切换目标时绝不复用上一台设备的配对码。
import { useEffect, useId, useRef, useState } from "react";
import { cancelConnect, connectManual, resetDraft } from "../lib/actions";
import { api } from "../lib/browser";
import { bestCodec } from "../lib/codec";
import {
  codeDigits, lanTarget, pasteCodes, requestsPairing, validControlCode, validPairing,
} from "../lib/connection-form";
import { deviceTitle, LAN_SERVER, targetReady } from "../lib/devices";
import { useT, type MsgKey } from "../lib/i18n";
import { problemText } from "../lib/messages";
import { CODEC_LABEL, PRESETS, presetDesc, presetName } from "../lib/presets";
import { store, useStore } from "../lib/store";
import { IconAppWindow, IconArrowRight, IconClipboard, IconClose, IconExtension, IconEye, IconInfo, IconMonitor, IconTerminal, IconWarn } from "./Icons";
import { LiquidChoices } from "./LiquidGlass";
import { ResolutionFields, useLocalScreen } from "./ResolutionFields";
import { ExtensionPositionPicker } from "./ExtensionPositionPicker";
import crystal from "./crystal.svg";

const MODES = [
  ["desktop", IconMonitor], ["viewOnly", IconEye], ["extension", IconExtension], ["application", IconAppWindow], ["terminal", IconTerminal],
] as const;

export function ConnectCard() {
  const t = useT();
  const { lan, code, preset, mode, pairing, busy, error, resolution, resolutionError } = useStore((s) => s.draft);
  const screen = useLocalScreen(mode === "extension");
  const terminal = mode === "terminal";
  const application = mode === "application";
  const homeFocus = useStore((s) => s.homeFocus);
  const relay = useStore((s) => s.relay);
  const server = lan ? LAN_SERVER : relay.server;
  const online = targetReady(server, relay);
  const serverProblem = relay.problem;
  const codec = bestCodec(useStore((s) => s.decoders));
  const target = lan ? lanTarget(code, relay.lanTargets) : code;
  const known = useStore((s) => s.devices.find((d) => d.server === server && d.code === target));
  const id = useId();
  const codeInput = useRef<HTMLInputElement>(null);
  const pairingInput = useRef<HTMLInputElement>(null);
  const [feedback, setFeedback] = useState<MsgKey | null>(null);
  const [pairingError, setPairingError] = useState(false);
  const [editingPairing, setEditingPairing] = useState(false);
  const pairingProblem = requestsPairing(error?.kind);
  const showPairing = pairingProblem || !!pairing || editingPairing;
  const invalidCode = feedback === "connect.invalid" || feedback === "lan.invalid" || error?.kind === "invalidCode";
  const showError = error && error.kind !== "pairingRequired" && !(error.kind === "pairingFailed" && pairing);
  const description = [lan && `${id}-hint`, feedback ? "code-feedback" : showError && !pairingProblem && "connect-error"]
    .filter(Boolean).join(" ") || undefined;

  // 只在进入主页、取消或连接失败时聚焦。编辑控制码导致配对栏收起时，不能再选中刚输入的数字。
  useEffect(() => {
    setFeedback(null);
    setPairingError(false);
    setEditingPairing(false);
    if (busy) return;
    // 触屏首屏不主动弹出数字键盘，给模式选择和设备列表留出空间。
    if (homeFocus === 0 && !store.get().draft.error && matchMedia("(pointer: coarse)").matches) return;
    const input = pairingInput.current ?? codeInput.current;
    input?.focus();
    input?.select();
  }, [homeFocus, busy]);

  const changeCode = (next: string, nextPairing = "", nextLan = lan) => {
    setFeedback(null);
    setPairingError(false);
    setEditingPairing(false);
    store.patchDraft({ lan: nextLan, code: next, pairing: nextPairing, error: null });
  };

  const paste = (text: string, start: number, end: number) => {
    if (lan) {
      changeCode(text.trim());
      codeInput.current?.focus();
      return;
    }
    const next = pasteCodes(text, code, start, end);
    if (next) changeCode(next.code, next.pairing);
    else setFeedback("connect.pasteInvalid");
    codeInput.current?.focus();
  };

  const readClipboard = async () => {
    const draft = store.get().draft;
    try {
      const text = await api.localClipboardText();
      // 授权剪贴板期间用户可能已经换了目标或离开主页。
      if (codeInput.current && draft === store.get().draft && !store.get().deviceConnection) paste(text, 0, code.length);
    } catch {
      if (!codeInput.current || draft !== store.get().draft || store.get().deviceConnection) return;
      setFeedback("connect.pasteDenied");
      codeInput.current?.focus();
    }
  };

  const connect = () => {
    if (busy || !online) return;
    if (feedback === "connect.pasteInvalid") {
      codeInput.current?.select();
      return;
    }
    if (lan ? !target : !validControlCode(code)) {
      setFeedback(lan ? "lan.invalid" : "connect.invalid");
      codeInput.current?.focus();
      return;
    }
    if ((pairingProblem || pairing) && !validPairing(pairing)) {
      setPairingError(true);
      pairingInput.current?.focus();
      return;
    }
    setFeedback(null);
    void connectManual();
  };

  return (
    <section className="card connect-card" aria-labelledby="connect-title">
      <div className="connect-heading">
        <h1 className="card-title" id="connect-title">{t("connect.title")}</h1>
        <div className={`crystal-mark ${busy ? "busy" : ""}`} aria-hidden>
          <img src={crystal} alt="" draggable={false} />
          <img src={crystal} alt="" draggable={false} />
        </div>
      </div>
      <form className="connect-form" aria-labelledby="connect-title" method="post" noValidate onSubmit={(e) => {
        e.preventDefault();
        connect();
      }}>
        <LiquidChoices className="modes" count={MODES.length} index={MODES.findIndex(([id]) => id === mode)} disabled={busy}>
          <legend className="visually-hidden">{t("connect.mode")}</legend>
          {MODES.map(([value, Icon]) => (
            <label key={value} title={t(`connect.${value}`)}>
              <input type="radio" name="mode" value={value} checked={mode === value} aria-label={t(`connect.${value}`)}
                onChange={() => store.patchDraft({ mode: value, resolutionError: false, ...(!pairingProblem && { error: null }) })} />
              <span><Icon size={24} /><span className="mode-long">{t(`connect.${value}`)}</span>
                <span className="mode-short">{t(`connect.short.${value}`)}</span></span>
            </label>
          ))}
        </LiquidChoices>

        {!!relay.server && relay.lanTargets.length > 0 && relay.server !== LAN_SERVER && (
          <LiquidChoices count={2} index={lan ? 1 : 0} disabled={busy}>
            <legend className="visually-hidden">{t("lan.method")}</legend>
            {(["relay", "lan"] as const).map((method) => (
              <label key={method} htmlFor={`${id}-${method}`}>
                <input id={`${id}-${method}`} type="radio" name="method" value={method} checked={lan === (method === "lan")}
                  onChange={() => changeCode("", "", method === "lan")} />
                <span>{t(method === "lan" ? "lan.title" : "lan.byCode")}</span>
              </label>
            ))}
          </LiquidChoices>
        )}
        <div className="field">
          <div className="field-label">
            <label htmlFor="connect-code">{t(lan ? "lan.address" : "connect.code")}</label>
            {known && <span className="field-known ellipsis">{t("devices.known", { name: deviceTitle(known) })}</span>}
          </div>
          {lan && <p className="field-hint" id={`${id}-hint`}>{t("lan.inputHint")}</p>}
          <div className={`code-entry ${invalidCode ? "invalid" : ""}`}>
            <input id="connect-code" ref={codeInput} name={lan ? "address" : "code"} type="text" inputMode={lan ? "text" : "numeric"}
              list={lan ? `${id}-targets` : undefined} autoComplete="off" autoCapitalize="none" autoCorrect="off"
              required maxLength={lan ? undefined : 6} spellCheck={false} enterKeyHint="go" value={code} disabled={busy}
              placeholder={lan ? relay.lanTargets[0] : t("connect.placeholder")} aria-invalid={invalidCode}
              aria-describedby={description}
              onPaste={(e) => {
                if (lan) return;
                e.preventDefault();
                const { selectionStart, selectionEnd } = e.currentTarget;
                paste(e.clipboardData.getData("text"), selectionStart ?? 0, selectionEnd ?? code.length);
              }}
              onChange={(e) => {
                const next = lan ? e.currentTarget.value : codeDigits(e.currentTarget.value);
                if (next !== code || feedback) changeCode(next);
              }} />
            {lan && <datalist id={`${id}-targets`}>
              {relay.lanTargets.map((address) => <option key={address} value={address} />)}
            </datalist>}
            {code ? (
              <button type="button" className="icon-btn" disabled={busy} title={t("connect.clear")} aria-label={t("connect.clear")}
                onClick={() => {
                  setFeedback(null);
                  setPairingError(false);
                  setEditingPairing(false);
                  resetDraft();
                  codeInput.current?.focus();
                }}><IconClose size={18} /></button>
            ) : (
              <button type="button" className="paste-btn" disabled={busy} onClick={readClipboard}>
                <IconClipboard size={15} />{t("connect.paste")}
              </button>
            )}
          </div>
          {feedback && <p className="field-error" role="alert" id="code-feedback">{t(feedback)}</p>}
        </div>

        {showPairing && (
          <div className="field pairing-field">
            <label className="field-label" htmlFor="connect-pairing">{t("connect.pairing")}</label>
            <input id="connect-pairing" name="pairing" className="pairing-input" ref={pairingInput} value={pairing}
              required={pairingProblem} inputMode="numeric" autoComplete="one-time-code" placeholder="000 000" disabled={busy} enterKeyHint="go"
              aria-invalid={pairingError || (error?.kind === "pairingFailed" && !pairing)}
              aria-describedby={!pairingError && showError && pairingProblem ? "connect-error" : "connect-pairing-hint"}
              onChange={(e) => {
                setEditingPairing(true);
                setPairingError(false);
                store.patchDraft({ pairing: codeDigits(e.currentTarget.value).slice(0, 6) });
              }} />
            {pairingError ? (
              <p className="field-error" id="connect-pairing-hint" role="alert">{t("connect.pairingLength")}</p>
            ) : !showError || !pairingProblem ? (
              <p className="field-hint" id="connect-pairing-hint">{t("connect.pairingHint")}</p>
            ) : null}
          </div>
        )}
        {showError && (
          <div className="alert bad" id="connect-error" role="alert">
            <IconWarn size={16} /><span className="alert-text">{problemText(error)}</span>
          </div>
        )}

        {mode === "extension" && <>
          <ResolutionFields resolution={resolution} screen={screen} busy={busy} resolutionError={resolutionError}
            onChange={(resolution) => store.patchDraft({ resolution, resolutionError: false })} />
          <ExtensionPositionPicker value={resolution.position} disabled={busy}
            onChange={(position) => store.patchDraft({ resolution: { ...resolution, position } })} />
        </>}
        {terminal ? (
          <div className="terminal-explainer"><IconInfo size={20} /><p>{t("connect.terminalTip")}</p></div>
        ) : (
          <div className="field quality-field">
            <div className="field-label">
              <span id="quality-title">{t("connect.quality")}</span>
              {codec && <span className="codec-hint">{t("connect.prefer", { codec: CODEC_LABEL[codec] })}</span>}
            </div>
            <LiquidChoices className="presets" count={PRESETS.length} index={PRESETS.findIndex((p) => p.id === preset)}
              disabled={busy} aria-labelledby="quality-title">
              {PRESETS.map(({ id }) => (
                <label key={id} title={presetDesc(id)}>
                  <input type="radio" name="quality" value={id} checked={preset === id}
                    onChange={() => store.patchDraft({ preset: id })} />
                  <span>{presetName(id)}</span>
                </label>
              ))}
            </LiquidChoices>
            <p className="field-hint" aria-live="polite"><span key={mode + preset}>
              {application ? t("connect.applicationTip") : mode === "viewOnly" ? t("connect.viewOnlyTip") : presetDesc(preset)}
            </span></p>
          </div>
        )}

        <div className="card-actions">
          <button type="submit" className="connect-button" aria-busy={busy} disabled={busy || !online || (!terminal && !codec)}>
            {busy && <span className="spinner" />}
            <span>{t(busy ? "connect.busy" : terminal ? "connect.openTerminal" : application ? "apps.choose" : "connect.go")}</span>
            {!busy && <IconArrowRight size={20} strokeWidth={2} />}
          </button>
          {busy && <button type="button" className="ghost-btn large" onClick={cancelConnect}>{t("connect.cancel")}</button>}
        </div>
        {!online && (
          <div className="server-note" role="status">
            <span>{serverProblem?.kind === "relayChanged" ? problemText(serverProblem)
              : serverProblem ? `${problemText(serverProblem)} · ${t("server.retrying")}` : t("connect.waitServer")}</span>
            <button type="button" className="text-btn" onClick={() => store.openSettings("server")}>{t("settings.server")}</button>
          </div>
        )}
      </form>
    </section>
  );
}
