import fs from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import vm from "node:vm";

// These tests run the browser modules with explicitly supplied dependencies,
// not a live Worker, WebSocket or clipboard. Compile once, isolate every run.
const scripts = new Map<string, vm.Script>();

export function loadModule(name: string, globals: object, ...bindings: string[]) {
  const key = [name, ...bindings].join(":");
  let script = scripts.get(key);
  if (!script) {
    const path = new URL(`../../src/lib/${name}.ts`, import.meta.url);
    const source = fs.readFileSync(path, "utf8")
      .replace(/^import[\s\S]*?from "[^"]+";\r?\n/gm, "")
      .replace(/^export \{.*\} from .*$/gm, "")
      .replace('import("./terminal")', "loadTerminal()")
      .replaceAll("import.meta.env.DEV", "false");
    const js = stripTypeScriptTypes(source).replace(/^export\s+/gm, "");
    script = new vm.Script(`${js}\n;({${bindings.join(",")}})`, { filename: path.pathname });
    scripts.set(key, script);
  }
  return script.runInNewContext(globals);
}
