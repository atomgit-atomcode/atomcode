"use strict";

// Generates the package.json of a platform package for packages/npm/scripts/build_npm_package.sh.
//
// #1900: npm validates a package's "os" field against process.platform during install and
// silently skips optional dependencies that do not match. HarmonyOS PC reports
// "openharmony", so the ohos platform package has to declare both "openharmony" and "ohos"
// or the 49MB binary is never installed (and the launcher cannot find it).
//
// Usage: node platform-package.js <tag> <os> <arch> <version> > package.json

const OS_FIELD = {
  ohos: ["openharmony", "ohos"],
};

function osFieldFor(os) {
  return OS_FIELD[os] || [os];
}

function buildPlatformManifest(tag, os, arch, version) {
  return {
    name: `@atomgit.com/atomcode-${tag}`,
    version: version,
    os: osFieldFor(os),
    cpu: [arch],
    files: ["bin/"],
    bin: { atomcode: os === "win32" ? "./bin/atomcode.exe" : "./bin/atomcode" },
  };
}

function main(argv) {
  const [tag, os, arch, version] = argv;
  if (!tag || !os || !arch || !version) {
    process.stderr.write(
      "usage: platform-package.js <tag> <os> <arch> <version>\n"
    );
    return 2;
  }
  process.stdout.write(JSON.stringify(buildPlatformManifest(tag, os, arch, version)) + "\n");
  return 0;
}

if (require.main === module) {
  process.exit(main(process.argv.slice(2)));
}

module.exports = { buildPlatformManifest, osFieldFor };