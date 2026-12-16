"use strict";

// #1900: npm filters optional dependencies by OS before the launcher runs.
// The existing ohos artifact also serves Harmonybrew's openharmony platform.
function buildPlatformManifest(tag, os, arch, version) {
  return {
    name: `@atomgit.com/atomcode-${tag}`,
    version,
    os: os === "ohos" ? ["openharmony", "ohos"] : [os],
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

module.exports = { buildPlatformManifest };
