import assert from "node:assert/strict";
import { test } from "node:test";
import { watchVisibility } from "../src/lib/visibility.ts";

function page(hidden = false) {
  const doc = Object.assign(new EventTarget(), { hidden }) as Document & { hidden: boolean };
  return { doc, hide(value: boolean) {
    doc.hidden = value;
    doc.dispatchEvent(new Event("visibilitychange"));
  } };
}

test("网页和弹窗独立读取初值、隐藏和恢复，移除监听后不再通知", () => {
  const main = page(true);
  const popout = page();
  const values: boolean[] = [];
  const off = watchVisibility(main.doc, (v) => values.push(v));
  popout.hide(true);
  main.hide(true);
  main.hide(false);
  main.hide(true);
  off();
  main.hide(false);
  assert.deepEqual(values, [true, false, true]);
});
