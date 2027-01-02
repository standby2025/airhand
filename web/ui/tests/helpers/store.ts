import { decoderSupport } from "../../src/lib/codec.ts";
import { lanTarget } from "../../src/lib/connection-form.ts";
import { fmtCode, LAN_SERVER, sameDevice } from "../../src/lib/devices.ts";
import { ENHANCE_LEVELS } from "../../src/lib/enhance.ts";
import { SCROLL_STYLES } from "../../src/lib/scroll-style.ts";
import { TOOLBAR_EDGES } from "../../src/lib/toolbar.ts";
import { loadModule } from "./sandbox.ts";

export const presets = loadModule("presets", {}, "DEFAULT_PRESET", "presetSettings");

export function storeHarness(api: object = {}, overrides: object = {}) {
  return loadModule("store", {
    api, decoderSupport, fmtCode, LAN_SERVER, lanTarget, sameDevice, TOOLBAR_EDGES, ENHANCE_LEVELS, SCROLL_STYLES,
    DEFAULT_PRESET: presets.DEFAULT_PRESET, ...overrides,
  }, "store", "observeServer", "isDesktop", "emptyDraft");
}
