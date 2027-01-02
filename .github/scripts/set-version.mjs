// 把发布版本（来自 git tag）写进各端的清单文件，只在 CI 的检出目录里改，不提交。
//
//   node .github/scripts/set-version.mjs 0.4.0-rc.1
//
// 版本号只能是 X.Y.Z 或 X.Y.Z-rc.N：Android 的 versionCode 由它算出（见 android/app/build.gradle.kts 的 appVersionCode）。
// Apple 的 CFBundleShortVersionString 只能是 X.Y.Z；应用和更新器用完整版本（含 -rc.N）。
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const root = new URL("../../", import.meta.url);
const read = (file) => readFileSync(new URL(file, root), "utf8");
const cargoVersion = /^(version\s*=\s*")([^"]+)(")/m;

// 每个工作区只有一个锁文件。桌面端所有成员继承同一个 [workspace.package].version。
const withPaths = ["", "desktop/", "web/"];
const workspaces = [...withPaths, "android/native/", "ios/native/"];
const desktopMembers = ["airhand-host", "airhand-player", "airhand-clipboard", "airhand-profile", "airhand-updater"];
const members = ["crates/airhand-proto/", "crates/airhand-link/", "crates/airhand-terminal/", "crates/airhand-mobile/"];

// 先验证所有输入，再一次写回；测试在内存里验证同一份改动，不改检出目录。
export function releaseChanges(version, load = read) {
  const tag = /^(0|[1-9]\d*)\.(0|[1-9]\d?)\.(0|[1-9]\d?)(?:-rc\.([1-9]\d?))?$/.exec(version);
  if (!tag || Number(tag[4]) > 98) throw new Error(`Expected X.Y.Z or X.Y.Z-rc.N (rc 1–98), got "${version}"`);
  const changes = new Map();
  const replace = (file, pattern, next = version) => {
    const text = changes.get(file) ?? load(file);
    if (!pattern.test(text)) throw new Error(`${file}: version field not found`);
    changes.set(file, text.replace(pattern, (_, pre, _old, post) => pre + next + post));
  };

  // airhand-paths inherits the root workspace version; desktop and web also
  // lock it as a local dependency, but mobile builds do not depend on it.
  const packages = new Set([...desktopMembers, "airhand-paths"]);
  const roots = new Map();
  for (const dir of [...workspaces, ...members]) {
    const file = `${dir}Cargo.toml`;
    replace(file, cargoVersion);
    const name = dir ? /^name\s*=\s*"([^"]+)"/m.exec(changes.get(file))?.[1] : "airhand-server";
    if (!name) throw new Error(`${file}: package name not found`);
    packages.add(name);
    roots.set(dir, name);
  }
  for (const dir of workspaces) {
    const file = `${dir}Cargo.lock`;
    const expected = new Set([roots.get(dir), ...(dir === "desktop/" ? desktopMembers : [])]);
    if (withPaths.includes(dir)) expected.add("airhand-paths");
    // 不改注册表或 Git 依赖（例如 airhand-dock），也不重排 Cargo.lock。
    const lock = load(file).replace(/^(name = "([^"]+)"\r?\nversion = ")[^"]+"(?!\r?\nsource = )/gm, (line, pre, name) => {
      if (!packages.has(name)) return line;
      expected.delete(name);
      return `${pre}${version}"`;
    });
    if (expected.size) throw new Error(`${file}: missing ${[...expected].join(", ")}`);
    changes.set(file, lock);
  }
  replace("android/app/build.gradle.kts", /^(val appVersion\s*=\s*")([^"]+)(")/m);
  replace("ios/project.yml", /^(\s*MARKETING_VERSION:\s*")([^"]+)(")/m, version.split("-")[0]);
  replace("ios/project.yml", /^(\s*AIRHAND_VERSION:\s*")([^"]+)(")/m);
  return changes;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const version = process.argv[2] ?? "";
  if (version === "--print") {
    console.log(cargoVersion.exec(read("desktop/Cargo.toml"))[2]);
  } else {
    for (const [file, text] of releaseChanges(version)) {
      writeFileSync(new URL(file, root), text);
      console.log(`${file}: ${version}`);
    }
  }
}
