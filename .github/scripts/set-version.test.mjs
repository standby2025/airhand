import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { releaseChanges } from "./set-version.mjs";

const read = (file) => readFileSync(new URL(`../../${file}`, import.meta.url), "utf8");

for (const version of ["1.2.3", "1.2.3-rc.4"]) {
  test(`tag ${version} reaches the native app, updater and all shipping Cargo workspaces`, () => {
    const changes = releaseChanges(version);
    assert.match(read("crates/airhand-paths/Cargo.toml"), /^version\.workspace = true$/m);
    for (const dir of ["", "desktop/", "web/"]) {
      assert.ok(changes.get(`${dir}Cargo.lock`).replaceAll("\r\n", "\n")
        .includes(`name = "airhand-paths"\nversion = "${version}"`));
    }
    const [pkg, ...bins] = changes.get("desktop/Cargo.toml").split("[[bin]]");
    assert.match(pkg, /^name = "airhand-desktop"/m);
    assert.ok(bins.some((bin) => /^name = "airhand"/m.test(bin)));
    const desktop = changes.get("desktop/Cargo.lock").replaceAll("\r\n", "\n");
    for (const name of ["airhand-desktop", "airhand-host", "airhand-clipboard", "airhand-player", "airhand-profile", "airhand-updater"]) {
      assert.ok(desktop.includes(`name = "${name}"\nversion = "${version}"`));
      const member = name === "airhand-desktop" ? "" : `${name.slice("airhand-".length)}/`;
      assert.match(read(`desktop/${member}Cargo.toml`), /^version\.workspace = true$/m);
    }
    for (const dir of ["", "desktop/", "web/", "android/native/", "ios/native/"]) {
      assert.equal(/^version = "([^"]+)"/m.exec(changes.get(`${dir}Cargo.toml`))[1], version, dir);
      const file = `${dir}Cargo.lock`;
      const before = read(file).split("[[package]]");
      const after = changes.get(file).split("[[package]]");
      assert.equal(after.length, before.length);
      for (const [index, pkg] of before.entries()) {
        // Local packages have no Cargo source. External packages must stay byte-for-byte intact.
        const local = /^name = "airhand/m.test(pkg) && !/^source = /m.test(pkg);
        assert.equal(after[index], local ? pkg.replace(/^version = ".+"/m, `version = "${version}"`) : pkg, file);
      }
    }
    assert.ok(changes.get("android/app/build.gradle.kts").includes(`val appVersion = "${version}"`));
    assert.ok(changes.get("ios/project.yml").includes('MARKETING_VERSION: "1.2.3"'));
    assert.ok(changes.get("ios/project.yml").includes(`AIRHAND_VERSION: "${version}"`));
    assert.deepEqual(releaseChanges(version, (path) => changes.get(path)), changes);
  });
}

test("reject malformed releases and missing native version fields before writing", () => {
  for (const invalid of ["", "1.2", "1.2.3-beta.1", "1.2.3-rc.0", "1.2.3-rc.99", "01.2.3", "1.2.3\nx"]) {
    assert.throws(() => releaseChanges(invalid), /Expected/);
  }
  for (const file of ["desktop/Cargo.toml", "desktop/Cargo.lock"]) {
    assert.throws(() => releaseChanges("1.2.3", (path) => path === file ? "" : read(path)), { message: new RegExp(file) });
  }
  assert.throws(() => releaseChanges("1.2.3", (path) =>
    path === "desktop/Cargo.lock" ? read(path).replace('name = "airhand-host"', 'name = "other"') : read(path)
  ), /missing airhand-host/);
});
