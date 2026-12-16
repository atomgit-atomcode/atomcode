"use strict";

// #1900: HarmonyOS PC reports process.platform = "openharmony", so the launcher
// must map it to the published ohos (arm64) platform package.

const { test } = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const path = require("node:path");

// Resolve from a clean directory even if platform packages are installed locally.
const fs = require("node:fs");
const os = require("node:os");
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "atomcode-launcher-"));
test.after(() => fs.rmSync(dir, { recursive: true, force: true }));
const LAUNCHER = path.join(dir, "atomcode.js");
fs.copyFileSync(path.join(__dirname, "..", "bin", "atomcode.js"), LAUNCHER);

// process.platform / process.arch are configurable own properties of `process`,
// so a wrapper can emulate another host before the launcher is loaded.
function runLauncher(platform, arch) {
  const wrapper = `
    Object.defineProperty(process, "platform", { value: ${JSON.stringify(platform)} });
    Object.defineProperty(process, "arch", { value: ${JSON.stringify(arch)} });
    process.argv = [process.argv[0], ${JSON.stringify(LAUNCHER)}];
    require(${JSON.stringify(LAUNCHER)});
  `;
  return spawnSync(process.execPath, ["--no-global-search-paths", "-e", wrapper], { encoding: "utf8" });
}

function assertResolvesTo(platform, arch, expectedPackage) {
  const result = runLauncher(platform, arch);
  const stderr = result.stderr || "";
  assert.equal(
    stderr.includes("Unsupported platform"),
    false,
    `${platform} ${arch} must not hit the unsupported-platform branch:\n${stderr}`
  );
  assert.match(
    stderr,
    new RegExp(`Binary package ${expectedPackage.replace(/[.@]/g, "\\$&")} not found`)
  );
  assert.equal(result.status, 1);
}

test("openharmony + arm64 resolves to the ohos platform package", () => {
  assertResolvesTo("openharmony", "arm64", "@atomgit.com/atomcode-ohos-arm64");
});

test("ohos + arm64 keeps resolving to the ohos platform package", () => {
  assertResolvesTo("ohos", "arm64", "@atomgit.com/atomcode-ohos-arm64");
});

test("existing platform mappings are unchanged", () => {
  assertResolvesTo("android", "arm64", "@atomgit.com/atomcode-android-arm64");
  assertResolvesTo("darwin", "arm64", "@atomgit.com/atomcode-darwin-arm64");
  assertResolvesTo("darwin", "x64", "@atomgit.com/atomcode-darwin-x64");
  assertResolvesTo("linux", "arm64", "@atomgit.com/atomcode-linux-arm64");
  assertResolvesTo("linux", "x64", "@atomgit.com/atomcode-linux-x64");
  assertResolvesTo("win32", "x64", "@atomgit.com/atomcode-win32-x64");
});

test("unsupported platforms still fail loudly and list openharmony", () => {
  const result = runLauncher("freebsd", "arm64");
  const stderr = result.stderr || "";
  assert.equal(result.status, 1);
  assert.match(stderr, /Unsupported platform: freebsd arm64/);
  assert.match(stderr, /openharmony/);
});

for (const platform of ["openharmony", "ohos", "android"]) {
  test(`${platform} rejects unsupported x64 builds`, () => {
    const result = runLauncher(platform, "x64");
    assert.equal(result.status, 1);
    assert.ok(result.stderr.includes(`Unsupported platform: ${platform} x64`));
  });
}
