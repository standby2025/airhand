import { useId, useLayoutEffect, useRef, useState } from "react";
import { cancelConnect, retryDevice } from "../lib/actions";
import { codeDigits, requestsPairing, validPairing } from "../lib/connection-form";
import { deviceTitle, fmtCode, LAN_SERVER, sameDevice } from "../lib/devices";
import { useT } from "../lib/i18n";
import { problemText } from "../lib/messages";
import { useStore, type DeviceConnection } from "../lib/store";
import { IconKey, IconWarn } from "./Icons";

/** 也用于从会话打开远程应用、恢复已关闭的标签，不必返回主页。 */
export function DeviceConnectionDialog() {
  const connection = useStore((s) => s.deviceConnection);
  return connection && <ConnectionPrompt connection={connection} />;
}

function ConnectionPrompt({ connection }: { connection: DeviceConnection }) {
  const t = useT();
  const id = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [pairing, setPairing] = useState("");
  const [invalid, setInvalid] = useState(false);
  const { mode, code, server, error } = connection;
  const saved = useStore((s) => s.devices.find((d) => sameDevice(d, connection)));
  const title = saved ? deviceTitle(saved) : connection.name || fmtCode(code);
  const needsPairing = requestsPairing(error?.kind);
  useLayoutEffect(() => {
    const d = dialog.current!;
    d.showModal();
    return () => d.close();
  }, []);
  useLayoutEffect(() => {
    (input.current ?? cancel.current)?.focus();
  }, [error]);

  return (
    <dialog ref={dialog} className="dialog device-prompt" aria-labelledby={`${id}-title`}
      aria-describedby={`${id}-target ${id}-message`} onCancel={cancelConnect}>
      <h1 id={`${id}-title`} className="card-title">
        {!error ? <span className="spinner" /> : needsPairing ? <IconKey /> : <IconWarn />}
        {t(`connect.${mode}`)} · {title}
      </h1>
      <p id={`${id}-target`} className="device-address">{fmtCode(code)} · {server === LAN_SERVER ? t("lan.title") : server}</p>
      <p id={`${id}-message`} className={error ? "dialog-body" : "muted"} role="status">
        {error ? problemText(error) : t("connect.busy")}
      </p>
      <form method="post" noValidate onSubmit={(e) => {
        e.preventDefault();
        if (!error) return;
        if (needsPairing && !validPairing(pairing)) {
          setInvalid(true);
          input.current?.focus();
          return;
        }
        void retryDevice(connection, needsPairing ? pairing : null);
        setPairing("");
        setInvalid(false);
      }}>
        {needsPairing && (
          <div className="field">
            <label htmlFor={id}>{t("connect.pairing")}</label>
            <input id={id} name="device-pairing" ref={input} value={pairing} className="text-input"
              inputMode="numeric" autoComplete="one-time-code" required enterKeyHint="go" placeholder="000 000"
              aria-invalid={invalid || (error?.kind === "pairingFailed" && !pairing)}
              aria-describedby={invalid ? `${id}-invalid` : `${id}-message`}
              onChange={(e) => {
                setInvalid(false);
                setPairing(codeDigits(e.currentTarget.value).slice(0, 6));
              }} />
            {invalid && <p id={`${id}-invalid`} className="field-error" role="alert">{t("connect.pairingLength")}</p>}
          </div>
        )}
        <div className="dialog-actions">
          <button type="button" ref={cancel} className="ghost-btn" onClick={cancelConnect}>{t("connect.cancel")}</button>
          {error && error.kind !== "lanDenied" && <button type="submit" className="primary-btn">
            {t(needsPairing ? "session.pairAndReconnect" : "session.reconnect")}
          </button>}
        </div>
      </form>
    </dialog>
  );
}
