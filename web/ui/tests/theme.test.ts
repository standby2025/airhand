import assert from "node:assert/strict";
import { test } from "node:test";
import { loadModule } from "./helpers/sandbox.ts";

test("明确选择跟随系统时也保存，刷新后不会回到默认深色", () => {
  const prefs = new Map<string, string>();
  const localStorage = {
    getItem: (key: string) => prefs.get(key),
    setItem: (key: string, value: string) => prefs.set(key, value),
  };
  const load = () => loadModule("theme", { localStorage }, "saveThemePref", "getThemePref");
  assert.equal(load().getThemePref(), "dark");
  for (const theme of ["light", "dark", "system"]) {
    assert.equal(load().saveThemePref(theme), true);
    assert.equal(prefs.get("airhand.theme"), theme);
    assert.equal(load().getThemePref(), theme);
  }
  assert.equal(loadModule("theme", {}, "saveThemePref").saveThemePref("light"), false);
});
