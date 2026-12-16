"use strict";

// #1900: npm skips optional platform packages whose "os" field does not contain
// process.platform. HarmonyOS PC reports "openharmony", so the generated ohos
// platform package must declare both "openharmony" and "ohos".

const { test } = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const path = require("node:path");

const MANIFEST_SCRIPT = path.join(__dirname, "..", "scripts", "platform-package.js");
const BUILD_SCRIPT = path.join(__dirname, "..", "scripts", "build_npm_package.sh");
const { buildPlatformManifest } = require(MANIFEST_SCRIPT);

// npm's install-time platform check: the running process.platform must be listed.
function npmAllows(manifest, platform) {
  return !Array.isArray(manifest.os) || manifest.os.includes(platform);
}

test("ohos platform package declares openharmony and ohos", () => {
  const manifest = buildPlatformManifest("ohos-arm64", "ohos", "arm64", "5.2.11");
  assert.deepEqual(manifest.os, ["openharmony", "ohos"]);
  assert.deepEqual(manifest.cpu, ["arm64"]);
  assert.equal(manifest.name, "@atomgit.com/atomcode-ohos-arm64");
  assert.equal(manifest.version, "5.2.11");
  assert.equal(manifest.bin.atomcode, "./bin/atomcode");
});

test("npm accepts the ohos platform package for openharmony, ohos and rejects linux", () => {
  const manifest = buildPlatformManifest("ohos-arm64", "ohos", "arm64", "5.2.11");
  assert.equal(npmAllows(manifest, "openharmony"), true);
  assert.equal(npmAllows(manifest, "ohos"), true);
  assert.equal(npmAllows(manifest, "linux"), false);
});

test("other platform packages keep a single os entry", () => {
  const expectations = [
    ["darwin-arm64", "darwin", "arm64", "./bin/atomcode"],
    ["darwin-x64", "darwin", "x64", "./bin/atomcode"],
    ["linux-arm64", "linux", "arm64", "./bin/atomcode"],
    ["linux-x64", "linux", "x64", "./bin/atomcode"],
    ["win32-x64", "win32", "x64", "./bin/atomcode.exe"],
  ];
  for (const [tag, os, arch, bin] of expectations) {
    const manifest = buildPlatformManifest(tag, os, arch, "5.2.11");
    assert.deepEqual(manifest.os, [os]);
    assert.deepEqual(manifest.cpu, [arch]);
    assert.equal(manifest.name, `@atomgit.com/atomcode-${tag}`);
    assert.equal(manifest.bin.atomcode, bin);
    assert.equal(npmAllows(manifest, "openharmony"), false);
    assert.equal(npmAllows(manifest, os), true);
  }
});

test("the generator prints JSON to stdout, as the build script consumes it", () => {
  const result = spawnSync(
    process.execPath,
    [MANIFEST_SCRIPT, "ohos-arm64", "ohos", "arm64", "5.2.11"],
    { encoding: "utf8" }
  );
  assert.equal(result.status, 0, result.stderr);
  const manifest = JSON.parse(result.stdout);
  assert.deepEqual(manifest.os, ["openharmony", "ohos"]);
});

test("the build script generates the ohos platform package through the generator", () => {
  const fs = require("node:fs");
  const script = fs.readFileSync(BUILD_SCRIPT, "utf8");
  assert.match(script, /scripts\/platform-package\.js/);
  const syntax = spawnSync("bash", ["-n", BUILD_SCRIPT], { encoding: "utf8" });
  assert.equal(syntax.status, 0, syntax.stderr);
});