# AtomCode webui

A local browser UI for AtomCode (Preact + Vite + Tailwind), served by the
`atomcode-daemon` HTTP server. Launch it with `/webui` inside the TUI or
`atomcode webui` from the CLI — both open a loopback-only page in your browser.

## Browsers

Chrome / Edge 111 or newer draws the page as designed. Older engines down to
Chromium 99 (Huawei's browser, older 360/QQ builds) still work: the build
targets them (`vite.config.ts`), every newer CSS feature has a fallback, and the
page says at the top that it is running on an old engine. Below that, nothing
is promised.

Opening the page needs the link `/webui` prints — it carries the token. The
link works in any browser for as long as that webui runs; a browser that opens
the page without it is shown where to get it.

## Develop the frontend

```bash
cd webui
npm install
npm run watch        # rebuilds webui/dist-dev/ on every save
```

In another terminal, from the repository root, start a server that reads the page
from that directory instead of the copy inside the binary:

```bash
ATOMCODE_WEBUI_DIST=$PWD/webui/dist-dev atomcode webui --port 13460
```

Save, reload the browser, and the change is there: no Rust rebuild. The page and
the API stay on one origin, so signing in works as usual. Use a port of its own:
if a webui is already running on the port, `atomcode webui` only opens that one,
which does not read the directory.

`dist-dev/` is separate from `dist/` so that saving a frontend file does not make
the next `cargo build` embed the page again.

## Look at the page without a daemon

`scripts/visual-fixture.mjs` serves the built page with made-up sessions, so a
visual change can be checked without a provider or your own data:

```bash
npm run build
node scripts/visual-fixture.mjs --out=/tmp/shots   # screenshots, light and dark
node scripts/visual-fixture.mjs --serve            # leave it up to click through
```

`CONTEXT_BROWSER` points it at a Chromium other than Playwright's own.

## Build for release

```bash
cd webui
npm run build        # outputs webui/dist/
cargo build          # re-embeds webui/dist/ into the binary
```

`webui/dist/` is gitignored, not committed. `rust-embed` puts it into the binary
at build time (see `crates/atomcode-daemon/src/webui.rs`), and the next `cargo
build` picks up a new or changed `dist/` by itself. Without it the Rust build
still succeeds, but `atomcode webui` only says how to build the frontend.

The release scripts build the frontend before the Rust build and stop if they
cannot.
