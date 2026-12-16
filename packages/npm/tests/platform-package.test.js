"use strict";

// #1900: npm skips optional platform packages whose "os" field does not contain
// process.platform. HarmonyOS PC reports "openharmony", so the generated ohos
// platform package must declare both "openharmony" and "ohos".

const { test } = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const path = require("node:path");
const fs = require("node:fs");
const os = require("node:os");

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
    ["android-arm64", "android", "arm64", "./bin/atomcode"],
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

// Run the real build with local stand-ins for both network commands. Capture
// the exact packages that would be published, in a global install layout.
function build(t, status = 200, allPlatforms = false) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "atomcode-npm-"));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const scope = path.join(tmp, "node_modules", "@atomgit.com");
  fs.mkdirSync(scope, { recursive: true });
  const mock = (name, body) => fs.writeFileSync(
    path.join(tmp, name), "#!/bin/bash\nset -eu\n" + body, { mode: 0o755 }
  );
  mock("curl", `
    while [ "$2" != "-o" ]; do shift; done
    if [[ "$STATUS" != 200 && ( "$ALL_PLATFORMS" == true || "$1" == *-ohos-arm64 ) ]]; then
      echo "$STATUS"
      exit 22
    fi
    printf '#!/bin/sh\\necho "%s $*"\\n' "$(basename "$1")" > "$3"
    echo 200
  `);
  mock("npm", `
    [[ "$1" == publish && "$*" == *--dry-run* ]]
    name=$(node -p 'require("./package.json").name')
    cp -R . "$OUT/$(basename "$name")"
  `);
  const result = spawnSync("bash", [BUILD_SCRIPT, "5.3.0", "--dry-run"], {
    encoding: "utf8",
    env: {
      PATH: [tmp, path.dirname(process.execPath), "/usr/bin", "/bin"].join(path.delimiter),
      OUT: scope, STATUS: String(status), ALL_PLATFORMS: String(allPlatforms),
      TMPDIR: tmp, HOME: tmp,
    },
  });
  const manifest = (name) => JSON.parse(fs.readFileSync(path.join(scope, name, "package.json"), "utf8"));
  return { scope, manifest, result };
}

test("build publishes all seven packages and launches the selected ARM64 artifact", (t) => {
  const { scope, manifest, result } = build(t);
  assert.equal(result.status, 0, result.stderr);
  const core = manifest("atomcode");
  assert.match(fs.readFileSync(path.join(scope, "atomcode", "README.md"), "utf8"), /openharmony/);
  assert.equal(Object.keys(core.optionalDependencies).length, 7);
  for (const tag of ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64",
    "win32-x64", "android-arm64", "ohos-arm64"]) {
    const pkg = manifest("atomcode-" + tag);
    assert.equal(pkg.name, "@atomgit.com/atomcode-" + tag);
    assert.equal(pkg.version, "5.3.0");
    assert.equal(core.optionalDependencies[pkg.name], pkg.version);
    const [os, arch] = tag.split("-");
    assert.deepEqual(pkg.os, os === "ohos" ? ["openharmony", "ohos"] : [os]);
    assert.deepEqual(pkg.cpu, [arch]);
    fs.accessSync(path.join(scope, "atomcode-" + tag, pkg.bin.atomcode), fs.constants.X_OK);
  }
  for (const platform of ["openharmony", "ohos", "android"]) {
    const child = spawnSync(process.execPath, ["-e", `
      Object.defineProperty(process, "platform", { value: "${platform}" });
      Object.defineProperty(process, "arch", { value: "arm64" });
      process.argv = [process.execPath, "atomcode", "--version"];
      require("./atomcode/bin/atomcode.js");
    `], { cwd: scope, encoding: "utf8" });
    assert.equal(child.status, 0, child.stderr);
    const tag = platform === "android" ? "android" : "ohos";
    assert.equal(child.stdout.trim(), `atomcode-v5.3.0-${tag}-arm64 --version`);
  }
});

test("missing ohos artifact is skipped without dropping Android", (t) => {
  const { manifest, result } = build(t, 404);
  assert.equal(result.status, 0, result.stderr);
  const deps = manifest("atomcode").optionalDependencies;
  assert.equal(deps["@atomgit.com/atomcode-ohos-arm64"], undefined);
  assert.equal(deps["@atomgit.com/atomcode-android-arm64"], "5.3.0");
});

test("other download failures stop the build before core publication", (t) => {
  const { scope, result } = build(t, 503);
  assert.equal(result.status, 22, result.stderr);
  assert.match(result.stderr, /download failed for ohos-arm64/);
  assert.equal(fs.existsSync(path.join(scope, "atomcode")), false);
});

test("all artifacts missing prevents publishing an unusable launcher", (t) => {
  const { scope, result } = build(t, 404, true);
  assert.equal(result.status, 1, result.stderr);
  assert.match(result.stderr, /no platform packages available/);
  assert.deepEqual(fs.readdirSync(scope), []);
});
