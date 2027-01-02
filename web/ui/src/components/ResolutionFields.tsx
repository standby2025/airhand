import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import type { ExtensionResolution } from "../lib/api";
import {
  extensionResolution, followsScreen, ORIENTATIONS, oriented, resolutionPresets, screenResolution,
  type Orientation, type ResolutionDraft,
} from "../lib/connection-form";
import { useT } from "../lib/i18n";
import { watchLocalScreen } from "../lib/local-screen";
import { IconChevron } from "./Icons";
import { GlassSelect, LiquidChoices } from "./LiquidGlass";

export function useLocalScreen(enabled: boolean) {
  const [screen, setScreen] = useState(screenResolution);
  useEffect(() => {
    if (enabled) return watchLocalScreen(setScreen);
  }, [enabled]);
  return screen;
}

/** 设备详情与手动连接各有自己的分辨率和校验结果。 */
export function ResolutionFields({ resolution, screen, resolutionError, busy, onChange, title, children }: {
  resolution: ResolutionDraft;
  screen: ExtensionResolution;
  resolutionError: boolean;
  busy: boolean;
  onChange: (resolution: ResolutionDraft) => void;
  title?: string;
  children?: ReactNode;
}) {
  const t = useT();
  const id = useId();
  const fields = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const root = fields.current;
    if (!root || !resolutionError) return;
    root.open = true;
    const target = root.querySelector<HTMLInputElement>("input:invalid")
      ?? root.querySelector<HTMLInputElement>("input[type=number]")
      ?? root.querySelector<HTMLInputElement>("input[value=custom]");
    target?.focus();
  }, [resolutionError]);
  const change = (patch: Partial<ResolutionDraft>) => onChange({ ...resolution, ...patch });
  const presets = resolutionPresets(screen);
  const size = extensionResolution(resolution, screen);
  const follow = followsScreen(resolution);
  const orientation = follow ? "follow" : size && (size.width > size.height ? "landscape" : "portrait");
  const custom = (s: typeof screen) => ({ width: String(s.width), height: String(s.height) });
  const values = follow && size ? custom(size) : resolution;
  const chooseOrientation = (mode: Orientation) => {
    if (resolution.local) change({ landscape: mode === "follow" ? undefined : mode === "landscape" });
    else if (mode === "follow") change({ followCustom: true });
    else if (size) change({ followCustom: false, ...custom(oriented(size, mode === "landscape")) });
  };
  return (
    <details className="resolution-field" ref={fields} onToggle={(e) => {
      if (!e.currentTarget.open && resolutionError) onChange(resolution);
    }}>
      <summary>
        <span>{title ?? t("extension.resolution")}</span>
        <span className="codec-hint">
          {size ? `${follow ? `${t("extension.follow")} · ` : ""}${size.width} × ${size.height} px` : t("extension.custom")}
        </span>
        <IconChevron size={19} />
      </summary>
      <div className="resolution-options">
        <LiquidChoices count={2} index={resolution.local ? 0 : 1} disabled={busy} aria-describedby={resolutionError ? `${id}-error` : undefined}>
          <legend className="visually-hidden">{t("extension.resolution")}</legend>
          {(["local", "custom"] as const).map((value) => (
            <label key={value} htmlFor={`${id}-${value}`}>
              <input type="radio" id={`${id}-${value}`} name={`${id}-resolution`} value={value} checked={resolution.local === (value === "local")}
                onChange={() => change({
                  local: value === "local",
                  ...(value === "custom" && !resolution.width && !resolution.height && custom(size ?? presets[0] ?? screen)),
                })} />
              <span>{t(`extension.${value}`)}</span>
            </label>
          ))}
        </LiquidChoices>
        {size && size.width !== size.height && (
          <LiquidChoices count={ORIENTATIONS.length} index={ORIENTATIONS.findIndex((o) => o === orientation)} disabled={busy}>
            <legend className="visually-hidden">{t("extension.orientation")}</legend>
            {ORIENTATIONS.map((mode) => (
              <label key={mode} htmlFor={`${id}-${mode}`}>
                <input type="radio" name={`${id}-orientation`} id={`${id}-${mode}`} value={mode} checked={orientation === mode}
                  onChange={() => chooseOrientation(mode)} />
                <span>{t(`extension.${mode}`)}</span>
              </label>
            ))}
          </LiquidChoices>
        )}
      </div>
      {!resolution.local && (
        <div className="resolution-size">
          {presets.length > 0 && (
            <label className="resolution-preset" htmlFor={`${id}-preset`}>
              {t("extension.presets")}
              <GlassSelect id={`${id}-preset`} name="extension-preset" disabled={busy}
                value={presets.findIndex((p) => p.width === size?.width && p.height === size.height)}
                onChange={(e) => change({ ...custom(presets[Number(e.currentTarget.value)]), followCustom: false })}>
                <option value={-1} disabled hidden>{t("extension.custom")}</option>
                {presets.map((p, i) => (
                  <option key={`${p.width}x${p.height}`} value={i}>
                    {p.width} × {p.height}
                    {p.width !== p.height && ` · ${t(p.width > p.height ? "extension.landscape" : "extension.portrait")}`}
                    {Math.max(p.width, p.height) === Math.max(screen.width, screen.height) && ` · ${t("extension.native")}`}
                  </option>
                ))}
              </GlassSelect>
            </label>
          )}
          {(["width", "height"] as const).map((key) => (
            <label key={key} htmlFor={`${id}-${key}`}>
              {t(`extension.${key}`)}
              <input id={`${id}-${key}`} name={key} type="number" inputMode="numeric" min={320} max={8192} step={1}
                disabled={busy} required value={values[key]} aria-invalid={resolutionError}
                aria-describedby={resolutionError ? `${id}-error` : undefined}
                onChange={(e) => change({ width: values.width, height: values.height, [key]: e.currentTarget.value, followCustom: false })} />
            </label>
          ))}
        </div>
      )}
      {children}
      {resolutionError
        ? <p className="field-error" id={`${id}-error`} role="alert">{t("extension.invalid")}</p>
        : <p className="field-hint">{t("extension.off")}</p>}
    </details>
  );
}
