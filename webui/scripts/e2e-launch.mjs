// Which engine the e2e suite drives.
//
// The scripts used to hardcode `chromium.launch`, so running them against any other
// engine meant editing every file. `E2E_BROWSER=firefox` switches the whole suite to
// Playwright's Firefox build; the default stays Playwright's Chromium, which is what
// CI installs.
//
// Two things a per-script launch option cannot say, so they live here:
//
// - The `*_BROWSER` env var picks a *binary* for a Chromium launch, and its fallback
//   is a macOS Chrome path that exists on no other platform. A launch option that
//   points at a missing file is dropped instead of passed through, so a non-darwin
//   runner falls back to the bundled Chromium the way CI does rather than failing on
//   a path.
// - Firefox is driven only by Playwright's own build: Playwright cannot control a
//   system Firefox, and a Chromium binary is not something it can drive as Firefox.
//   So when firefox is selected the binary override is ignored.
import { chromium, firefox } from 'playwright';
import { existsSync } from 'node:fs';

export async function e2eLaunch(options = {}) {
  const which = (process.env.E2E_BROWSER ?? 'chromium').trim().toLowerCase();
  const { executablePath, ...rest } = options;
  if (which === 'firefox') {
    return firefox.launch(rest);
  }
  if (which !== 'chromium') {
    throw new Error(`E2E_BROWSER must be "chromium" or "firefox", got "${which}"`);
  }
  return chromium.launch({
    ...rest,
    ...(executablePath && existsSync(executablePath) ? { executablePath } : {}),
  });
}