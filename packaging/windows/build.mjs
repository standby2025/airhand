// Run after the native x64 release build. No package manager or NSIS add-ons.
import { execFileSync } from "node:child_process";
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../..");
const manifest = readFileSync(join(here, "payload.txt"), "utf8").trim().split(/\r?\n/);
const crtFiles = manifest.filter((name) => !name.includes("/") && name.endsWith(".dll"));

export function payloadSource(name, binary, crt) {
  if (name === "airhand.exe") return binary;
  if (crtFiles.includes(name)) return join(crt, name);
  if (name.startsWith("licenses/")) return join(root, "assets", name);
  throw new Error(`Unexpected installer payload: ${name}`);
}

export function packageVersion(toml) {
  const pkg = toml.split(/^\[workspace\.package\]\s*$/m)[1]?.split(/^\[/m)[0];
  // The version is used in filenames *and* the NSIS preprocessor.
  const match = pkg?.match(/^version\s*=\s*"((\d+\.\d+\.\d+)(?:-[\w.-]+)?(?:\+[\w.-]+)?)"\s*$/m);
  if (!match || match[2].split(".").some((part) => Number(part) > 65535)) {
    throw new Error("Invalid [workspace.package] version in desktop/Cargo.toml");
  }
  return { version: match[1], productVersion: `${match[2]}.0` };
}

function directories(parent) {
  if (!parent || !existsSync(parent)) return [];
  return readdirSync(parent, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => join(parent, entry.name));
}

// Use Microsoft's app-local redistributables, not possibly stale System32
// files or a machine-wide runtime installer (CurrentUser may have no admin).
export function findCrt(env) {
  const complete = (dir) => crtFiles.every((name) => existsSync(join(dir, name)));
  if (env.AIRHAND_CRT_DIR) {
    if (complete(env.AIRHAND_CRT_DIR)) return resolve(env.AIRHAND_CRT_DIR);
    throw new Error("AIRHAND_CRT_DIR does not contain the x64 Visual C++ CRT");
  }
  const visualStudio = [env.ProgramFiles, env["ProgramFiles(x86)"]]
    .filter(Boolean)
    .flatMap((base) => directories(join(base, "Microsoft Visual Studio")))
    .flatMap(directories);
  if (env.VSINSTALLDIR) visualStudio.unshift(env.VSINSTALLDIR);
  const redist = visualStudio.flatMap((vs) => directories(join(vs, "VC/Redist/MSVC")));
  if (env.VCToolsRedistDir) redist.push(resolve(env.VCToolsRedistDir));
  const crt = redist
    .sort((a, b) => b.split(/[\\/]/).at(-1).localeCompare(a.split(/[\\/]/).at(-1), "en", { numeric: true }))
    .flatMap((version) => directories(join(version, "x64")))
    .find((dir) => /Microsoft\.VC\d+\.CRT$/i.test(dir) && complete(dir));
  if (!crt) throw new Error("Visual C++ x64 redistributables not found; set AIRHAND_CRT_DIR");
  return crt;
}

function checkX64(path) {
  const image = readFileSync(path);
  const pe = image.readUInt32LE(60);
  if (image.readUInt16LE(0) !== 0x5a4d || image.readUInt32LE(pe) !== 0x4550 ||
      image.readUInt16LE(pe + 4) !== 0x8664) {
    throw new Error(`Expected an x64 Windows binary: ${path}`);
  }
}

export function compiler(env) {
  if (env.MAKENSIS) return env.MAKENSIS;
  for (const base of [env["ProgramFiles(x86)"], env.ProgramFiles]) {
    if (base && existsSync(join(base, "NSIS/makensis.exe"))) return join(base, "NSIS/makensis.exe");
  }
  return "makensis.exe";
}

const run = (tool, args) => execFileSync(tool, args, { cwd: here, stdio: "inherit", windowsHide: true });

export function compileInstaller(work, output, { version, productVersion }) {
  run(compiler(process.env), [
    "/V3", "/WX", "/INPUTCHARSET", "UTF8", `/DVERSION=${version}`, `/DPRODUCT_VERSION=${productVersion}`,
    `/DWORK=${work}`, `/DOUTPUT=${output}`, "installer.nsi",
  ]);
}

export function build(binary, outputDir) {
  if (process.platform !== "win32") throw new Error("Build the Windows installer on Windows");
  const pkg = packageVersion(readFileSync(join(root, "desktop/Cargo.toml"), "utf8"));
  checkX64(binary);
  const crt = findCrt(process.env);
  console.log(`Using app-local runtime from ${crt}`);

  mkdirSync(outputDir, { recursive: true });
  const work = mkdtempSync(join(outputDir, ".airhand-nsis-"));
  const installer = join(outputDir, `Airhand_${pkg.version}_x64-setup.exe`);
  try {
    // Only these files and the generated uninstaller can reach the install
    // directory. In particular, never recurse into a developer's target/.
    for (const name of manifest) {
      const source = payloadSource(name, binary, crt);
      if (crtFiles.includes(name)) checkX64(source);
      const dest = join(work, "payload", name);
      mkdirSync(dirname(dest), { recursive: true });
      copyFileSync(source, dest);
    }
    // This runs before the app's CRT exists, including during an upgrade.
    run("rustc", [
      "--edition=2024", "--target=x86_64-pc-windows-msvc", "-Ctarget-feature=+crt-static",
      "-Copt-level=s", "-Cstrip=symbols", "-Cpanic=abort", "-Dwarnings",
      "transaction.rs", "-o", join(work, "transaction.exe"),
    ]);
    compileInstaller(work, installer, pkg);
    console.log(`Built ${installer}`);
    return installer;
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  build(join(root, "desktop/target/release/airhand.exe"), join(root, "dist"));
}
